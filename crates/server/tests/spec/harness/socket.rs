use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use collab_core::{Frame, Limits, SyncEngine, TextEdit, first_divergence};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{COOKIE, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use super::{SECOND, Server, User, within};
use crate::common::{apply_like_editor, edit, js_len};

pub type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// One open browser tab. It answers the server in the background, with the
/// same sync engine that the browser uses.
pub struct Client {
    shared: Arc<Mutex<Shared>>,
    outgoing: mpsc::UnboundedSender<Message>,
    task: JoinHandle<()>,
}

pub struct Shared {
    pub engine: SyncEngine,
    /// The text as an editor shows it, built only from reported changes.
    pub editor: String,
    /// JSON messages from the server, oldest first.
    pub messages: Vec<Value>,
    /// Number of `UPDATE` frames received.
    pub updates: usize,
    pub acked: u32,
    pub close_code: Option<u16>,
    seq: u32,
    synced: bool,
    closed: bool,
}

impl User {
    /// Opens the WebSocket and returns it without reading from it.
    pub async fn open_socket(&self, server: &Server, room: &str) -> Result<Socket, u16> {
        let url = format!("ws://{}/ws/rooms/{room}", server.address);
        let mut request = url.into_client_request().unwrap();
        let headers = request.headers_mut();
        headers.insert(SEC_WEBSOCKET_PROTOCOL, "collab.v1".parse().unwrap());
        if let Some(origin) = &self.origin {
            headers.insert(ORIGIN, origin.parse().unwrap());
        }
        if let Some(cookies) = self.cookie_header() {
            headers.insert(COOKIE, cookies.parse().unwrap());
        }
        match connect_async(request).await {
            Ok((socket, _)) => Ok(socket),
            Err(Error::Http(response)) => Err(response.status().as_u16()),
            Err(error) => panic!("no HTTP answer: {error}"),
        }
    }

    /// Opens a room and waits until its text has arrived.
    pub async fn join(&self, server: &Server, room: &str) -> Client {
        let client = self.start_joining(server, room).await;
        client.synced().await;
        client
    }

    pub async fn start_joining(&self, server: &Server, room: &str) -> Client {
        let engine = SyncEngine::with_limits(
            fastrand::u64(..1 << 53),
            Arc::new(|| 0_u64),
            Limits::for_browser(),
        );
        let tab = Offline {
            shared: Arc::new(Mutex::new(Shared {
                editor: engine.text(),
                engine,
                messages: Vec::new(),
                updates: 0,
                acked: 0,
                close_code: None,
                seq: 0,
                synced: false,
                closed: false,
            })),
        };
        tab.connect(self, server, room).await.expect("access")
    }
}

async fn run(
    mut socket: Socket,
    shared: Arc<Mutex<Shared>>,
    mut queue: mpsc::UnboundedReceiver<Message>,
) {
    loop {
        let reply = tokio::select! {
            Some(message) = queue.recv() => Some(message),
            message = socket.next() => match message {
                Some(Ok(message)) => shared.lock().unwrap().handle(message),
                _ => break,
            },
        };
        if let Some(reply) = reply {
            // After a failure, the server's last messages can still arrive.
            let _ = socket.send(reply).await;
        }
    }
    shared.lock().unwrap().closed = true;
}

impl Shared {
    fn handle(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Binary(frame) => return self.receive(&frame).map(Message::binary),
            Message::Text(text) => {
                let message = serde_json::from_str(&text).expect("server sends valid JSON");
                self.messages.push(message);
            }
            // Some servers keep the TCP connection open a little longer.
            Message::Close(frame) => {
                self.close_code = frame.map(|f| f.code.into());
                self.closed = true;
            }
            _ => {}
        }
        None
    }

    fn receive(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let frame = Frame::decode(bytes, usize::MAX).expect("server sends valid frames");
        let received = self
            .engine
            .receive(bytes)
            .expect("server sends valid frames");
        self.editor = apply_like_editor(&self.editor, &received.edits);
        self.acked = received.acked.unwrap_or(self.acked);
        match frame {
            Frame::SyncReply { .. } => self.synced = true,
            Frame::Update { .. } => self.updates += 1,
            _ => {}
        }
        // Our answer is an edit like any other, so it gets the next number.
        match Frame::decode(&received.reply?, usize::MAX) {
            Ok(Frame::SyncReply { update, .. }) => {
                self.seq += 1;
                Some(
                    Frame::SyncReply {
                        seq: self.seq,
                        update,
                    }
                    .encode(),
                )
            }
            Ok(request) => Some(request.encode()),
            Err(error) => panic!("unexpected reply: {error}"),
        }
    }
}

impl Client {
    pub fn state(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap()
    }

    pub fn text(&self) -> String {
        let state = self.state();
        assert_eq!(state.editor, state.engine.text(), "editor and document");
        state.editor.clone()
    }

