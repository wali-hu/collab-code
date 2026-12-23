//! Messages between instances over Redis pub/sub.
//!
//! Redis does not store them, so any message can get lost. Every loss is
//! repaired later (docs/SPEC.md, section 2.3).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use redis::aio::ConnectionManager;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// An update of the document. The number is its batch, or 0 if the sender
    /// will not say when it is saved.
    Update = 1,
    /// All batches of the sender up to this number are saved in Postgres.
    Saved = 2,
    /// Asks for what the sender is missing.
    RepairRequest = 3,
    /// Asks the others who is connected to them.
    PresenceRequest = 4,
    /// Everyone who is connected to the sender.
    Presence = 5,
    /// What changed since the sender's last presence message.
    PresenceChange = 6,
    /// The links were reset. The number is the new epoch.
    LinksReset = 7,
    RoomDeleted = 8,
}

impl Kind {
    fn from_byte(byte: u8) -> Option<Self> {
        [
            Self::Update,
            Self::Saved,
            Self::RepairRequest,
            Self::PresenceRequest,
            Self::Presence,
            Self::PresenceChange,
            Self::LinksReset,
            Self::RoomDeleted,
        ]
        .into_iter()
        .find(|kind| *kind as u8 == byte)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub from: Uuid,
    pub kind: Kind,
    pub number: u64,
    pub payload: Vec<u8>,
}

impl Message {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(25 + self.payload.len());
        bytes.extend(self.from.as_bytes());
        bytes.push(self.kind as u8);
        bytes.extend(self.number.to_le_bytes());
        bytes.extend(&self.payload);
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let (from, rest) = bytes.split_first_chunk()?;
        let (kind, rest) = rest.split_first()?;
        let (number, payload) = rest.split_first_chunk()?;
        Some(Self {
            from: Uuid::from_bytes(*from),
            kind: Kind::from_byte(*kind)?,
            number: u64::from_le_bytes(*number),
            payload: payload.to_vec(),
        })
    }
}

/// What a room hears from the bus.
#[derive(Debug)]
pub enum Event {
    /// Messages arrive from now on. Earlier ones may be lost.
    Connected,
    Message(Message),
}

enum Command {
    Subscribe(Uuid, UnboundedSender<Event>),
    Unsubscribe(Uuid),
    /// Some of our own messages were lost.
    Lost,
}

pub struct Bus {
    pub instance: Uuid,
    prefix: String,
    commands: UnboundedSender<Command>,
    outgoing: UnboundedSender<(String, Vec<u8>)>,
    waiting_bytes: Arc<AtomicUsize>,
}

/// While Redis is away, more than this is thrown away.
const MAX_WAITING_BYTES: usize = 32 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_millis(300);
const HEARTBEAT: Duration = Duration::from_secs(5);

impl Bus {
    pub fn start(client: redis::Client, redis: ConnectionManager, prefix: &str) -> Self {
        let (commands, received) = unbounded_channel();
        let (outgoing, queue) = unbounded_channel();
        let bus = Self {
            instance: Uuid::new_v4(),
            prefix: format!("{prefix}room:"),
            commands: commands.clone(),
            outgoing,
            waiting_bytes: Arc::default(),
        };
        let listener = Listener {
            client,
            instance: bus.instance,
            prefix: bus.prefix.clone(),
            commands: received,
            rooms: HashMap::new(),
        };
        tokio::spawn(listener.run());
        let waiting_bytes = Arc::clone(&bus.waiting_bytes);
        tokio::spawn(publish_all(redis, queue, commands, waiting_bytes));
        bus
    }

    pub fn subscribe(&self, room: Uuid) -> UnboundedReceiver<Event> {
        let (sender, events) = unbounded_channel();
        let _ = self.commands.send(Command::Subscribe(room, sender));
        events
    }

    pub fn unsubscribe(&self, room: Uuid) {
        let _ = self.commands.send(Command::Unsubscribe(room));
    }

    /// Sends a message to the other instances, in order and without waiting.
    pub fn publish(&self, room: Uuid, kind: Kind, number: u64, payload: Vec<u8>) {
        let message = Message {
            from: self.instance,
            kind,
            number,
            payload,
        };
        let bytes = message.encode();
        let size = bytes.len();
        if self.waiting_bytes.fetch_add(size, Ordering::Relaxed) + size > MAX_WAITING_BYTES {
            self.waiting_bytes.fetch_sub(size, Ordering::Relaxed);
            let _ = self.commands.send(Command::Lost);
            return;
        }
        let _ = self
            .outgoing
            .send((format!("{}{room}", self.prefix), bytes));
    }
}

