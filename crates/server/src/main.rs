//! The web server. The behaviour is specified in `docs/SPEC.md`.

mod access;
mod app;
mod budgets;
mod bus;
mod close;
mod config;
mod document;
mod failure;
mod login;
mod outbox;
mod presence;
mod registry;
mod request_log;
mod room;
mod rooms;
mod sessions;
mod store;
mod ws;

use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::Duration;

use actix_web::{App as Site, HttpResponse, HttpServer, middleware, web};
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

use app::{App, Shared};
use budgets::{AuthorBudgets, WorkBudgets};
use bus::Bus;
use config::Config;
use failure::{Answer, Failure};
use sessions::Sessions;
use store::Store;

type AnyError = Box<dyn std::error::Error>;

/// How long Postgres and Redis can take to come up.
const STARTUP: Duration = Duration::from_secs(30);
/// Docker waits 30 s, and R29 allows 20 s.
const SHUTDOWN: Duration = Duration::from_secs(17);

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_target(false)
        .with_current_span(false)
        .with_span_list(false)
        .init();
    // The usual message of a panic can contain text from a document.
    std::panic::set_hook(Box::new(|panic| {
        let location = panic.location().map(ToString::to_string);
        tracing::error!(location, "panic");
    }));
    match run().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            tracing::error!(%error, "cannot start");
            ExitCode::from(2)
        }
    }
}

/// Runs until a signal arrives. Returns whether all edits are saved.
async fn run() -> Result<bool, AnyError> {
    let config = Config::from_env()?;
    // Before anything that could take a while.
    let mut stop = Stop::new()?;

    let store = patiently("Postgres", || Store::open(&config.database_url)).await?;
    let client = redis::Client::open(config.redis_url.as_str())
        .map_err(|_| "REDIS_URL is not a Redis address")?;
    let settings = ConnectionManagerConfig::new()
        .set_connection_timeout(Some(Duration::from_secs(1)))
        .set_response_timeout(Some(Duration::from_secs(2)))
        .set_number_of_retries(1);
    let redis = patiently("Redis", || {
        ConnectionManager::new_with_config(client.clone(), settings.clone())
    })
    .await?;

    let app = web::Data::new(App {
        sessions: Sessions::new(redis.clone(), &config.redis_prefix, &config.session_secret),
        bus: Bus::start(client, redis.clone(), &config.redis_prefix),
        work: WorkBudgets::default(),
        authors: AuthorBudgets::new(redis.clone(), &config.redis_prefix),
        rooms: registry::Registry::default(),
        http: login::http_client()?,
        draining: watch::Sender::new(false),
        connections: 0.into(),
        runtime: tokio::runtime::Handle::current(),
        config,
        store,
        redis,
    });
    let site = app.clone();
    let workers = std::thread::available_parallelism().map_or(2, usize::from);
    let server = HttpServer::new(move || {
        Site::new()
            .app_data(site.clone())
            .app_data(
                web::JsonConfig::default()
                    .limit(16 * 1024)
                    .error_handler(|_, _| Failure::bad_request("bad_request").into()),
            )
            .wrap(middleware::from_fn(request_log::middleware))
            .configure(routes)
    })
    .workers(workers.min(4))
    // Longer than the proxy keeps idle connections.
    .keep_alive(Duration::from_secs(75))
    .on_connect(ws::Tcp::remember)
    .disable_signals()
    .bind(&app.config.listen_addr)?;
    for address in server.addrs() {
        tracing::info!(listening = %address, "ready");
    }
    let server = server.run();
    let handle = server.handle();
    let server = tokio::spawn(server);

    stop.wait().await;
    tracing::info!("shutting down");
    tokio::spawn(async move {
        stop.wait().await;
        tracing::error!("stopped by a second signal");
        std::process::exit(130);
    });
    let all_saved = drain(&app).await;
    // The answers of the last requests are short.
    let _ = timeout(Duration::from_secs(2), handle.stop(false)).await;
    server.abort();
    if !all_saved {
        tracing::error!("some edits are not saved");
    }
    Ok(all_saved)
}

/// Ends all rooms. The site stays up, so that clients and the load balancer
/// get an answer.
async fn drain(app: &App) -> bool {
    let end = Instant::now() + SHUTDOWN;
    app.draining.send_replace(true);
    while Instant::now() < end {
        if app.rooms.is_empty() && app.connections.load(Ordering::Relaxed) == 0 {
            return true;
        }
        sleep(Duration::from_millis(20)).await;
    }
    app.rooms.is_empty()
}

struct Stop {
    terminate: tokio::signal::unix::Signal,
    interrupt: tokio::signal::unix::Signal,
}

impl Stop {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    async fn wait(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.interrupt.recv() => {}
        }
    }
}

/// Tries to connect until it works or takes too long.
async fn patiently<T, E: std::error::Error + 'static>(
    service: &str,
    mut connect: impl AsyncFnMut() -> Result<T, E>,
) -> Result<T, AnyError> {
    let end = Instant::now() + STARTUP;
    loop {
        match connect().await {
            Ok(connected) => return Ok(connected),
            Err(error) if Instant::now() >= end => return Err(error.into()),
            Err(error) => tracing::warn!(%error, "{service} is not ready yet"),
        }
        sleep(Duration::from_millis(500)).await;
    }
}

fn routes(site: &mut web::ServiceConfig) {
    site.route("/healthz", web::get().to(HttpResponse::Ok))
        .route("/readyz", web::get().to(ready))
        .route("/auth/github", web::get().to(login::start))
        .route("/auth/callback", web::get().to(login::callback))
        .route("/auth/logout", web::post().to(login::logout))
        .route("/api/me", web::get().to(login::me))
        .route("/api/rooms", web::post().to(rooms::create))
        .route("/api/rooms/{id}", web::get().to(rooms::show))
        .route("/api/rooms/{id}", web::patch().to(rooms::rename))
        .route("/api/rooms/{id}", web::delete().to(rooms::delete))
        .route("/api/rooms/{id}/links", web::get().to(rooms::show_links))
        .route(
            "/api/rooms/{id}/links/reset",
            web::post().to(rooms::reset_links),
        )
        .route("/r/{id}", web::get().to(rooms::open))
        .route("/ws/rooms/{id}", web::get().to(ws::open))
        .default_service(web::to(async || Answer::Err(Failure::NOT_FOUND)));
}

/// Tells the load balancer whether to send people here.
async fn ready(app: Shared) -> Answer {
    if app.is_draining() {
        return Err(Failure::unavailable("restarting"));
    }
    let mut redis = app.redis.clone();
    let check = async {
        app.store.ping().await?;
        redis::cmd("PING").query_async::<()>(&mut redis).await?;
        Ok::<_, Failure>(())
    };
    match timeout(Duration::from_secs(2), check).await {
        Ok(Ok(())) => Ok(HttpResponse::Ok().finish()),
        _ => Err(Failure::unavailable("unavailable")),
    }
}
