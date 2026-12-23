//! Checks incoming bytes before yrs decodes them.
//!
//! yrs is built for peers that trust each other. With hostile bytes, version
//! 0.28.2 can cut oversized client IDs down to someone else's ID, overflow
//! clocks, and read freed memory when shared types are deleted in unusual ways.
//!
//! A document here is a single plain text, so an honest client only ever sends
//! text and deletions. This module accepts exactly that part of the format and
//! refuses everything else, so the risky parts of yrs are never reached. It also
//! reports which earlier edits an update builds on, because yrs must never get
//! an update that it cannot apply yet (see `waiting`). Reading stops at the first
//! problem and nothing is allocated from a length the sender claims.
//!
//! The format is the Yjs update encoding, version 1. In short:
//!
//! ```text
//! update     = count, { blocks, client, clock, { block } }, delete set
//! delete set = count, { client, count, { clock, length } }
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

/// Name of the shared text inside the yrs document.
pub const TEXT_NAME: &str = "content";

/// Client IDs have 53 bits, the largest whole number JavaScript can count to.
pub const MAX_CLIENT_ID: u64 = (1 << 53) - 1;

const DELETED: u8 = 1;
const STRING: u8 = 4;
const HAS_ORIGIN: u8 = 0x80;
const HAS_RIGHT_ORIGIN: u8 = 0x40;

/// yrs calculates with clocks as signed 32-bit numbers.
const MAX_CLOCK: u32 = i32::MAX as u32;

#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

/// Position of one character: who inserted it, and their clock at the time.
type Id = (u64, u32);

/// Neighbouring characters of one client, from clock `start` up to before `end`.
#[derive(Debug, Clone, Copy)]
pub struct Stretch {
    pub client: u64,
    pub start: u32,
    pub end: u32,
}

/// What an update contains and what has to be there before it.
#[derive(Debug)]
pub struct Contents {
    /// Clients with new blocks, and their clock after the update.
    pub reaches: HashMap<u64, u32>,
    /// Clients whose earlier edits this update builds on, and the clock that a
    /// document must have reached for each of them.
    pub needs: HashMap<u64, u32>,
    pub blocks: usize,
    /// Characters that the update deletes.
    pub deletions: Vec<Stretch>,
    /// Blocks whose text was already deleted when the update was made.
    pub deleted_blocks: Vec<Stretch>,
}

/// One client's blocks. Their clocks follow each other without gaps.
struct Section {
    start: u32,
    end: u32,
    blocks: Range<usize>,
}

struct Block {
    end: u32,
    neighbours: [Option<Id>; 2],
}

/// Accepts plain text and deletions, in an order in which they can be applied.
pub fn check_update(bytes: &[u8]) -> Result<Contents, Malformed> {
    let mut input = Input(bytes);
    let mut sections = Vec::new();
    let mut blocks = Vec::new();
    let mut deleted_blocks = Vec::new();
    let mut section_of = HashMap::new();
    for _ in 0..input.u32()? {
        let count = input.u32()?;
        let client = input.client()?;
        if count == 0 || section_of.insert(client, sections.len()).is_some() {
            return Err(Malformed);
        }
        let start = input.u32()?;
        let first = blocks.len();
        let mut end = start;
        for _ in 0..count {
            let (kind, length, neighbours) = input.block()?;
            let start = end;
            end = advance(start, length)?;
            if kind == DELETED {
                deleted_blocks.push(Stretch { client, start, end });
            }
            blocks.push(Block { end, neighbours });
        }
        sections.push(Section {
            start,
            end,
            blocks: first..blocks.len(),
        });
    }
    if has_cycle(&sections, &blocks, &section_of) {
        return Err(Malformed);
    }

    let mut needs = HashMap::new();
    let mut need = |client: u64, clock: u32| {
        let inside = section_of
            .get(&client)
            .is_some_and(|&s: &usize| (sections[s].start..=sections[s].end).contains(&clock));
        if clock > 0 && !inside {
            let highest = needs.entry(client).or_insert(clock);
            *highest = clock.max(*highest);
        }
    };
    for &(client, clock) in blocks.iter().flat_map(|b| b.neighbours.iter().flatten()) {
        need(client, clock + 1);
    }

    let mut deletions = Vec::new();
    let mut clients = HashSet::new();
    for _ in 0..input.u32()? {
        let client = input.client()?;
        if !clients.insert(client) {
            return Err(Malformed);
        }
        let mut end = 0;
        for _ in 0..input.u32()? {
            let start = input.u32()?;
            if start < end {
                return Err(Malformed);
            }
            end = advance(start, input.u32()?)?;
            deletions.push(Stretch { client, start, end });
        }
        need(client, end);
    }
    input.finish()?;

    let mut reaches = HashMap::new();
    for (&client, &s) in &section_of {
        let Section { start, end, .. } = sections[s];
        reaches.insert(client, end);
        if start > 0 {
            let highest = needs.entry(client).or_insert(start);
            *highest = start.max(*highest);
        }
    }
    Ok(Contents {
        reaches,
        needs,
        blocks: blocks.len(),
        deletions,
        deleted_blocks,
    })
}

