//! R8: malformed input never crashes the server or affects another room.

use collab_core::{ClientMessage, CloseCode, Frame};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine};

#[wasm_bindgen_test(unsupported = test)]
fn r08_malformed_frames_are_rejected_with_4400() {
    let mut room = engine(1);
    room.local_edit(&[edit(0, 0, "content")]).unwrap();
    let before = (room.text(), room.state_vector());

    let cases: [(&str, &[u8]); 9] = [
        ("empty frame", &[]),
        ("type zero", &[0x00]),
        ("unknown type", &[0x7f, 1, 2, 3]),
        ("update without a full number", &[0x03, 0, 0]),
        ("update without a payload", &[0x03, 0, 0, 0, 0]),
        (
            "update with an invalid payload",
            &[0x03, 0, 0, 0, 0, 0xff, 0xff, 0xff],
        ),
        (
            "sync reply with an invalid payload",
            &[0x02, 0, 0, 0, 0, 0xff, 0xff, 0xff],
        ),
        (
            "sync request with an invalid payload",
            &[0x01, 0xff, 0xff, 0xff],
        ),
        ("ack without a full number", &[0x04, 1]),
    ];
    for (name, bytes) in cases {
        let error = room.receive(bytes).expect_err(name);
        assert_eq!(error.close_code(), CloseCode::Malformed, "{name}");
        assert_eq!((room.text(), room.state_vector()), before, "{name}");
    }
}

/// Client IDs of 2^53 and above make yrs 0.28.2 panic while decoding, so they
/// have to be stopped before that. Native only: WASM cannot recover from panics.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn r08_oversized_client_ids_are_rejected_with_4400() {
    // 2^53 as a variable-length integer.
    const ID: [u8; 8] = [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x10];
    let mut room = engine(1);
    room.local_edit(&[edit(0, 0, "content")]).unwrap();
    let before = (room.text(), room.state_vector());

    // One client with clock 0, and one client with one block.
    let state_vector = [&[1], &ID[..], &[0]].concat();
    let update = [&[1, 1], &ID[..], &[0, 0, 0]].concat();
    for frame in [
        Frame::SyncRequest { state_vector },
        Frame::Update { seq: 1, update },
    ] {
        let error = room.receive(&frame.encode()).unwrap_err();
        assert_eq!(error.close_code(), CloseCode::Malformed, "{frame:?}");
        assert_eq!((room.text(), room.state_vector()), before);
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn r08_invalid_json_is_rejected_with_4400() {
    for json in [
        "",
        "{",
        "[]",
        "null",
        r#"{"t":"unknown"}"#,
        r#"{"t":"cursor"}"#,
    ] {
        let error = ClientMessage::parse(json).expect_err(json);
        assert_eq!(error.close_code(), CloseCode::Malformed, "{json}");
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn r08_valid_messages_are_accepted() {
    let frames = [
        Frame::SyncRequest {
            state_vector: vec![0],
        },
        Frame::SyncReply {
            seq: 1,
            update: vec![0, 0],
        },
        Frame::Update {
            seq: 0x0102_0304,
            update: vec![0, 0],
        },
        Frame::Ack { seq: u32::MAX },
    ];
    for frame in frames {
        assert_eq!(Frame::decode(&frame.encode(), 1024), Ok(frame));
    }
    // The number is little-endian, as documented for other clients.
    assert_eq!(Frame::Ack { seq: 0x0102_0304 }.encode(), [0x04, 4, 3, 2, 1]);
    assert_eq!(
        ClientMessage::parse(r#"{"t":"cursor","anchor":"AA","head":"AB"}"#),
        Ok(ClientMessage::Cursor {
            anchor: "AA".into(),
            head: "AB".into()
        })
    );
}

#[cfg(not(target_arch = "wasm32"))]
mod properties {
    use proptest::prelude::*;

    use super::*;

    /// 5,000 random and 5,000 mutated frames: 10,000 in total.
    const CASES: u32 = 5_000;

    /// Sends `bytes` to one room and checks that a second room still works.
    fn check(bytes: &[u8]) -> Result<(), TestCaseError> {
        let (mut attacked, mut other) = (engine(1), engine(2));
        attacked.local_edit(&[edit(0, 0, "content 😀")]).unwrap();
        let before = (attacked.text(), attacked.state_vector());

        if let Err(error) = attacked.receive(bytes) {
            prop_assert_eq!(error.close_code(), CloseCode::Malformed);
            prop_assert_eq!((attacked.text(), attacked.state_vector()), before);
        }
        // Whatever happened, both rooms can still be used.
        attacked.local_edit(&[edit(0, 0, "x")]).unwrap();
        other.local_edit(&[edit(0, 0, "fine")]).unwrap();
        prop_assert_eq!(other.text(), "fine");
        Ok(())
    }

    fn valid_frame() -> Vec<u8> {
        let mut author = engine(3);
        author.local_edit(&[edit(0, 0, "hello 😀 world")]).unwrap();
        let update = author.local_edit(&[edit(2, 9, "é\r\n")]).unwrap();
        Frame::Update { seq: 7, update }.encode()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(CASES))]

        #[test]
        fn r08_random_frames_never_break_a_room(
            // Mostly known frame types, so the bytes reach the payload decoder.
            kind in 0_u8..6,
            body in prop::collection::vec(any::<u8>(), 0..256),
        ) {
            let mut bytes = vec![kind];
            bytes.extend(body);
            check(&bytes)?;
        }

        #[test]
        fn r08_mutated_frames_never_break_a_room(
            changes in prop::collection::vec(any::<(prop::sample::Index, u8)>(), 1..6),
            cut in any::<Option<prop::sample::Index>>(),
        ) {
            let mut bytes = valid_frame();
            for (index, value) in changes {
                let i = index.index(bytes.len());
                bytes[i] = value;
            }
            if let Some(cut) = cut {
                bytes.truncate(cut.index(bytes.len()));
            }
            check(&bytes)?;
        }
    }
}
