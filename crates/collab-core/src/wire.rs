//! Checks incoming bytes before yrs decodes them.
//!
//! yrs is built for peers that trust each other. With hostile bytes, version
//! 0.28.2 can cut oversized client IDs down to someone else's ID, overflow
//! clocks, and read freed memory when shared types are deleted in unusual ways.
//!
//! A document here is a single plain text, so an honest client only ever sends
//! text, deletions and gaps. This module accepts exactly that part of the
//! format and refuses everything else, so the risky parts of yrs are never
//! reached. Reading stops at the first problem and nothing is allocated from a
//! length the sender claims.
//!
//! The format is the Yjs update encoding, version 1. In short:
//!
//! ```text
//! update     = count, { blocks, client, clock, { block } }, delete set
//! delete set = count, { client, count, { clock, length } }
//! ```

use std::collections::HashSet;

/// Name of the shared text inside the yrs document.
pub const TEXT_NAME: &str = "content";

/// Client IDs have 53 bits, the largest whole number JavaScript can count to.
pub const MAX_CLIENT_ID: u64 = (1 << 53) - 1;

const GC: u8 = 0;
const DELETED: u8 = 1;
const STRING: u8 = 4;
const SKIP: u8 = 10;
const HAS_ORIGIN: u8 = 0x80;
const HAS_RIGHT_ORIGIN: u8 = 0x40;

#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

/// Returns the number of blocks and deleted ranges in the update.
pub fn check_update(bytes: &[u8]) -> Result<usize, Malformed> {
    let mut input = Input(bytes);
    let mut parts = 0;

    let mut clients = HashSet::new();
    for _ in 0..input.u32()? {
        let blocks = input.u32()?;
        if !clients.insert(input.client()?) {
            return Err(Malformed);
        }
        let mut clock = input.u32()?;
        for _ in 0..blocks {
            clock = advance(clock, input.block()?)?;
            parts += 1;
        }
    }

    clients.clear();
    for _ in 0..input.u32()? {
        if !clients.insert(input.client()?) {
            return Err(Malformed);
        }
        let mut end = 0;
        for _ in 0..input.u32()? {
            let start = input.u32()?;
            if start < end {
                return Err(Malformed);
            }
            end = advance(start, input.u32()?)?;
            parts += 1;
        }
    }
    input.finish()?;
    Ok(parts)
}

pub fn check_state_vector(bytes: &[u8]) -> Result<(), Malformed> {
    let mut input = Input(bytes);
    let mut clients = HashSet::new();
    for _ in 0..input.u32()? {
        if !clients.insert(input.client()?) {
            return Err(Malformed);
        }
        input.u32()?;
    }
    input.finish()
}

/// Moves a clock forward. Empty parts and clocks beyond 32 bits are refused.
fn advance(clock: u32, length: u32) -> Result<u32, Malformed> {
    if length == 0 {
        return Err(Malformed);
    }
    clock.checked_add(length).ok_or(Malformed)
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn byte(&mut self) -> Result<u8, Malformed> {
        let (&first, rest) = self.0.split_first().ok_or(Malformed)?;
        self.0 = rest;
        Ok(first)
    }

    /// Reads a number in its shortest encoding, seven bits per byte.
    fn number(&mut self, max: u64) -> Result<u64, Malformed> {
        let mut value = 0;
        for shift in (0..63).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if value > max {
                return Err(Malformed);
            }
            if byte < 0x80 {
                let is_shortest = byte != 0 || shift == 0;
                return if is_shortest {
                    Ok(value)
                } else {
                    Err(Malformed)
                };
            }
        }
        Err(Malformed)
    }

    fn u32(&mut self) -> Result<u32, Malformed> {
        self.number(u32::MAX.into()).map(|n| n as u32)
    }

    fn client(&mut self) -> Result<u64, Malformed> {
        self.number(MAX_CLIENT_ID)
    }

    /// Position of one character: who inserted it, and their clock at the time.
    fn id(&mut self) -> Result<(), Malformed> {
        self.client()?;
        self.u32()?;
        Ok(())
    }

    fn string(&mut self) -> Result<&'a str, Malformed> {
        let length = self.u32()? as usize;
        let (text, rest) = self.0.split_at_checked(length).ok_or(Malformed)?;
        self.0 = rest;
        std::str::from_utf8(text).map_err(|_| Malformed)
    }

    /// Returns the block's length in characters, counted as UTF-16 units.
    fn block(&mut self) -> Result<u32, Malformed> {
        let info = self.byte()?;
        match info {
            GC | SKIP => return self.u32(),
            _ => {}
        }
        if info & HAS_ORIGIN != 0 {
            self.id()?;
        }
        if info & HAS_RIGHT_ORIGIN != 0 {
            self.id()?;
        }
        if info & (HAS_ORIGIN | HAS_RIGHT_ORIGIN) == 0 {
            // Without neighbours a block names its parent, which is our text.
            if self.byte()? != 1 || self.string()? != TEXT_NAME {
                return Err(Malformed);
            }
        }
        // The remaining bit marks an entry in a map, which we never have.
        match info & !(HAS_ORIGIN | HAS_RIGHT_ORIGIN) {
            DELETED => self.u32(),
            STRING => {
                let units = self.string()?.encode_utf16().count();
                u32::try_from(units).map_err(|_| Malformed)
            }
            _ => Err(Malformed),
        }
    }

    fn finish(self) -> Result<(), Malformed> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Malformed)
        }
    }
}
