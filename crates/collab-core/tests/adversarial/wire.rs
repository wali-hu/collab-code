//! Writes the Yjs update encoding, version 1, without any checks.

use collab_core::{Frame, ReceiveError, Received, SyncEngine};

/// Sends an update to the server's copy as a client would.
pub fn send(room: &mut SyncEngine, update: Vec<u8>) -> Result<Received, ReceiveError> {
    room.receive(&Frame::Update { seq: 1, update }.encode())
}

pub fn number(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

pub fn string(text: &str) -> Vec<u8> {
    [number(text.len() as u64), text.as_bytes().to_vec()].concat()
}

pub type Id = (u64, u32);

fn id((client, clock): Id) -> Vec<u8> {
    [number(client), number(clock.into())].concat()
}

/// A block with content type `kind`, placed between two existing characters.
pub fn block(kind: u8, left: Option<Id>, right: Option<Id>, content: &[u8]) -> Vec<u8> {
    let mut info = kind;
    let mut bytes = Vec::new();
    if let Some(left) = left {
        info |= 0x80;
        bytes.extend(id(left));
    }
    if let Some(right) = right {
        info |= 0x40;
        bytes.extend(id(right));
    }
    if left.is_none() && right.is_none() {
        bytes.push(1);
        bytes.extend(string("content"));
    }
    [&[info], &bytes[..], content].concat()
}

pub fn text_block(left: Option<Id>, right: Option<Id>, text: &str) -> Vec<u8> {
    block(4, left, right, &string(text))
}

/// One client's blocks, followed by a delete set of `(client, clock, length)`.
pub fn update(client: u64, clock: u64, blocks: &[Vec<u8>], deletes: &[(u64, u64, u64)]) -> Vec<u8> {
    let mut bytes = number(u64::from(!blocks.is_empty()));
    if !blocks.is_empty() {
        bytes.extend(number(blocks.len() as u64));
        bytes.extend(number(client));
        bytes.extend(number(clock));
        bytes.extend(blocks.concat());
    }
    bytes.extend(number(deletes.len() as u64));
    for &(client, clock, length) in deletes {
        bytes.extend(number(client));
        bytes.extend(number(1));
        bytes.extend(number(clock));
        bytes.extend(number(length));
    }
    bytes
}
