//! Messages on their way to one client.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use actix_web::web::Bytes;
use bytestring::ByteString;
use tokio::sync::Notify;

use crate::close;

const MAX_MESSAGES: usize = 256;
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outgoing {
    Binary(Bytes),
    /// JSON. Copies share the same memory, like those of `Bytes`.
    Text(ByteString),
    Pong(Bytes),
}

impl Outgoing {
    pub fn text(text: String) -> Self {
        Self::Text(text.into())
    }

    fn len(&self) -> usize {
        match self {
            Self::Binary(bytes) | Self::Pong(bytes) => bytes.len(),
            Self::Text(text) => text.len(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Message(Outgoing),
    Close(u16),
}

/// Never blocks the sender. A client that does not read fast enough is given
/// up (R28).
#[derive(Clone, Default)]
pub struct Outbox(Arc<Inner>);

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    changed: Notify,
    closing: Notify,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Outgoing>,
    bytes: usize,
    close: Option<u16>,
}

impl Outbox {
    pub fn send(&self, message: Outgoing) {
        let mut state = self.0.state.lock().unwrap();
        if state.close.is_some() {
            return;
        }
        let bytes = state.bytes + message.len();
        // A single message may be larger, because some documents are.
        let is_full = state.queue.len() >= MAX_MESSAGES || bytes > MAX_BYTES;
        if is_full && !state.queue.is_empty() {
            *state = State {
                close: Some(close::TOO_SLOW),
                ..State::default()
            };
            self.0.closing.notify_waiters();
        } else {
            state.bytes = bytes;
            state.queue.push_back(message);
        }
        self.0.changed.notify_one();
    }

    /// Closes the connection after the messages that are already in the queue.
    /// Only the first reason counts.
    pub fn close(&self, code: u16) {
        let mut state = self.0.state.lock().unwrap();
        if state.close.is_none() {
            state.close = Some(code);
            self.0.closing.notify_waiters();
            self.0.changed.notify_one();
        }
    }

    pub fn close_code(&self) -> Option<u16> {
        self.0.state.lock().unwrap().close
    }

    pub async fn next(&self) -> Next {
        loop {
            {
                let mut state = self.0.state.lock().unwrap();
                if let Some(message) = state.queue.pop_front() {
                    state.bytes -= message.len();
                    return Next::Message(message);
                }
                if let Some(code) = state.close {
                    return Next::Close(code);
                }
            }
            self.0.changed.notified().await;
        }
    }

    /// Waits until someone closes the connection.
    pub async fn closing(&self) -> u16 {
        loop {
            let closing = self.0.closing.notified();
            tokio::pin!(closing);
            closing.as_mut().enable();
            if let Some(code) = self.close_code() {
                return code;
            }
            closing.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(size: usize) -> Outgoing {
        Outgoing::Binary(vec![0; size].into())
    }

    #[tokio::test]
    async fn a_full_queue_closes_the_connection() {
        for (count, size) in [(MAX_MESSAGES, 1), (4, MAX_BYTES / 4)] {
            let outbox = Outbox::default();
            for _ in 0..count {
                outbox.send(message(size));
            }
            assert_eq!(outbox.close_code(), None);
            outbox.send(message(size));
            outbox.close(1012);
            assert_eq!(outbox.closing().await, 4408);
            assert_eq!(outbox.next().await, Next::Close(4408));
        }
    }

    #[tokio::test]
    async fn queued_messages_arrive_before_the_close() {
        let outbox = Outbox::default();
        outbox.send(message(2 * MAX_BYTES));
        outbox.close(1012);
        outbox.send(message(1));
        assert_eq!(outbox.next().await, Next::Message(message(2 * MAX_BYTES)));
        assert_eq!(outbox.next().await, Next::Close(1012));
    }
}
