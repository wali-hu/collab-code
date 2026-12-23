use std::sync::Arc;

use collab_core::{ClientMessage, Frame, FrameError, Limits, ReceiveError, SyncEngine};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine};
use crate::wire::send;

fn small(client_id: u64, max_text_bytes: usize, max_state_bytes: usize) -> SyncEngine {
    let limits = Limits {
        max_text_bytes,
        max_state_bytes,
        ..Limits::default()
    };
    SyncEngine::with_limits(client_id, Arc::new(|| 0_u64), limits)
}

/// Text that waits for a missing update is invisible, but it still counts.
#[wasm_bindgen_test(unsupported = test)]
fn held_back_text_cannot_be_used_to_pass_the_limit() {
    let mut attacker = engine(9);
    let first = attacker.local_edit(&[edit(0, 0, "x")]).unwrap();
    let rest: Vec<_> = (0..20)
        .map(|_| {
            attacker
                .local_edit(&[edit(1, 1, &"y".repeat(100))])
                .unwrap()
        })
        .collect();

    let mut room = small(1, 1_000, 1 << 20);
    for update in &rest {
        // Whether these are accepted does not matter, as long as the limit holds.
        let _ = send(&mut room, update.clone());
        assert_eq!(room.text(), "");
    }
    send(&mut room, first).unwrap();
    let refused = rest
        .into_iter()
        .filter(|u| send(&mut room, u.clone()).is_err());
    assert!(refused.count() > 0);
    assert!(room.text().len() <= 1_000, "{} bytes", room.text().len());
}

/// Updates that build on missing ones are not refused, but the state limit has
/// to hold when they are sent again.
#[wasm_bindgen_test(unsupported = test)]
fn held_back_data_cannot_be_used_to_pass_the_state_limit() {
    let mut attacker = engine(9);
    let first = attacker.local_edit(&[edit(0, 0, "x")]).unwrap();
    let mut room = small(1, 1 << 20, 10_000);
    let rest: Vec<_> = (0..200)
        .map(|_| {
            attacker
                .local_edit(&[edit(1, 1, &"y".repeat(100))])
                .unwrap()
        })
        .collect();
    for update in &rest {
        assert!(send(&mut room, update.clone()).unwrap().waiting);
    }
    send(&mut room, first).unwrap();
    let refused = rest
        .into_iter()
        .filter(|u| send(&mut room, u.clone()).is_err());
    assert!(refused.count() > 0);
    let state_vector = vec![0];
    let request = Frame::SyncRequest { state_vector }.encode();
    let state = room.receive(&request).unwrap().reply.unwrap();
    assert!(state.len() <= 10_000 + 5, "{} bytes", state.len());
}

/// Deleting and typing at the limit must keep working for honest users.
#[wasm_bindgen_test(unsupported = test)]
fn a_full_document_can_still_be_edited() {
    let (mut client, mut server) = (small(1, 1_000, 1 << 20), small(2, 1_000, 1 << 20));
    let fill = client
        .local_edit(&[edit(0, 0, &"a".repeat(1_000))])
        .unwrap();
    server.apply_update(&fill).unwrap();
    for i in 0..500 {
        let update = client.local_edit(&[edit(i, i + 1, "b")]).unwrap();
        send(&mut server, update).unwrap();
    }
    assert_eq!(server.text(), "b".repeat(500) + &"a".repeat(500));
}

/// The size estimate must never be lower than the real size.
#[wasm_bindgen_test(unsupported = test)]
fn state_never_grows_past_its_limit() {
    let mut rng = fastrand::Rng::with_seed(3);
    let (mut client, mut server) = (engine(1), small(2, 1 << 20, 5_000));
    let start = client
        .local_edit(&[edit(0, 0, &"a".repeat(1_000))])
        .unwrap();
    server.apply_update(&start).unwrap();
    for _ in 0..5_000 {
        // Insertions in the middle split blocks, which costs the most.
        let at = rng.u32(..1_000);
        let update = client.local_edit(&[edit(at, at, "b")]).unwrap();
        let result = send(&mut server, update);
        let request = Frame::SyncRequest {
            state_vector: vec![0],
        }
        .encode();
        let state = server.receive(&request).unwrap().reply.unwrap();
        assert!(state.len() <= 5_000 + 5, "{} bytes", state.len());
        if result.is_err() {
            assert!(state.len() > 4_800, "refused at only {} bytes", state.len());
            return;
        }
    }
    panic!("the limit was never reached");
}

/// The server sends a whole document in one frame, which can be over 1 MiB.
#[wasm_bindgen_test(unsupported = test)]
fn a_browser_accepts_a_large_document_but_the_server_does_not() {
    let frame = vec![0xff; 2 << 20];
    let mut browser = SyncEngine::with_limits(1, Arc::new(|| 0_u64), Limits::for_browser());
    assert!(!matches!(
        browser.receive(&frame),
        Err(ReceiveError::Frame(FrameError::TooLarge { .. }))
    ));
    assert!(matches!(
        engine(2).receive(&frame),
        Err(ReceiveError::Frame(FrameError::TooLarge { .. }))
    ));
}

#[wasm_bindgen_test(unsupported = test)]
fn a_cursor_message_cannot_carry_an_identity() {
    for extra in [r#""name":"root""#, r##""color":"#f00""##, r#""conn_id":1"#] {
        let json = format!(r#"{{"t":"cursor","anchor":"AA","head":"AA",{extra}}}"#);
        ClientMessage::parse(&json).expect_err(extra);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[should_panic(expected = "53 bits")]
fn an_engine_with_an_oversized_client_id_cannot_be_created() {
    engine(1 << 53);
}
