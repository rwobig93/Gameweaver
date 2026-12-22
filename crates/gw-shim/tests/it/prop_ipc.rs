//! Property tests of the runtime IPC frame codec shared by the shim and Woven: round trips,
//! hostile and truncated frames, the size cap and the handshake proofs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use gw_shim::protocol::{
    ConsoleLine, ExitReason, ExitReport, FrameError, Hex, MAX_FRAME, Message, NONCE_LEN, ProofRole,
    RejectReason, StopMode, Stream, encode, proof, read_message, valid_stdin_line, verify_proof,
};
use proptest::prelude::*;
use uuid::Uuid;

fn decode(bytes: &[u8]) -> Result<Message, FrameError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let mut reader = bytes;
    runtime.block_on(read_message(&mut reader))
}

fn hex() -> impl Strategy<Value = Hex> {
    proptest::collection::vec(any::<u8>(), 0..=NONCE_LEN).prop_map(Hex::new)
}

fn line() -> impl Strategy<Value = ConsoleLine> {
    (
        any::<u64>(),
        prop_oneof![Just(Stream::Out), Just(Stream::Err)],
        any::<i64>(),
        "\\PC{0,64}",
    )
        .prop_map(|(seq, stream, at_ms, text)| ConsoleLine {
            seq,
            stream,
            at_ms,
            text,
        })
}

fn message() -> impl Strategy<Value = Message> {
    let exit = (
        any::<Option<i32>>(),
        any::<Option<i32>>(),
        any::<i64>(),
        prop_oneof![
            Just(ExitReason::Exited),
            Just(ExitReason::Stop),
            Just(ExitReason::Killed),
            Just(ExitReason::Shutdown),
            Just(ExitReason::SpawnFailed)
        ],
        any::<u64>(),
    )
        .prop_map(|(code, signal, at, reason, last_seq)| {
            Message::Exited(ExitReport {
                code,
                signal,
                at,
                reason,
                last_seq,
            })
        });
    prop_oneof![
        (
            any::<u16>(),
            any::<u128>(),
            any::<u128>(),
            "\\PC{0,16}",
            any::<u32>(),
            hex()
        )
            .prop_map(|(protocol, server, launch, shim_version, pid, nonce)| {
                Message::Hello {
                    protocol,
                    server_id: Uuid::from_u128(server),
                    launch_id: Uuid::from_u128(launch),
                    shim_version,
                    pid,
                    nonce,
                }
            }),
        (any::<u16>(), hex(), hex()).prop_map(|(protocol, nonce, proof)| Message::Challenge {
            protocol,
            nonce,
            proof
        }),
        hex().prop_map(|proof| Message::Proof { proof }),
        Just(Message::Welcome),
        Just(Message::Rejected {
            reason: RejectReason::NotAuthorized
        }),
        (any::<u64>(), proptest::collection::vec(line(), 0..8))
            .prop_map(|(from_seq, lines)| Message::ConsoleLines { from_seq, lines }),
        any::<u64>().prop_map(|since_seq| Message::Replay { since_seq }),
        "\\PC{0,64}".prop_map(|line| Message::Stdin { line }),
        prop_oneof![Just(StopMode::Graceful), Just(StopMode::Kill)]
            .prop_map(|mode| Message::Stop { mode }),
        exit,
        Just(Message::ExitedAck),
        any::<u64>().prop_map(|id| Message::Ping { id }),
        any::<u64>().prop_map(|id| Message::Pong { id }),
    ]
}