/// Whether some blocks of an update wait for each other, or for themselves.
///
/// Goes through all sections side by side. A section that reaches a block whose
/// neighbour is still to come stops there until that neighbour is done.
fn has_cycle(sections: &[Section], blocks: &[Block], section_of: &HashMap<u64, usize>) -> bool {
    let mut next: Vec<usize> = sections.iter().map(|s| s.blocks.start).collect();
    let mut done: Vec<u32> = sections.iter().map(|s| s.start).collect();
    let mut stopped: BTreeMap<(usize, u32), Vec<usize>> = BTreeMap::new();
    let mut ready: Vec<usize> = (0..sections.len()).collect();
    while let Some(s) = ready.pop() {
        while next[s] < sections[s].blocks.end {
            let block = &blocks[next[s]];
            let missing = block
                .neighbours
                .iter()
                .flatten()
                .find_map(|&(client, clock)| {
                    let &other = section_of.get(&client)?;
                    let to_come = done[other]..sections[other].end;
                    to_come.contains(&clock).then_some((other, clock))
                });
            if let Some(neighbour) = missing {
                stopped.entry(neighbour).or_default().push(s);
                break;
            }
            done[s] = block.end;
            next[s] += 1;
        }
        while let Some((&key, _)) = stopped.range((s, 0)..(s, done[s])).next() {
            ready.extend(stopped.remove(&key).unwrap_or_default());
        }
    }
    next.iter().zip(sections).any(|(&n, s)| n < s.blocks.end)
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

/// Moves a clock forward. Empty parts and clocks beyond the limit are refused.
fn advance(clock: u32, length: u32) -> Result<u32, Malformed> {
    if length == 0 {
        return Err(Malformed);
    }
    clock
        .checked_add(length)
        .filter(|&end| end <= MAX_CLOCK)
        .ok_or(Malformed)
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

    fn id(&mut self) -> Result<Id, Malformed> {
        let client = self.client()?;
        let clock = self.number(u64::from(MAX_CLOCK) - 1)?;
        Ok((client, clock as u32))
    }

    fn string(&mut self) -> Result<&'a str, Malformed> {
        let length = self.u32()? as usize;
        let (text, rest) = self.0.split_at_checked(length).ok_or(Malformed)?;
        self.0 = rest;
        std::str::from_utf8(text).map_err(|_| Malformed)
    }

    /// Returns the block's kind, its length in UTF-16 units, and its left and right
    /// neighbour at the time it was written.
    fn block(&mut self) -> Result<(u8, u32, [Option<Id>; 2]), Malformed> {
        let info = self.byte()?;
        let mut neighbours = [None, None];
        if info & HAS_ORIGIN != 0 {
            neighbours[0] = Some(self.id()?);
        }
        if info & HAS_RIGHT_ORIGIN != 0 {
            neighbours[1] = Some(self.id()?);
        }
        if neighbours == [None, None] {
            // Without neighbours a block names its parent, which is our text.
            if self.byte()? != 1 || self.string()? != TEXT_NAME {
                return Err(Malformed);
            }
        }
        // The remaining bit marks an entry in a map, which we never have.
        let kind = info & !(HAS_ORIGIN | HAS_RIGHT_ORIGIN);
        let length = match kind {
            DELETED => self.u32()?,
            STRING => {
                let units = self.string()?.encode_utf16().count();
                u32::try_from(units).map_err(|_| Malformed)?
            }
            // Includes garbage blocks. yrs makes them only from the children of
            // nested types, and drops text that is attached to them on loading.
            _ => return Err(Malformed),
        };
        Ok((kind, length, neighbours))
    }

    fn finish(self) -> Result<(), Malformed> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Malformed)
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn blocks_that_wait_for_each_other_are_refused_before_yrs_sees_them() {
        // Clients 8 and 9, each with an "x" to the right of `left`.
        let update = |left_of_8: [u8; 2], left_of_9: [u8; 2]| {
            let block = |client, [c, n]: [u8; 2]| [1, client, 0, 0x84, c, n, 1, b'x'];
            let bytes = [&[2][..], &block(8, left_of_8), &block(9, left_of_9), &[0]].concat();
            check_update(&bytes).map(|contents| contents.needs)
        };
        assert_eq!(update([9, 0], [8, 0]), Err(Malformed));
        assert_eq!(update([8, 0], [1, 0]), Err(Malformed));
        assert_eq!(update([9, 0], [1, 4]), Ok(HashMap::from([(1, 5)])));
    }
}
