//! Launch values and port status on the wire.

use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_protocol::launch::{LAUNCH_VALUE_NAMES, LaunchValue, PortState, PortTransport};
use gw_protocol::limits::Validate;
use uuid::Uuid;

fn set(values: Vec<LaunchValue>) -> CommandKind {
    CommandKind::LaunchValuesSet {
        server_id: Uuid::from_u128(1),
        values,
    }
}

#[test]
fn launch_values_round_trip_and_are_sensitive_fields() {
    let mut kind = set(vec![
        LaunchValue::new("server_name", "Home"),
        LaunchValue::new("game_port", "27015"),
        LaunchValue::new("rcon_password", "hunter"),
    ]);
    assert!(kind.validate().is_ok());
    let json = serde_json::to_string(&kind).expect("encode");
    assert_eq!(
        serde_json::from_str::<CommandKind>(&json).expect("decode"),
        kind
    );
    assert_eq!(kind.name(), "launch_values_set");
    assert_eq!(kind.server_id(), Some(Uuid::from_u128(1)));
    assert_eq!(kind.sensitive_fields_mut().len(), 3);
    assert!(!format!("{kind:?}").contains("hunter"));
}

#[test]
fn bad_launch_values_are_refused() {
    let bad = [
        vec![LaunchValue::new("install_dir", "/srv")],
        vec![LaunchValue::new("game_port", "0")],
        vec![LaunchValue::new("game_port", "65536")],
        vec![LaunchValue::new("game_port", "+1")],
        vec![LaunchValue::new("max_players", "many")],
        vec![LaunchValue::new("eula_accepted", "yes")],
        vec![LaunchValue::new("server_name", "a\nb")],
        vec![LaunchValue::new("password", "x".repeat(2000))],
        vec![
            LaunchValue::new("server_name", "a"),
            LaunchValue::new("server_name", "b"),
        ],
    ];
    for values in bad {
        assert!(set(values.clone()).validate().is_err(), "{values:?}");
    }
    for name in LAUNCH_VALUE_NAMES {
        let value = match name {
            n if n.ends_with("_port") || n == "max_players" => "7",
            "eula_accepted" => "true",
            _ => "text",
        };
        assert!(set(vec![LaunchValue::new(name, value)]).validate().is_ok());
    }
}

#[test]
fn port_status_round_trips() {
    let kind = CommandKind::PortStatus {
        server_id: Uuid::from_u128(2),
    };
    let json = serde_json::to_string(&kind).expect("encode");
    assert!(json.contains("\"port_status\""));
    assert_eq!(
        serde_json::from_str::<CommandKind>(&json).expect("decode"),
        kind
    );
    let data = ResultData::PortStatus {
        ports: vec![PortState {
            role: "game".into(),
            port: 27015,
            transport: PortTransport::Udp,
            listening: true,
        }],
    };
    assert!(data.validate().is_ok());
    let json = serde_json::to_string(&data).expect("encode");
    assert_eq!(
        serde_json::from_str::<ResultData>(&json).expect("decode"),
        data
    );
}
