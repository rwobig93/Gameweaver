//! The Minecraft Java reference definition validates, builds its launch line and renders its
//! config files.

#![allow(clippy::expect_used)]

use gw_gamedef::{
    Definition, Interpreter, Os, PlaceholderValues, PortRole, Program, QueryProtocol,
    ReadinessCheck, RenderError, StopMethod, build_launch, render_resource, validate_definition,
};

const FIXTURE: &str = include_str!("../fixtures/minecraft-java.json");

fn definition() -> Definition {
    Definition::from_json(FIXTURE).expect("fixture parses")
}

fn values(accepted: bool) -> PlaceholderValues {
    PlaceholderValues::new()
        .with_server_name("My Server")
        .with_port(PortRole::Game, 25565)
        .with_port(PortRole::Rcon, 25575)
        .with_rcon_password("rcon-secret")
        .with_max_players(20)
        .with_memory_min("1024M")
        .with_memory_max("2048M")
        .with_eula_accepted(accepted)
}

#[test]
fn fixture_validates() {
    let validated = validate_definition(&definition()).expect("fixture validates");
    assert!(
        !validated.requires_admin(),
        "a built-in definition needs no admin"
    );
}

#[test]
fn launch_runs_the_jar_with_the_memory_options() {
    for os in [Os::Linux, Os::Windows] {
        let commands = build_launch(&definition(), os, &values(true)).expect("launch builds");
        assert_eq!(commands.len(), 1);
        let command = &commands[0];
        assert_eq!(command.program, Program::Interpreter(Interpreter::Java));
        assert_eq!(
            command.args,
            ["-Xms1024M", "-Xmx2048M", "-jar", "./server.jar", "--nogui"]
        );
    }
}

#[test]
fn launch_rejects_an_option_injected_through_the_memory_value() {
    let hostile = values(true).with_memory_max("2G\n-XX:OnError=x");
    assert!(build_launch(&definition(), Os::Linux, &hostile).is_err());
}

#[test]
fn stop_readiness_and_query_match_the_game() {
    let def = definition();
    assert_eq!(def.stop.method, StopMethod::Stdin);
    assert_eq!(def.stop.command.as_deref(), Some("stop"));
    assert_eq!(def.stop.graceful_timeout_secs, 60);
    let query = def.query.expect("query spec");
    assert_eq!(query.protocol, QueryProtocol::Minecraft);
    assert_eq!(query.port_role, PortRole::Game);
    assert!(matches!(
        &def.readiness.checks[0],
        ReadinessCheck::LogRegex { pattern } if pattern == "Done \\("
    ));
    assert!(def.readiness.checks.contains(&ReadinessCheck::Query));
}

#[test]
fn eula_file_follows_the_accepted_flag() {
    let def = definition();
    let eula = def.resource("eula").expect("eula resource");
    for (accepted, expected) in [(false, "eula=false"), (true, "eula=true")] {
        let items = render_resource(eula, &values(accepted)).expect("renders");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].value, expected);
    }
}

#[test]
fn server_properties_render_ports_and_the_rcon_password() {
    let def = definition();
    let props = def.resource("server-properties").expect("properties");
    let items = render_resource(props, &values(true)).expect("renders");
    let get = |key: &str| {
        items
            .iter()
            .find(|i| i.id.key == key)
            .map(|i| i.value.clone())
            .expect("item present")
    };
    assert_eq!(get("server-port"), "25565");
    assert_eq!(get("rcon.port"), "25575");
    assert_eq!(get("rcon.password"), "rcon-secret");
    assert_eq!(get("motd"), "My Server");
}

#[test]
fn a_multi_line_motd_is_refused() {
    let def = definition();
    let props = def.resource("server-properties").expect("properties");
    let hostile = values(true).with_server_name("a\nenable-rcon=false");
    let err = render_resource(props, &hostile).unwrap_err();
    let RenderError::Item { source, .. } = err else {
        panic!("expected an item error");
    };
    assert!(matches!(*source, RenderError::ForbiddenValueChar { .. }));
}
