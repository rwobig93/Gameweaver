//! Console wire types: marks, RCON replies, browser console payloads and the text cleaner.
#![allow(clippy::unwrap_used)]

use gw_protocol::browser::EventPayload;
use gw_protocol::console::{clean_line, clean_text};
use gw_protocol::event::{ConsoleLine, ConsoleStream, Event, ResultData, SeqRange};
use gw_protocol::limits::{MAX_RCON_REPLY_BYTES, Validate};
use serde_json::json;
use uuid::Uuid;

#[test]
fn console_marks_round_trip_and_check_their_range() {
    let server_id = Uuid::from_u128(1);
    let launch_id = Uuid::from_u128(2);
    let mark = Event::ConsoleMark {
        server_id,
        launch_id,
        lost: Some(SeqRange {
            from_seq: 3,
            to_seq: 9,
        }),
        step: None,
    };
    let text = serde_json::to_value(&mark).unwrap();
    assert_eq!(text["kind"], "console_mark");
    assert_eq!(text["lost"], json!({"from_seq": 3, "to_seq": 9}));
    assert_eq!(serde_json::from_value::<Event>(text).unwrap(), mark);
    assert!(mark.validate().is_ok());

    let plain = Event::ConsoleMark {
        server_id,
        launch_id,
        lost: None,
        step: None,
    };
    let text = serde_json::to_value(&plain).unwrap();
    assert!(text.get("lost").is_none());
    assert!(plain.validate().is_ok());

    for (from_seq, to_seq) in [(0, 4), (5, 4)] {
        let bad = Event::ConsoleMark {
            server_id,
            launch_id,
            lost: Some(SeqRange { from_seq, to_seq }),
            step: None,
        };
        assert!(bad.validate().is_err(), "{from_seq}..{to_seq}");
    }

    let step = Event::ConsoleMark {
        server_id,
        launch_id,
        lost: None,
        step: Some("db-proxy.1".to_owned()),
    };
    let text = serde_json::to_value(&step).unwrap();
    assert_eq!(text["step"], "db-proxy.1");
    assert!(step.validate().is_ok());
    for bad in ["", "a b", "a:b", "../x"] {
        let bad = Event::ConsoleMark {
            server_id,
            launch_id,
            lost: None,
            step: Some(bad.to_owned()),
        };
        assert!(bad.validate().is_err());
    }
}

#[test]
fn rcon_replies_round_trip_within_the_cap() {
    let reply = ResultData::RconReply {
        text: "There are 0 players online".into(),
        truncated: false,
    };
    let text = serde_json::to_value(&reply).unwrap();
    assert_eq!(text["kind"], "rcon_reply");
    assert_eq!(serde_json::from_value::<ResultData>(text).unwrap(), reply);
    assert!(reply.validate().is_ok());
    let old: ResultData =
        serde_json::from_value(json!({"kind": "rcon_reply", "text": "ok"})).unwrap();
    assert_eq!(
        old,
        ResultData::RconReply {
            text: "ok".into(),
            truncated: false
        }
    );
    let long = ResultData::RconReply {
        text: "x".repeat(MAX_RCON_REPLY_BYTES + 1),
        truncated: true,
    };
    assert!(long.validate().is_err());
}

#[test]
fn browser_console_payloads_are_tagged() {
    let lines = EventPayload::ConsoleLines {
        first_seq: 7,
        lines: vec![ConsoleLine {
            at: 1,
            stream: ConsoleStream::Stderr,
            text: "<b>not html</b>".into(),
        }],
    };
    assert_eq!(
        serde_json::to_value(&lines).unwrap(),
        json!({"type": "console_lines", "first_seq": 7,
               "lines": [{"at": 1, "stream": "stderr", "text": "<b>not html</b>"}]})
    );
    let gap = EventPayload::ConsoleGap {
        after_seq: 6,
        lost: None,
    };
    assert_eq!(
        serde_json::to_value(&gap).unwrap(),
        json!({"type": "console_gap", "after_seq": 6})
    );
}

#[test]
fn the_cleaner_strips_controls_and_bidi_and_keeps_colours() {
    assert_eq!(
        clean_line("\u{1B}[32mok\u{1B}[0m\u{0}\u{202E}\u{2067}!", 4096),
        "\u{1B}[32mok\u{1B}[0m!"
    );
    assert_eq!(clean_text("a\r\nb\u{7}", 100, true), "a\nb");
}
