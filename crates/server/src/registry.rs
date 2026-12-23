//! The rooms that are open on this instance.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use actix_web::web::Bytes;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use uuid::Uuid;

use crate::app::App;
use crate::bus::{Bus, Kind};
use crate::room::{self, Visitor};

const MAX_CONNECTIONS: usize = 150;

pub enum Command {
    Join(Box<Visitor>),
    /// The permit limits how much one client can have waiting here.
    Binary(Uuid, Bytes, OwnedSemaphorePermit),
    Text(Uuid, String, OwnedSemaphorePermit),
    Leave(Uuid),
    LinksReset(u64),
    RoomDeleted,
}

#[derive(Default)]
pub struct Registry {
    rooms: Mutex<HashMap<Uuid, Room>>,
}

struct Room {
    commands: UnboundedSender<Command>,
    connections: Arc<AtomicUsize>,
}

/// One connection's place in a room. Dropping it leaves the room.
pub struct Seat {
    connection: Uuid,
    commands: UnboundedSender<Command>,
    connections: Arc<AtomicUsize>,
}

impl Seat {
    pub fn send(&self, command: Command) {
        // Fails only when the room has ended. It has closed us then.
        let _ = self.commands.send(command);
    }

    pub fn leave(&self) {
        self.send(Command::Leave(self.connection));
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.leave();
        self.connections.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Registry {
    /// Enters a room, and opens it if necessary. Returns `None` if it is full.
    pub fn join(&self, app: &Arc<App>, id: Uuid, visitor: Visitor) -> Option<Seat> {
        let mut rooms = self.rooms.lock().unwrap();
        if rooms.get(&id).is_none_or(|room| room.commands.is_closed()) {
            let (commands, received) = unbounded_channel();
            app.runtime.spawn(room::run(Arc::clone(app), id, received));
            let connections = Arc::default();
            rooms.insert(
                id,
                Room {
                    commands,
                    connections,
                },
            );
        }
        let room = &rooms[&id];
        if room.connections.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
            return None;
        }
        room.connections.fetch_add(1, Ordering::Relaxed);
        let seat = Seat {
            connection: visitor.connection,
            commands: room.commands.clone(),
            connections: Arc::clone(&room.connections),
        };
        seat.send(Command::Join(Box::new(visitor)));
        Some(seat)
    }

    /// Tells a room on this instance about a change that its owner made.
    pub fn control(&self, id: Uuid, kind: Kind, number: u64) {
        let command = match kind {
            Kind::LinksReset => Command::LinksReset(number),
            Kind::RoomDeleted => Command::RoomDeleted,
            _ => return,
        };
        if let Some(room) = self.rooms.lock().unwrap().get(&id) {
            let _ = room.commands.send(command);
        }
    }

    /// Ends a room if nobody is in it or on the way in.
    pub fn close_if_empty(
        &self,
        id: Uuid,
        commands: &mut UnboundedReceiver<Command>,
        bus: &Bus,
    ) -> bool {
        let mut rooms = self.rooms.lock().unwrap();
        let is_empty = commands.is_empty()
            && rooms
                .get(&id)
                .is_none_or(|room| room.connections.load(Ordering::Relaxed) == 0);
        if is_empty {
            commands.close();
            rooms.remove(&id);
            // Under the lock, because the next room of this ID subscribes again.
            bus.unsubscribe(id);
        }
        is_empty
    }

    /// Ends a room in any case. People can enter again, and get a new one.
    pub fn close(&self, id: Uuid, commands: &mut UnboundedReceiver<Command>, bus: &Bus) {
        let mut rooms = self.rooms.lock().unwrap();
        commands.close();
        rooms.remove(&id);
        bus.unsubscribe(id);
    }

    /// Whether all rooms have ended. That includes rooms that crashed.
    pub fn is_empty(&self) -> bool {
        let rooms = self.rooms.lock().unwrap();
        rooms.values().all(|room| room.commands.is_closed())
    }
}
