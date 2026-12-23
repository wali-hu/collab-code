use std::collections::BTreeMap;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};

use sqlx::{Connection, PgConnection, PgPool};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use url::Url;
use uuid::Uuid;

use super::relay::Relay;
use super::{SECOND, service, within};

/// The address users see. The instances listen on other ports, as they do
/// behind the load balancer.
pub const PUBLIC_URL: &str = "http://collab.test";

/// One installation: a database, a Redis prefix and secrets, shared by all
/// instances that a test starts.
pub struct World {
    pub db: PgPool,
    postgres: Url,
    redis: Url,
    settings: BTreeMap<String, String>,
}

impl World {
    pub async fn new() -> Self {
        let mut postgres: Url = service(
            "TEST_DATABASE_URL",
            "postgres://postgres:postgres@127.0.0.1:15432/postgres",
        )
        .parse()
        .unwrap();
        let redis = service("TEST_REDIS_URL", "redis://127.0.0.1:16379");
        let oauth = service("TEST_OAUTH_URL", "http://127.0.0.1:18080/github");

        let id = Uuid::new_v4().simple().to_string();
        let database = format!("test_{id}");
        let mut admin = PgConnection::connect(postgres.as_str())
            .await
            .expect("Postgres from compose.test.yml is running");
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
            .execute(&mut admin)
            .await
            .unwrap();
        postgres.set_path(&database);

        let secret = |name: &str| format!("{name}-{id}-0123456789abcdef0123456789abcdef");
        let settings = [
            ("APP_ENV", "development".into()),
            ("LISTEN_ADDR", "127.0.0.1:0".into()),
            ("PUBLIC_URL", PUBLIC_URL.into()),
            ("REDIS_PREFIX", format!("{database}:")),
            ("SESSION_SECRET", secret("session")),
            ("LINK_SECRET", secret("link")),
            ("OAUTH_CLIENT_ID", "collab-code".into()),
            ("OAUTH_CLIENT_SECRET", secret("oauth")),
            ("OAUTH_AUTHORIZE_URL", format!("{oauth}/authorize")),
            ("OAUTH_TOKEN_URL", format!("{oauth}/token")),
            ("OAUTH_USER_URL", format!("{oauth}/userinfo")),
            // Rate limits have their own tests (R27).
            ("RATE_LIMITS", "off".into()),
        ];
        Self {
            db: PgPool::connect_lazy(postgres.as_str()).unwrap(),
            postgres,
            redis: redis.parse().unwrap(),
            settings: settings.map(|(k, v)| (k.to_owned(), v)).into(),
        }
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.settings.insert(name.to_owned(), value.to_owned());
    }

    pub fn unset(&mut self, name: &str) {
        self.settings.remove(name);
    }

    /// Starts one instance and waits until it accepts connections.
    pub async fn start(&self) -> Server {
        let mut server = self.launch().await;
        let mut address = None;
        within(20 * SECOND, "server is listening", async || {
            if let Some(status) = server.process.try_wait().unwrap() {
                panic!("server stopped with {status}:\n{}", server.logs());
            }
            address = server.logs().lines().find_map(listening_address);
            address.is_some()
        })
        .await;
        server.address = address.unwrap();
        server
    }

    pub async fn start_two(&self) -> (Server, Server) {
        // One after the other, because the first one creates the tables.
        (self.start().await, self.start().await)
    }

    /// Starts the program without expecting that it works.
    pub async fn launch(&self) -> Server {
        let postgres = Relay::start(address_of(&self.postgres)).await;
        let redis = Relay::start(address_of(&self.redis)).await;
        let through = |url: &Url, relay: &Relay| {
            let mut url = url.clone();
            url.set_host(Some("127.0.0.1")).unwrap();
            url.set_port(Some(relay.port)).unwrap();
            url.to_string()
        };
        let mut process = Command::new(env!("CARGO_BIN_EXE_collab-server"))
            .env_clear()
            .envs(&self.settings)
            .env("DATABASE_URL", through(&self.postgres, &postgres))
            .env("REDIS_URL", through(&self.redis, &redis))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let logs = Arc::default();
        collect(process.stdout.take().unwrap(), &logs);
        collect(process.stderr.take().unwrap(), &logs);
        Server {
            address: String::new(),
            postgres,
            redis,
            process,
            logs,
        }
    }

    pub async fn count(&self, query: &'static str, room: &str) -> i64 {
        sqlx::query_scalar(query)
            .bind(room.parse::<Uuid>().unwrap())
            .fetch_one(&self.db)
            .await
            .unwrap()
    }
}

/// One running instance with its own connections to Postgres and Redis.
pub struct Server {
    pub address: String,
    pub postgres: Relay,
    pub redis: Relay,
    process: Child,
    logs: Arc<Mutex<String>>,
}

impl Server {
    pub fn logs(&self) -> String {
        self.logs.lock().unwrap().clone()
    }

    /// Stops the process at once, like a crash.
    pub async fn crash(&mut self) {
        self.process.kill().await.unwrap();
    }

    /// Sends a signal such as `TERM`.
    pub async fn signal(&self, name: &str) {
        let id = self.process.id().expect("server is running").to_string();
        let status = Command::new("kill")
            .args(["-s", name, &id])
            .status()
            .await
            .unwrap();
        assert!(status.success());
    }

    pub async fn exit_status(&mut self, limit: std::time::Duration) -> ExitStatus {
        tokio::time::timeout(limit, self.process.wait())
            .await
            .unwrap_or_else(|_| panic!("server did not stop within {limit:?}"))
            .unwrap()
    }

    pub fn memory_kib(&self) -> u64 {
        let id = self.process.id().expect("server is running");
        let status = std::fs::read_to_string(format!("/proc/{id}/status")).unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }
}

/// The server logs one JSON object per line. One of them says where it listens.
fn listening_address(line: &str) -> Option<String> {
    let line: serde_json::Value = serde_json::from_str(line).ok()?;
    Some(line.get("listening")?.as_str()?.to_owned())
}

fn collect(output: impl AsyncRead + Unpin + Send + 'static, logs: &Arc<Mutex<String>>) {
    let logs = Arc::clone(logs);
    tokio::spawn(async move {
        let mut lines = BufReader::new(output).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut logs = logs.lock().unwrap();
            logs.push_str(&line);
            logs.push('\n');
        }
    });
}

fn address_of(url: &Url) -> String {
    let port = url.port_or_known_default().expect("service URL has a port");
    format!("{}:{port}", url.host_str().unwrap())
}
