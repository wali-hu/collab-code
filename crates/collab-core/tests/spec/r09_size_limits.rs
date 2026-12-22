//! R9: size limits are checked before an edit is applied.

use std::sync::Arc;

use collab_core::{CloseCode, EditError, Frame, Limits, SyncEngine};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine, js_len};

const KIB: usize = 1024;
const MAX_TEXT: usize = 512 * KIB;
const MAX_FRAME: usize = 1024 * KIB;

fn update_frame(update: Vec<u8>) -> Vec<u8> {
    Frame::Update { seq: 1, update }.encode()
}

#[wasm_bindgen_test(unsupported = test)]
fn r09_text_of_exactly_512_kib_is_accepted() {
    // The limit counts UTF-8 bytes, so "é" (two bytes) fits half as often.
    for text in ["a".repeat(MAX_TEXT), "é".repeat(MAX_TEXT / 2)] {
        assert_eq!(text.len(), MAX_TEXT);
        let (mut client, mut server) = (engine(1), engine(2));
        let update = client.local_edit(&[edit(0, 0, &text)]).unwrap();
        server.receive(&update_frame(update)).unwrap();
        assert!(client.text() == text && server.text() == text);
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn r09_reaching_the_limit_in_two_steps_is_accepted() {
    let (mut client, mut server) = (engine(1), engine(2));
    for (at, size) in [(0, MAX_TEXT - 1), (MAX_TEXT as u32 - 1, 1)] {
        let update = client
            .local_edit(&[edit(at, at, &"a".repeat(size))])
            .unwrap();
        server.receive(&update_frame(update)).unwrap();
    }
    assert_eq!(server.text().len(), MAX_TEXT);
}

#[wasm_bindgen_test(unsupported = test)]
fn r09_edit_over_the_text_limit_closes_with_4409() {
    // Each client is within the limit alone, but not together.
    let (mut a, mut b, mut server) = (engine(1), engine(2), engine(3));
    let from_a = a.local_edit(&[edit(0, 0, &"a".repeat(300 * KIB))]).unwrap();
    let from_b = b.local_edit(&[edit(0, 0, &"b".repeat(300 * KIB))]).unwrap();
    server.receive(&update_frame(from_a)).unwrap();
    let before = (server.text(), server.state_vector());

    let error = server.receive(&update_frame(from_b)).unwrap_err();
    assert_eq!(error.close_code(), CloseCode::DocumentTooLarge);
    assert!((server.text(), server.state_vector()) == before);
}

#[wasm_bindgen_test(unsupported = test)]
fn r09_local_edit_over_the_text_limit_is_refused() {
    let mut client = engine(1);
    let full = "é".repeat(MAX_TEXT / 2);
    client.local_edit(&[edit(0, 0, &full)]).unwrap();
    let before = client.state_vector();

    let end = js_len(&full);
    let result = client.local_edit(&[edit(end, end, "x")]);
    assert_eq!(result, Err(EditError::DocumentTooLarge));
    assert!(client.text() == full && client.state_vector() == before);

    // Replacing text without growing it still works.
    client.local_edit(&[edit(0, 1, "é")]).unwrap();
}

#[wasm_bindgen_test(unsupported = test)]
fn r09_frame_over_1_mib_closes_with_1009() {
    let mut server = engine(1);
    let mut frame = vec![0xff; MAX_FRAME + 1];
    frame[0] = 0x03;
    let error = server.receive(&frame).unwrap_err();
    assert_eq!(error.close_code(), CloseCode::FrameTooLarge);

    // One byte less passes the size check and fails as invalid data instead.
    frame.pop();
    let error = server.receive(&frame).unwrap_err();
    assert_eq!(error.close_code(), CloseCode::Malformed);
}

/// Deleted text leaves traces, so a document can grow while its text is empty.
#[wasm_bindgen_test(unsupported = test)]
fn r09_edit_over_the_state_limit_closes_with_4409() {
    let limits = Limits {
        max_state_bytes: 2 * KIB,
        ..Limits::default()
    };
    let mut server = SyncEngine::with_limits(1, Arc::new(|| 0_u64), limits);

    for client_id in 2..2_000 {
        let mut client = engine(client_id);
        client.local_edit(&[edit(0, 0, "x")]).unwrap();
        client.local_edit(&[edit(0, 1, "")]).unwrap();
        let request = Frame::SyncRequest {
            state_vector: server.state_vector(),
        };
        let reply = client.receive(&request.encode()).unwrap().reply.unwrap();

        let before = (server.text(), server.state_vector());
        if let Err(error) = server.receive(&reply) {
            assert_eq!(error.close_code(), CloseCode::DocumentTooLarge);
            assert_eq!((server.text(), server.state_vector()), before);
            return;
        }
        assert_eq!(server.text(), "");
    }
    panic!("the state limit was never enforced");
}