proptest! {
    #[test]
    fn every_message_round_trips(message in message()) {
        let frame = encode(&message).unwrap();
        prop_assert_eq!(frame.len() - 4, usize::try_from(u32::from_be_bytes(frame[..4].try_into().unwrap())).unwrap());
        prop_assert_eq!(decode(&frame).unwrap(), message);
    }

    #[test]
    fn a_truncated_frame_never_decodes(message in message(), cut in any::<prop::sample::Index>()) {
        let frame = encode(&message).unwrap();
        let end = cut.index(frame.len());
        prop_assert!(decode(&frame[..end]).is_err());
    }

    #[test]
    fn arbitrary_bytes_never_panic_and_accepted_frames_are_stable(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        if let Ok(message) = decode(&bytes) {
            let again = decode(&encode(&message).unwrap()).unwrap();
            prop_assert_eq!(again, message);
        }
    }

    #[test]
    fn a_body_of_arbitrary_bytes_is_refused_or_stable(body in proptest::collection::vec(any::<u8>(), 1..256)) {
        let mut frame = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        match decode(&frame) {
            Ok(message) => prop_assert_eq!(decode(&encode(&message).unwrap()).unwrap(), message),
            Err(e) => prop_assert!(matches!(e, FrameError::Decode(_)), "{e:?}"),
        }
    }

    #[test]
    fn a_length_outside_the_cap_fails_before_any_body_is_read(len in prop_oneof![Just(0_u32), (u32::try_from(MAX_FRAME).unwrap() + 1)..=u32::MAX]) {
        // Only the prefix is present: reading the body would report a closed stream instead.
        let result = decode(&len.to_be_bytes());
        prop_assert!(matches!(result, Err(FrameError::BadSize(n)) if n == usize::try_from(len).unwrap()), "{result:?}");
    }

    #[test]
    fn hex_text_round_trips_and_garbage_is_refused(text in "\\PC{0,300}", bytes in proptest::collection::vec(any::<u8>(), 0..=128)) {
        if let Ok(parsed) = Hex::try_from(text.clone()) {
            prop_assert_eq!(parsed.to_hex(), text);
        }
        let hex = Hex::new(bytes);
        prop_assert_eq!(Hex::try_from(hex.to_hex()).unwrap(), hex);
    }

    #[test]
    fn proofs_bind_role_server_nonces_and_secret(
        secret in proptest::collection::vec(any::<u8>(), 32..64),
        server in any::<u128>(),
        shim_nonce in proptest::collection::vec(any::<u8>(), NONCE_LEN),
        woven_nonce in proptest::collection::vec(any::<u8>(), NONCE_LEN),
        flip in any::<prop::sample::Index>(),
    ) {
        let server = Uuid::from_u128(server);
        let (shim_nonce, woven_nonce) = (Hex::new(shim_nonce), Hex::new(woven_nonce));
        let good = proof(&secret, ProofRole::Shim, server, &shim_nonce, &woven_nonce);
        prop_assert!(verify_proof(&secret, ProofRole::Shim, server, &shim_nonce, &woven_nonce, &good));
        // Neither the other role's check, another server, swapped nonces nor another secret accept it.
        prop_assert!(!verify_proof(&secret, ProofRole::Woven, server, &shim_nonce, &woven_nonce, &good));
        prop_assert!(!verify_proof(&secret, ProofRole::Shim, Uuid::from_u128(server.as_u128() ^ 1), &shim_nonce, &woven_nonce, &good));
        if shim_nonce != woven_nonce {
            prop_assert!(!verify_proof(&secret, ProofRole::Shim, server, &woven_nonce, &shim_nonce, &good));
        }
        let mut other = secret.clone();
        let at = flip.index(other.len());
        other[at] ^= 1;
        prop_assert!(!verify_proof(&other, ProofRole::Shim, server, &shim_nonce, &woven_nonce, &good));
        let mut forged = good.as_bytes().to_vec();
        let at = flip.index(forged.len());
        forged[at] ^= 1;
        prop_assert!(!verify_proof(&secret, ProofRole::Shim, server, &shim_nonce, &woven_nonce, &Hex::new(forged)));
        prop_assert!(!verify_proof(&secret, ProofRole::Shim, server, &Hex::new(vec![0; NONCE_LEN - 1]), &woven_nonce, &good));
    }

    #[test]
    fn stdin_lines_never_carry_a_line_break_or_nul(text in "\\PC{0,64}", at in any::<prop::sample::Index>(), bad in proptest::sample::select(&['\n', '\r', '\0'][..])) {
        let mut hostile = text.clone();
        hostile.insert(hostile.floor_char_boundary(at.index(text.len() + 1)), bad);
        prop_assert!(!valid_stdin_line(&hostile));
    }
}