    pub fn send(&self, bytes: Vec<u8>) {
        let _ = self.outgoing.send(Message::binary(bytes));
    }

    pub fn send_text(&self, text: &str) {
        let _ = self.outgoing.send(Message::text(text));
    }

    /// Edits the text and returns the number of the update.
    pub fn edit(&self, from: u32, to: u32, insert: &str) -> u32 {
        self.edit_with(|_| vec![edit(from, to, insert)])
    }

    /// Adds text at the end and returns the number of the update.
    pub fn append(&self, insert: &str) -> u32 {
        self.edit_with(|text| vec![edit(js_len(text), js_len(text), insert)])
    }

    /// Makes the changes that `choose` returns for the current text, in one
    /// step. No change from others can come in between.
    pub fn edit_with(&self, choose: impl FnOnce(&str) -> Vec<TextEdit>) -> u32 {
        let mut state = self.state();
        let edits = choose(&state.editor);
        let update = state.engine.local_edit(&edits).expect("valid edit");
        state.editor = apply_like_editor(&state.editor, &edits);
        state.seq += 1;
        let seq = state.seq;
        self.send(Frame::Update { seq, update }.encode());
        seq
    }

    pub async fn synced(&self) {
        within(10 * SECOND, "the text has arrived", async || {
            let state = self.state();
            assert!(!state.closed, "closed with {:?}", state.close_code);
            state.synced
        })
        .await;
    }

    pub async fn saved(&self, seq: u32) {
        within(10 * SECOND, "the edit is saved", async || {
            let state = self.state();
            assert!(!state.closed, "closed with {:?}", state.close_code);
            state.acked >= seq
        })
        .await;
    }

    pub async fn shows(&self, limit: Duration, text: &str) -> Duration {
        let what = format!("{text:?} is visible");
        within(limit, &what, async || self.text().contains(text)).await
    }

    /// Waits until the server closes the connection and returns its code.
    pub async fn closed(&self, limit: Duration) -> Option<u16> {
        within(limit, "the connection is closed", async || {
            self.state().closed
        })
        .await;
        self.state().close_code
    }

    pub fn is_open(&self) -> bool {
        !self.state().closed
    }

    /// Waits for a JSON message for which `matches` is true.
    pub async fn message(
        &self,
        limit: Duration,
        what: &str,
        matches: impl Fn(&Value) -> bool,
    ) -> Value {
        let mut found = None;
        within(limit, what, async || {
            found = self.state().messages.iter().find(|m| matches(m)).cloned();
            found.is_some()
        })
        .await;
        found.unwrap()
    }

    /// Loses the connection without a goodbye and keeps the document. Edits
    /// made from now on are not sent.
    pub async fn disconnect(mut self) -> Offline {
        self.task.abort();
        let _ = (&mut self.task).await;
        Offline {
            shared: Arc::clone(&self.shared),
        }
    }
}

/// A tab without a connection.
pub struct Offline {
    shared: Arc<Mutex<Shared>>,
}

impl Offline {
    pub fn append(&self, insert: &str) {
        self.edit(|text| edit(js_len(text), js_len(text), insert));
    }

    /// Makes the edit that `choose` returns for the current text.
    pub fn edit(&self, choose: impl FnOnce(&str) -> TextEdit) {
        let mut state = self.shared.lock().unwrap();
        let edits = [choose(&state.editor)];
        state.engine.local_edit(&edits).expect("valid edit");
        state.editor = apply_like_editor(&state.editor, &edits);
    }

    /// Connects and starts the sequence from section 5.3. Returns the HTTP
    /// status if the server refuses.
    pub async fn connect(self, user: &User, server: &Server, room: &str) -> Result<Client, u16> {
        let socket = user.open_socket(server, room).await?;
        let state_vector = {
            let mut state = self.shared.lock().unwrap();
            state.messages.clear();
            (state.updates, state.acked, state.seq) = (0, 0, 0);
            (state.synced, state.closed, state.close_code) = (false, false, None);
            state.engine.state_vector()
        };
        let (outgoing, queue) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(socket, Arc::clone(&self.shared), queue));
        let client = Client {
            shared: self.shared,
            outgoing,
            task,
        };
        client.send(Frame::SyncRequest { state_vector }.encode());
        Ok(client)
    }
}

/// Waits until all clients show the same text, and returns it.
pub async fn converge(limit: Duration, clients: &[&Client]) -> String {
    within(limit, "all clients show the same text", async || {
        let states: Vec<_> = clients.iter().map(|c| c.state()).collect();
        let copies: Vec<_> = states.iter().map(|s| &s.engine).collect();
        first_divergence(&copies).is_none()
    })
    .await;
    clients[0].text()
}

impl Drop for Client {
    fn drop(&mut self) {
        self.task.abort();
    }
}