async fn publish_all(
    mut redis: ConnectionManager,
    mut queue: UnboundedReceiver<(String, Vec<u8>)>,
    commands: UnboundedSender<Command>,
    waiting_bytes: Arc<AtomicUsize>,
) {
    let mut lost = false;
    let mut batch = Vec::new();
    while queue.recv_many(&mut batch, 100).await > 0 {
        let mut pipe = redis::pipe();
        let mut size = 0;
        for (channel, bytes) in batch.drain(..) {
            size += bytes.len();
            pipe.publish(channel, bytes).ignore();
        }
        let sent = timeout(PATIENCE, pipe.query_async::<()>(&mut redis)).await;
        waiting_bytes.fetch_sub(size, Ordering::Relaxed);
        if !matches!(sent, Ok(Ok(()))) {
            if !lost {
                tracing::warn!("Redis does not take messages");
            }
            lost = true;
        } else if lost {
            lost = false;
            let _ = commands.send(Command::Lost);
        }
    }
}

/// Holds the only connection that receives messages.
struct Listener {
    client: redis::Client,
    instance: Uuid,
    prefix: String,
    commands: UnboundedReceiver<Command>,
    rooms: HashMap<Uuid, UnboundedSender<Event>>,
}

impl Listener {
    async fn run(mut self) {
        loop {
            if let Ok(Ok(connection)) = timeout(PATIENCE, self.client.get_async_pubsub()).await {
                self.listen(connection).await;
                tracing::warn!("lost the Redis connection for messages");
            }
            let retry_at = Instant::now() + RETRY;
            loop {
                tokio::select! {
                    command = self.commands.recv() => match command {
                        Some(Command::Subscribe(room, events)) => {
                            self.rooms.insert(room, events);
                        }
                        Some(Command::Unsubscribe(room)) => {
                            self.rooms.remove(&room);
                        }
                        Some(Command::Lost) => {}
                        None => return,
                    },
                    () = sleep_until(retry_at) => break,
                }
            }
        }
    }

    /// Returns when the connection does not work anymore.
    async fn listen(&mut self, connection: redis::aio::PubSub) {
        let (mut sink, mut messages) = connection.split();
        let channels: Vec<_> = self.rooms.keys().map(|room| self.channel(*room)).collect();
        for channels in channels.chunks(100) {
            if !matches!(
                timeout(PATIENCE, sink.subscribe(channels)).await,
                Ok(Ok(()))
            ) {
                return;
            }
        }
        self.tell_everyone();

        let heartbeat = sleep(HEARTBEAT);
        tokio::pin!(heartbeat);
        loop {
            let answered = tokio::select! {
                message = messages.next() => {
                    let Some(message) = message else { return };
                    self.deliver(message.get_channel_name(), message.get_payload_bytes());
                    true
                }
                command = self.commands.recv() => match command {
                    Some(Command::Subscribe(room, events)) => {
                        let channel = self.channel(room);
                        self.rooms.insert(room, events);
                        let done = timeout(PATIENCE, sink.subscribe(channel)).await;
                        let done = matches!(done, Ok(Ok(())));
                        if done && let Some(events) = self.rooms.get(&room) {
                            let _ = events.send(Event::Connected);
                        }
                        done
                    }
                    Some(Command::Unsubscribe(room)) => {
                        self.rooms.remove(&room);
                        let channel = self.channel(room);
                        matches!(timeout(PATIENCE, sink.unsubscribe(channel)).await, Ok(Ok(())))
                    }
                    Some(Command::Lost) => {
                        self.tell_everyone();
                        true
                    }
                    None => return,
                },
                () = &mut heartbeat => {
                    heartbeat.as_mut().reset(Instant::now() + HEARTBEAT);
                    // The type of the answer depends on the protocol version.
                    let answer = sink.ping::<redis::Value>();
                    matches!(timeout(PATIENCE, answer).await, Ok(Ok(_)))
                }
            };
            if !answered {
                return;
            }
        }
    }

    fn channel(&self, room: Uuid) -> String {
        format!("{}{room}", self.prefix)
    }

    fn tell_everyone(&self) {
        for events in self.rooms.values() {
            let _ = events.send(Event::Connected);
        }
    }

    fn deliver(&self, channel: &str, bytes: &[u8]) {
        let room = channel.strip_prefix(&self.prefix);
        let events = room
            .and_then(|room| room.parse().ok())
            .and_then(|room: Uuid| self.rooms.get(&room));
        let (Some(events), Some(message)) = (events, Message::decode(bytes)) else {
            return;
        };
        if message.from != self.instance {
            let _ = events.send(Event::Message(message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_encoding_and_garbage_is_ignored() {
        let message = Message {
            from: Uuid::from_u128(7),
            kind: Kind::PresenceChange,
            number: u64::MAX - 1,
            payload: b"payload".to_vec(),
        };
        let bytes = message.encode();
        assert_eq!(Message::decode(&bytes), Some(message));
        for end in 0..25 {
            assert_eq!(Message::decode(&bytes[..end]), None);
        }
        let mut unknown = bytes;
        unknown[16] = 0;
        assert_eq!(Message::decode(&unknown), None);
    }
}
