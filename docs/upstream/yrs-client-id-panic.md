# Draft: client IDs of 2^53 or more in yrs

**Status: draft for review, not posted.**

**This problem is already reported upstream** as [y-crdt/y-crdt#743](https://github.com/y-crdt/y-crdt/issues/743), open since 6 November 2026. That issue shows the panic and the cut-off ID with a state vector. A second issue would be a duplicate, so the text below is written as a **comment on #743**. It adds one new point: in release builds, an update can delete another client's text.

Checked on 23 December 2026 with yrs 0.28.2, the latest release, and Rust 1.96.0 on Linux x86-64.

---

## Proposed comment

This also affects `Update::decode_v1`, and in release builds the cut-off ID can change another client's data. Here an update that names client 2^53 + 1 deletes a character written by client 1.

**Version:** yrs 0.28.2, default features, Rust 1.96.0, Linux x86-64

**Reproducer**

```rust
use yrs::updates::decoder::Decode;
use yrs::{Doc, GetString, Text, Transact, Update};

// 2^53 + 1 as a lib0 variable-length integer.
const ID: [u8; 8] = [0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x10];

fn main() {
    let doc = Doc::with_client_id(1);
    let text = doc.get_or_insert_text("t");
    text.insert(&mut doc.transact_mut(), 0, "hello");

    // No blocks. Delete set: client 2^53 + 1, clock 0, length 1.
    let update = [&[0, 1], &ID[..], &[1, 0, 1]].concat();
    let update = Update::decode_v1(&update);
    println!("update: {update:?}");
    doc.transact_mut().apply_update(update.unwrap()).unwrap();
    println!("text:   {:?}", text.get_string(&doc.transact()));
}
```

**Expected:** client 1's text stays `"hello"` in both build types. An ID that does not fit in 53 bits is either refused or kept as a different client, but never treated as client 1.

**Actual, debug build:**

```text
thread 'main' panicked at yrs-0.28.2/src/block.rs:93:13:
assertion failed: value & Self::MASK == 0
```

**Actual, release build:** the ID becomes client 1, and the update is applied to that client's text.

```text
update: Ok( { delete set:  { 1: [[0..1, ()]] } })
text:   "ello"
```

**Cause:** `ClientID::new` checks the range with `debug_assert!`, and `ClientID::get` masks the upper bits.

I saw in #685 that rejecting these IDs was declined because some projects use yrs without Yjs and with larger IDs. With 0.28.2 those projects are affected too, because two IDs that share their lower 53 bits become the same client. If rejecting by default is not an option, a checked decode for servers with untrusted clients would already help, or a note in the documentation that such IDs must be filtered first.

---

## Notes for the reviewer

- Pull request [#685](https://github.com/y-crdt/y-crdt/pull/685) proposed refusing these IDs and was closed without merging on 3 November 2026. The maintainer wrote that some people use yrs without Yjs and with IDs above 2^53. The comment takes that into account.
- The output above comes from running exactly this code.
- collab-code is not affected: `collab-core` refuses such IDs before yrs decodes them.
