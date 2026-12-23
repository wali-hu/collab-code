//! One WebSocket connection (docs/SPEC.md, section 5).

use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use actix_web::http::header::ORIGIN;
use actix_web::web::Payload;
use actix_web::{HttpRequest, HttpResponse, rt};
use actix_ws::{AggregatedMessage, AggregatedMessageStream, CloseCode as WsCode, ProtocolError};
use collab_core::{CloseCode, Limits};
use serde_json::json;
use tokio::sync::Semaphore;
use tokio::time::{MissedTickBehavior, interval_at, sleep, timeout};
use uuid::Uuid;

use crate::app::{Shared, share};
use crate::close;
use crate::failure::Failure;
use crate::outbox::{Next, Outbox, Outgoing};
use crate::presence::Person;
use crate::registry::{Command, Seat};
use crate::request_log::RequestId;
use crate::room::{ClosingOutbox, Visitor};

const PROTOCOL: &str = "collab.v1";
/// Frames up to this size are read, so that the client gets a proper close
/// message for those that are only a little too large.
const READ_LIMIT: usize = 2 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 4 * 1024;
/// How much one client can have waiting for its room. Small messages count as
/// one unit of 1 KiB.
const WAITING_KIB: usize = 2 * 1024 + 1;
const PING_EVERY: Duration = Duration::from_secs(20);
const SILENCE: Duration = Duration::from_secs(45);
/// How long a client gets to read what is left and to close its side.
const GOODBYE: Duration = Duration::from_secs(5);

/// The TCP connection below a WebSocket. When a client reads nothing, only
/// this can end the connection.
pub struct Tcp(TcpStream);

impl Tcp {
    /// Called for each new connection.
    pub fn remember(connection: &dyn std::any::Any, data: &mut actix_web::dev::Extensions) {
        use std::os::fd::AsFd;
        if let Some(stream) = connection.downcast_ref::<rt::net::TcpStream>()
            && let Ok(copy) = stream.as_fd().try_clone_to_owned()
        {
            data.insert(Arc::new(Self(copy.into())));
        }
    }
}

pub async fn open(
    app: Shared,
    request: HttpRequest,
    body: Payload,
) -> Result<HttpResponse, actix_web::Error> {
    if app.is_draining() {
        return Err(Failure::unavailable("restarting").into());
    }
    if !is_own_origin(&app, &request) {
        return Err(Failure::FOREIGN_ORIGIN.into());
    }
    let session = app.sessions.find(&request).await.map_err(Failure::from)?;
    let session = session.ok_or(Failure::LOGIN_REQUIRED)?;
    let room = request.match_info().get("id").unwrap_or_default();
    let access = app.access(&session, room).await?;
    let (room, role) = access.ok_or(Failure::NOT_FOUND)?;
    let mut offered = request.headers().get_all("sec-websocket-protocol");
    if !offered.any(|value| {
        let value = value.to_str().unwrap_or_default();
        value.split(',').any(|name| name.trim() == PROTOCOL)
    }) {
        return Err(Failure::WRONG_PROTOCOL.into());
    }

    let (response, sender, stream) = actix_ws::handle_with_protocols(&request, body, &[PROTOCOL])?;
    let stream = stream
        .max_frame_size(READ_LIMIT)
        .aggregate_continuations()
        .max_continuation_size(READ_LIMIT);

    let connection = Uuid::new_v4();
    let color = session.color();
    let limits = Limits::default();
    let outbox = Outbox::default();
    let welcome = json!({
        "t": "welcome",
        "conn_id": connection,
        "role": role.name(),
        "name": session.name,
        "color": color,
        "language": room.language,
        "limits": {"frame_bytes": limits.max_frame_bytes, "text_bytes": limits.max_text_bytes},
    });
    outbox.send(Outgoing::text(welcome.to_string()));
    let visitor = Visitor {
        connection,
        session: session.key,
        role,
        epoch: room.link_epoch,
        person: Person {
            conn_id: connection,
            name: session.name,
            color: color.to_owned(),
            avatar_url: session.avatar_url,
            anchor: None,
            head: None,
        },
        outbox: ClosingOutbox(outbox.clone()),
    };
    let app = share(&app);
    let Some(seat) = app.rooms.join(&app, room.id, visitor) else {
        return Err(Failure::unavailable("room_full").into());
    };

    let tcp = request.conn_data::<Arc<Tcp>>().cloned();
    let request_id = RequestId::of(&request);
    app.connections.fetch_add(1, Ordering::Relaxed);
    rt::spawn(async move {
        let start = Instant::now();
        let code = serve(connection, seat, sender, stream, outbox).await;
        if let Some(tcp) = tcp {
            // Fails if the connection is closed already.
            let _ = tcp.0.shutdown(Shutdown::Both);
        }
        app.connections.fetch_sub(1, Ordering::Relaxed);
        let duration_ms = start.elapsed().as_millis() as u64;
        tracing::info!(room_id = %room.id, %request_id, code, duration_ms, "disconnected");
    });
    Ok(response)
}

pub fn is_own_origin(app: &Shared, request: &HttpRequest) -> bool {
    let origin = request.headers().get(ORIGIN);
    origin.is_some_and(|origin| origin.as_bytes() == app.config.public_url.as_bytes())
}

/// Why reading stopped.
enum End {
    /// The client has closed the connection, or it is lost.
    Closed,
    /// Nothing that comes after this can be understood.
    Unreadable,
}

/// Runs until the connection is over. Returns the close code, if we chose it.
async fn serve(
    connection: Uuid,
    seat: Seat,
    sender: actix_ws::Session,
    stream: AggregatedMessageStream,
    outbox: Outbox,
) -> Option<u16> {
    let seat = Arc::new(seat);
    let mut reader = rt::spawn(read(connection, Arc::clone(&seat), stream, outbox.clone()));
    let writer = write(sender.clone(), &outbox);
    let code = tokio::select! {
        code = writer => code,
        // Whatever happens, this ends the writer soon.
        end = &mut reader => match end {
            Ok(End::Unreadable) => outbox.close_code(),
            _ => None,
        },
    };
    seat.leave();
    let goodbye = async {
        let reason = code.map(|code| WsCode::Other(code).into());
        let _ = sender.close(reason).await;
        if reader.is_finished() {
            // Gives an unreadable client a moment to read our reason.
            if code.is_some() {
                sleep(Duration::from_secs(1)).await;
            }
        } else {
            let _ = (&mut reader).await;
        }
    };
    let _ = timeout(GOODBYE, goodbye).await;
    reader.abort();
    code
}

/// Sends what is in the outbox. Returns the close code, or `None` if the
/// connection is lost.
async fn write(mut sender: actix_ws::Session, outbox: &Outbox) -> Option<u16> {
    let send_all = async {
        let mut ping = interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let sent = tokio::select! {
                next = outbox.next() => match next {
                    Next::Message(Outgoing::Binary(bytes)) => sender.binary(bytes).await,
                    Next::Message(Outgoing::Text(text)) => sender.text(text).await,
                    Next::Message(Outgoing::Pong(bytes)) => sender.pong(&bytes).await,
                    Next::Close(code) => return Some(code),
                },
                _ = ping.tick() => sender.ping(b"").await,
            };
            if sent.is_err() {
                return None;
            }
        }
    };
    // Messages before the close message still count, but not forever.
    let give_up = async {
        let code = outbox.closing().await;
        if code != close::TOO_SLOW {
            sleep(GOODBYE).await;
        }
        Some(code)
    };
    tokio::select! {
        code = send_all => code,
        code = give_up => code,
    }
}

/// Passes on what the client sends.
async fn read(
    connection: Uuid,
    seat: Arc<Seat>,
    mut stream: AggregatedMessageStream,
    outbox: Outbox,
) -> End {
    let waiting = Arc::new(Semaphore::new(WAITING_KIB));
    let room_for = |bytes: usize| {
        let units = bytes.div_ceil(1024).clamp(1, WAITING_KIB) as u32;
        let permit = Arc::clone(&waiting).acquire_many_owned(units);
        async { permit.await.expect("the semaphore is never closed") }
    };
    loop {
        let message = match timeout(SILENCE, stream.recv()).await {
            Ok(Some(Ok(message))) => message,
            Ok(Some(Err(error))) => {
                outbox.close(match error {
                    ProtocolError::Overflow => CloseCode::FrameTooLarge as u16,
                    ProtocolError::Io(_) => return End::Closed,
                    _ => CloseCode::Malformed as u16,
                });
                return End::Unreadable;
            }
            Ok(None) | Err(_) => return End::Closed,
        };
        // Nothing counts anymore, but the client's own close message has to
        // be read.
        let is_closing = outbox.close_code().is_some();
        match message {
            AggregatedMessage::Close(_) => return End::Closed,
            _ if is_closing => {}
            AggregatedMessage::Binary(bytes) => {
                let permit = room_for(bytes.len()).await;
                seat.send(Command::Binary(connection, bytes, permit));
            }
            AggregatedMessage::Text(text) if text.len() > MAX_TEXT_BYTES => {
                outbox.close(CloseCode::Malformed as u16);
            }
            AggregatedMessage::Text(text) => {
                let permit = room_for(text.len()).await;
                seat.send(Command::Text(connection, text.to_string(), permit));
            }
            AggregatedMessage::Ping(bytes) => outbox.send(Outgoing::Pong(bytes)),
            AggregatedMessage::Pong(_) => {}
        }
    }
}
