//! Round-trip, limit and unknown-message tests for the Woven protocol.

use gw_protocol::backup::BackupUnsent;
use gw_protocol::command::{
    Command, CommandKind, ConfigFile, ConfigScope, DesiredServer, LogSource, Sensitive,
    StartProfile,
};
use gw_protocol::discovery::{DiscoveredFile, DiscoveredFormat};
use gw_protocol::envelope::{
    Body, Envelope, Hello, ProtocolError, Reject, RejectReason, UpdateOutcome, UpdatePhase, Welcome,
};
use gw_protocol::event::{
    Ack, Busy, BusyReason, CommandResult, ConsoleLine, ConsoleStream, Event, FileEntry, Heartbeat,
    LogLevel, Outcome, Progress, Receipt, ResultData, SeqRange, ServerRunState,
};
use gw_protocol::install::{
    Acceptance, Artifact, ArtifactSource, DiscoverySpec, HashKind, Layout, MAX_ARTIFACT_BYTES,
    ManualInstallPlan,
};
use gw_protocol::inventory::{InstalledServer, Inventory};
use gw_protocol::launch::{LaunchValue, PortState, PortTransport};
use gw_protocol::limits::{
    MAX_CONSOLE_BATCH, MAX_CONSOLE_LINE_BYTES, MAX_FRAME_BYTES, MAX_LOG_CHUNK_BYTES,
    MAX_RECEIPT_IDS, Validate,
};
use gw_protocol::metrics::{DiskUsage, HostMetrics, ServerMetrics};
use gw_protocol::mods::{ModArchive, ModInstallPlan, ModSource};
use proptest::prelude::*;
use uuid::Uuid;

fn uuid() -> BoxedStrategy<Uuid> {
    any::<u128>().prop_map(Uuid::from_u128).boxed()
}

fn word() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{0,23}"
}

fn text() -> impl Strategy<Value = String> {
    "[ -~]{0,64}"
}

/// A confined relative path: components start with a letter that is not a device-name prefix
/// and never end in a dot, so `.`, `..`, `con`, `com1` and `x.` cannot be generated.
fn path() -> impl Strategy<Value = String> {
    "f[a-z0-9_]{0,11}(/f[a-z0-9_.]{0,10}[a-z0-9_]){0,3}"
}

fn semver() -> impl Strategy<Value = String> {
    (0u16..100, 0u16..100, 0u16..100).prop_map(|(a, b, c)| format!("{a}.{b}.{c}"))
}

fn percent() -> impl Strategy<Value = f32> {
    0.0f32..400.0
}

fn opt<S: Strategy>(s: S) -> impl Strategy<Value = Option<S::Value>> {
    proptest::option::of(s)
}

fn sensitive() -> impl Strategy<Value = Sensitive<String>> {
    "[a-z0-9]{1,16}".prop_map(Sensitive::new)
}

fn console_line() -> impl Strategy<Value = ConsoleLine> {
    (
        any::<i64>(),
        prop_oneof![
            Just(ConsoleStream::Stdout),
            Just(ConsoleStream::Stderr),
            Just(ConsoleStream::Input)
        ],
        text(),
    )
        .prop_map(|(at, stream, text)| ConsoleLine { at, stream, text })
}

fn disk() -> impl Strategy<Value = DiskUsage> {
    (path(), any::<u64>(), any::<u64>()).prop_map(|(mount, total_bytes, free_bytes)| DiskUsage {
        mount,
        fs: None,
        total_bytes,
        free_bytes,
    })
}

fn hello() -> impl Strategy<Value = Hello> {
    let outcome = (
        semver(),
        semver(),
        prop_oneof![
            Just(UpdatePhase::Confirmed),
            Just(UpdatePhase::RolledBack),
            Just(UpdatePhase::Failed),
            Just(UpdatePhase::Interrupted)
        ],
        opt(text()),
    )
        .prop_map(|(from_version, to_version, phase, reason)| UpdateOutcome {
            from_version,
            to_version,
            phase,
            reason,
        });
    (
        semver(),
        1u16..4,
        0u16..4,
        (word(), word(), word()),
        proptest::collection::vec(word(), 0..4),
        opt(outcome),
        proptest::collection::vec(semver(), 0..4),
    )
        .prop_map(
            |(
                woven_version,
                protocol_min,
                span,
                (os, arch, hostname),
                capabilities,
                update_outcome,
                failed_versions,
            )| {
                Hello {
                    woven_version,
                    protocol_min,
                    protocol_max: protocol_min + span,
                    os,
                    arch,
                    hostname,
                    capabilities,
                    update_outcome,
                    failed_versions,
                }
            },
        )
}

fn welcome() -> impl Strategy<Value = Welcome> {
    (1u16..4, semver(), 1u32..3600, uuid(), any::<bool>()).prop_map(
        |(protocol, server_version, heartbeat_secs, host_id, restored)| Welcome {
            protocol,
            server_version,
            heartbeat_secs,
            host_id,
            db_restored_since_last_session: restored,
        },
    )
}

fn reject() -> impl Strategy<Value = Reject> {
    prop_oneof![
        semver().prop_map(|min_version| RejectReason::UpdateRequired { min_version }),
        Just(RejectReason::Revoked),
        Just(RejectReason::Unsupported),
    ]
    .prop_map(|reason| Reject { reason })
}

fn manual_plan() -> impl Strategy<Value = ManualInstallPlan> {
    (
        word(),
        uuid(),
        "[0-9a-f]{64}",
        1u64..=MAX_ARTIFACT_BYTES,
        prop_oneof![
            "g[a-z0-9_]{0,8}(/g[a-z0-9_]{0,8}){0,2}(\\.jar)?"
                .prop_map(|path| Layout::Binary { path }),
            (0u32..4, opt(1u64..1 << 40)).prop_map(|(strip_components, max_extracted_bytes)| {
                Layout::Archive {
                    strip_components,
                    max_extracted_bytes,
                }
            }),
        ],
        any::<bool>(),
        opt((word(), word()).prop_map(|(by, at)| Acceptance { by, at })),
        opt((any::<bool>(), 1u32..=600, any::<bool>()).prop_map(
            |(enabled, delay_secs, stop_after)| DiscoverySpec {
                enabled,
                delay_secs,
                stop_after,
            },
        )),
    )
        .prop_map(
            |(version, file_id, hash, max_bytes, layout, stop_first, acceptance, discovery)| {
                ManualInstallPlan {
                    version,
                    artifact: Artifact {
                        source: ArtifactSource::ServerFile { file_id },
                        hash_kind: HashKind::Sha256,
                        hash,
                        max_bytes,
                    },
                    layout,
                    requires_acceptance: acceptance.is_some(),
                    acceptance,
                    discovery,
                    stop_first,
                    definition: serde_json::json!({ "schema_version": 1 }),
                }
            },
        )
}

fn step_key() -> impl Strategy<Value = String> {
    "[a-z0-9][a-z0-9_.-]{0,15}"
}

fn mod_plan() -> impl Strategy<Value = ModInstallPlan> {
    let workshop =
        (1u32.., 1u64..).prop_map(|(app_id, item_id)| ModSource::Workshop { app_id, item_id });
    let file =
        (
            word(),
            uuid(),
            "[0-9a-f]{64}",
            1u64..=MAX_ARTIFACT_BYTES,
            "[a-z0-9_]{1,12}\\.jar",
            opt((0u32..4, opt(1u64..1 << 40)).prop_map(
                |(strip_components, max_extracted_bytes)| ModArchive {
                    strip_components,
                    max_extracted_bytes,
                },
            )),
        )
            .prop_map(|(version, file_id, hash, max_bytes, file_name, archive)| {
                ModSource::File {
                    version,
                    artifact: Artifact {
                        source: ArtifactSource::ServerFile { file_id },
                        hash_kind: HashKind::Sha256,
                        hash,
                        max_bytes,
                    },
                    file_name,
                    archive,
                }
            });
    (uuid(), prop_oneof![workshop, file], path(), any::<bool>()).prop_map(
        |(mod_id, source, target_dir, stop_first)| ModInstallPlan {
            mod_id,
            source,
            target_dir,
            stop_first,
        },
    )
}

fn launch_values() -> impl Strategy<Value = Vec<LaunchValue>> {
    const NAMES: [&str; 4] = ["server_name", "password", "admin_password", "rcon_password"];
    (
        proptest::sample::subsequence(NAMES.to_vec(), 0..=NAMES.len()),
        proptest::collection::vec("[a-zA-Z0-9]{1,16}", NAMES.len()),
    )
        .prop_map(|(names, values)| {
            names
                .into_iter()
                .zip(values)
                .map(|(name, value)| LaunchValue::new(name, value))
                .collect()
        })
}

fn log_source() -> impl Strategy<Value = LogSource> {
    prop_oneof![
        Just(LogSource::Console),
        Just(LogSource::Woven),
        path().prop_map(|path| LogSource::File { path }),
        path().prop_map(|path| LogSource::Directory { path }),
        (path(), any::<u64>(), 1..=MAX_LOG_CHUNK_BYTES).prop_map(|(path, offset, max_bytes)| {
            LogSource::Chunk {
                path,
                offset,
                max_bytes,
            }
        }),
    ]
}

fn config_files() -> impl Strategy<Value = Vec<ConfigFile>> {
    proptest::collection::vec(
        (path(), sensitive()).prop_map(|(path, content)| ConfigFile {
            path,
            content,
            edit: None,
        }),
        0..3,
    )
}

fn start_profile() -> impl Strategy<Value = Option<Box<StartProfile>>> {
    opt(
        (config_files(), launch_values()).prop_map(|(files, values)| {
            Box::new(StartProfile {
                definition: serde_json::json!({ "schema_version": 1 }),
                files,
                values,
            })
        }),
    )
}

fn command_kind() -> BoxedStrategy<CommandKind> {
    let id = uuid();
    let simple = prop_oneof![
        (id.clone(), word(), opt(word()), opt(manual_plan())).prop_map(
            |(server_id, game_id, branch, manual)| CommandKind::ServerInstall {
                server_id,
                game_id,
                branch,
                manual: manual.map(Box::new),
            }
        ),
        (id.clone(), opt(word()), any::<bool>(), opt(manual_plan())).prop_map(
            |(server_id, branch, validate, manual)| CommandKind::ServerUpdate {
                server_id,
                branch,
                validate,
                manual: manual.map(Box::new),
            }
        ),
        id.clone()
            .prop_map(|server_id| CommandKind::ServerRollback { server_id }),
        (id.clone(), any::<bool>()).prop_map(|(server_id, delete_data)| {
            CommandKind::ServerUninstall {
                server_id,
                delete_data,
            }
        }),
        (id.clone(), start_profile(), any::<bool>()).prop_map(
            |(server_id, profile, first_start)| CommandKind::ServerStart {
                server_id,
                profile,
                first_start,
            }
        ),
        (id.clone(), 0u32..3600).prop_map(|(server_id, graceful_timeout_secs)| {
            CommandKind::ServerStop {
                server_id,
                graceful_timeout_secs,
            }
        }),
        (id.clone(), 0u32..3600, start_profile(), any::<bool>()).prop_map(
            |(server_id, graceful_timeout_secs, profile, first_start)| CommandKind::ServerRestart {
                server_id,
                graceful_timeout_secs,
                profile,
                first_start,
            }
        ),
        id.clone()
            .prop_map(|server_id| CommandKind::ServerKill { server_id }),
        (id.clone(), text(), opt(step_key())).prop_map(|(server_id, line, step)| {
            CommandKind::ConsoleInput {
                server_id,
                line: Sensitive::new(line),
                step,
            }
        }),
        (id.clone(), "[a-z]{1,20}".prop_map(Sensitive::new))
            .prop_map(|(server_id, command)| CommandKind::RconCommand { server_id, command }),
        (id.clone(), id.clone()).prop_map(|(server_id, backup_id)| CommandKind::BackupCreate {
            server_id,
            backup_id,
            plan: Box::new(gw_protocol::backup::BackupPlan {
                include: vec!["world".to_owned()],
                ..Default::default()
            }),
        }),
        (id.clone(), id.clone()).prop_map(|(server_id, backup_id)| CommandKind::BackupRestore {
            server_id,
            backup_id,
            source_server_id: None,
            sha256: "0".repeat(64),
            include: vec!["world".to_owned()],
        }),
        (id.clone(), id.clone()).prop_map(|(server_id, backup_id)| CommandKind::BackupDelete {
            server_id,
            backup_id
        }),
        (
            id.clone(),
            id.clone(),
            any::<u64>(),
            1..=gw_protocol::backup::MAX_BACKUP_CHUNK_BYTES
        )
            .prop_map(|(server_id, backup_id, offset, max_bytes)| {
                CommandKind::BackupRead {
                    server_id,
                    backup_id,
                    offset,
                    max_bytes,
                }
            }),
    ];
    let files = prop_oneof![
        (id.clone(), path())
            .prop_map(|(server_id, path)| CommandKind::FileList { server_id, path }),
        (
            id.clone(),
            path(),
            id.clone(),
            0u64..=gw_protocol::files::MAX_TRANSFER_BYTES
        )
            .prop_map(
                |(server_id, path, transfer_id, max_bytes)| CommandKind::FileRead {
                    server_id,
                    path,
                    transfer_id,
                    max_bytes
                }
            ),
        (
            id.clone(),
            path(),
            id.clone(),
            (
                0u64..=gw_protocol::files::MAX_TRANSFER_BYTES,
                "[0-9a-f]{64}"
            ),
            proptest::option::of(any::<i64>()),
            any::<bool>()
        )
            .prop_map(
                |(server_id, path, transfer_id, (size_bytes, sha256), expected, overwrite)| {
                    CommandKind::FileWrite {
                        server_id,
                        path,
                        transfer_id,
                        size_bytes,
                        sha256,
                        expected_modified_at: expected,
                        overwrite,
                    }
                }
            ),
        (id.clone(), path(), path()).prop_map(|(server_id, from, to)| {
            CommandKind::FileRename {
                server_id,
                from,
                to,
            }
        }),
        (id.clone(), path())
            .prop_map(|(server_id, path)| CommandKind::FileMkdir { server_id, path }),
        id.clone()
            .prop_map(|server_id| CommandKind::RepairPermissions { server_id }),
        id.clone()
            .prop_map(|server_id| CommandKind::DiscoveryScan { server_id }),
        (id.clone(), path(), any::<bool>()).prop_map(|(server_id, path, recursive)| {
            CommandKind::FileDelete {
                server_id,
                path,
                recursive,
            }
        }),
        (id.clone(), log_source(), 0u32..=10_000).prop_map(|(server_id, source, tail_lines)| {
            CommandKind::LogFetch {
                server_id,
                source,
                tail_lines,
            }
        }),
        (
            id.clone(),
            prop_oneof![
                Just(ConfigScope::Full),
                word().prop_map(|resource| ConfigScope::Resource { resource })
            ],
            any::<u64>(),
            config_files()
        )
            .prop_map(
                |(server_id, scope, revision, files)| CommandKind::ConfigApply {
                    server_id,
                    scope,
                    revision,
                    files
                }
            ),
        (
            text().prop_filter("non-empty", |s| !s.is_empty()),
            "https://[a-z]{1,10}\\.example/[a-z]{1,10}"
        )
            .prop_map(|(manifest, artifact_url)| CommandKind::WovenUpdate {
                manifest,
                artifact_url,
                signature: "untrusted comment: signature\nAAAA\n".to_owned(),
                artifact_key: "woven-deb-x86_64-unknown-linux-musl".to_owned(),
            }),
        Just(CommandKind::InventoryRefresh),
        (id.clone(), sensitive())
            .prop_map(|(command_id, code)| CommandKind::SteamGuardCode { command_id, code }),
        (
            proptest::collection::vec(
                (
                    id.clone(),
                    any::<bool>(),
                    any::<u64>(),
                    any::<bool>(),
                    proptest::option::of(id.clone())
                )
                    .prop_map(
                        |(server_id, running, config_revision, start_pending, start_command)| {
                            DesiredServer {
                                server_id,
                                running,
                                config_revision,
                                start_pending,
                                start_command,
                            }
                        }
                    ),
                0..4
            ),
            any::<u64>()
        )
            .prop_map(|(servers, generation)| CommandKind::DesiredStateSync {
                servers,
                generation
            }),
        uuid().prop_map(|command_id| CommandKind::Cancel { command_id }),
        (id.clone(), launch_values())
            .prop_map(|(server_id, values)| CommandKind::LaunchValuesSet { server_id, values }),
        id.clone()
            .prop_map(|server_id| CommandKind::PortStatus { server_id }),
        (id.clone(), mod_plan()).prop_map(|(server_id, plan)| CommandKind::ModInstall {
            server_id,
            plan: Box::new(plan),
        }),
        (id.clone(), uuid(), any::<bool>()).prop_map(|(server_id, mod_id, stop_first)| {
            CommandKind::ModUninstall {
                server_id,
                mod_id,
                stop_first,
            }
        }),
    ];
    prop_oneof![simple, files].boxed()
}

fn command() -> impl Strategy<Value = Command> {
    (uuid(), 1u32..86_400, 1u32..10, command_kind()).prop_map(
        |(command_id, lease_secs, attempt, kind)| Command {
            command_id,
            lease_secs,
            attempt,
            kind,
        },
    )
}

fn result_data() -> impl Strategy<Value = ResultData> {
    prop_oneof![
        proptest::collection::vec(
            (word(), any::<bool>(), any::<u64>(), any::<i64>()).prop_map(
                |(name, is_dir, size_bytes, modified_at)| FileEntry {
                    name,
                    is_dir,
                    size_bytes,
                    modified_at
                }
            ),
            0..4
        )
        .prop_map(|entries| ResultData::FileList { entries }),
        ("[A-Za-z0-9+/]{0,64}", any::<bool>())
            .prop_map(|(data_base64, eof)| ResultData::FileContent { data_base64, eof }),
        proptest::collection::vec(console_line(), 0..4)
            .prop_map(|lines| ResultData::Logs { lines }),
        (
            proptest::collection::vec(
                (word(), 0u64..1 << 40, proptest::option::of(any::<i64>())).prop_map(
                    |(name, size_bytes, modified_at)| gw_protocol::files::DirEntry {
                        name,
                        kind: gw_protocol::files::FileKind::File,
                        size_bytes,
                        modified_at,
                    }
                ),
                0..4
            ),
            any::<bool>(),
            any::<u32>()
        )
            .prop_map(|(entries, truncated, skipped)| ResultData::DirListing {
                entries,
                truncated,
                skipped,
            }),
        (0u64..=gw_protocol::files::MAX_TRANSFER_BYTES, any::<i64>()).prop_map(
            |(size_bytes, modified_at)| {
                ResultData::FileWritten {
                    size_bytes,
                    modified_at,
                }
            }
        ),
        (uuid(), word(), any::<u32>()).prop_map(|(mod_id, version, files)| {
            ResultData::ModInstalled {
                mod_id,
                version,
                files,
            }
        }),
        (uuid(), any::<u32>(), any::<u32>()).prop_map(|(mod_id, removed, kept)| {
            ResultData::ModUninstalled {
                mod_id,
                removed,
                kept,
            }
        }),
        (0u64..=gw_protocol::files::MAX_TRANSFER_BYTES, any::<i64>()).prop_map(
            |(size_bytes, modified_at)| ResultData::FileSent {
                size_bytes,
                modified_at,
            }
        ),
        (any::<u32>(), any::<u32>())
            .prop_map(|(fixed, failed)| ResultData::PermissionsRepaired { fixed, failed }),
        (
            word(),
            "[0-9a-f]{64}",
            any::<bool>(),
            proptest::collection::vec(path(), 0..3)
        )
            .prop_map(
                |(build_version, artifact_sha256, previous_kept, discovered_files)| {
                    ResultData::ManualInstalled {
                        build_version,
                        artifact_sha256,
                        previous_kept,
                        discovered_files,
                    }
                }
            ),
        (word(), any::<u32>(), any::<u32>()).prop_map(|(build_version, app_id, removed_links)| {
            ResultData::SteamInstalled {
                build_version,
                app_id,
                removed_links,
            }
        }),
        (text(), any::<bool>())
            .prop_map(|(text, truncated)| ResultData::RconReply { text, truncated }),
        proptest::collection::vec(
            (
                word(),
                any::<u16>(),
                prop_oneof![Just(PortTransport::Tcp), Just(PortTransport::Udp)],
                any::<bool>()
            )
                .prop_map(|(role, port, transport, listening)| PortState {
                    role,
                    port,
                    transport,
                    listening
                }),
            0..4
        )
        .prop_map(|ports| ResultData::PortStatus { ports }),
        proptest::collection::vec(
            (
                path(),
                any::<u64>(),
                prop_oneof![
                    Just(DiscoveredFormat::Ini),
                    Just(DiscoveredFormat::Json),
                    Just(DiscoveredFormat::Binary)
                ],
                any::<bool>()
            )
                .prop_map(|(path, size_bytes, format, executable)| DiscoveredFile {
                    path,
                    size_bytes,
                    format,
                    executable
                }),
            0..4
        )
        .prop_map(|files| ResultData::DiscoveryScan {
            files,
            truncated: false,
            skipped: 0
        }),
        (uuid(), any::<u64>(), "[0-9a-f]{64}").prop_map(|(backup_id, size_bytes, sha256)| {
            ResultData::Backup {
                backup_id,
                size_bytes,
                sha256,
                files: 0,
                skipped: Vec::new(),
                skipped_total: 0,
                unsent: vec![BackupUnsent {
                    step: String::new(),
                    command: "save-all".to_owned(),
                    reason: "rcon_failed".to_owned(),
                }],
            }
        }),
    ]
}

fn command_result() -> impl Strategy<Value = CommandResult> {
    (
        uuid(),
        prop_oneof![
            Just(Outcome::Succeeded),
            Just(Outcome::Canceled),
            (word(), text()).prop_map(|(code, message)| Outcome::Failed { code, message }),
        ],
        opt(result_data()),
    )
        .prop_map(|(command_id, outcome, data)| CommandResult {
            command_id,
            outcome,
            data,
        })
}

fn event() -> impl Strategy<Value = Event> {
    let state = prop_oneof![
        Just(ServerRunState::NotInstalled),
        Just(ServerRunState::Installing),
        Just(ServerRunState::Stopped),
        Just(ServerRunState::Starting),
        Just(ServerRunState::Running),
        Just(ServerRunState::Stopping),
        Just(ServerRunState::Updating),
        Just(ServerRunState::Crashed),
        Just(ServerRunState::Failed),
    ];
    let level = prop_oneof![
        Just(LogLevel::Debug),
        Just(LogLevel::Info),
        Just(LogLevel::Warn),
        Just(LogLevel::Error)
    ];
    prop_oneof![
        (
            uuid(),
            state,
            opt(text()),
            opt(any::<i32>()),
            opt("[0-9a-f]{64}"),
            proptest::collection::vec(console_line(), 0..4),
            proptest::collection::vec(step_key(), 0..4)
        )
            .prop_map(
                |(
                    server_id,
                    state,
                    detail,
                    exit_code,
                    config_hash,
                    console_tail,
                    degraded_steps,
                )| {
                    Event::ServerState {
                        server_id,
                        state,
                        detail,
                        exit_code,
                        config_hash,
                        console_tail,
                        degraded_steps,
                    }
                }
            ),
        (
            uuid(),
            any::<u64>(),
            proptest::collection::vec(console_line(), 0..6)
        )
            .prop_map(|(server_id, from_seq, lines)| Event::ConsoleLines {
                server_id,
                from_seq,
                lines,
                step: None,
            }),
        (
            uuid(),
            any::<u64>(),
            proptest::collection::vec(console_line(), 0..3),
            step_key()
        )
            .prop_map(|(server_id, from_seq, lines, step)| Event::ConsoleLines {
                server_id,
                from_seq,
                lines,
                step: Some(step),
            }),
        (
            uuid(),
            uuid(),
            opt(
                (1u64..1 << 40, 0u64..1 << 20).prop_map(|(from_seq, span)| SeqRange {
                    from_seq,
                    to_seq: from_seq + span,
                })
            ),
            opt(step_key())
        )
            .prop_map(|(server_id, launch_id, lost, step)| Event::ConsoleMark {
                server_id,
                launch_id,
                lost,
                step,
            }),
        (
            percent(),
            any::<u64>(),
            any::<u64>(),
            proptest::collection::vec(disk(), 0..3),
            any::<u64>(),
            any::<u64>(),
            any::<u64>()
        )
            .prop_map(
                |(
                    cpu_percent,
                    memory_used_bytes,
                    memory_total_bytes,
                    disks,
                    net_rx_bytes_per_sec,
                    net_tx_bytes_per_sec,
                    uptime_secs,
                )| {
                    Event::HostMetrics(HostMetrics {
                        cpu_percent,
                        memory_used_bytes,
                        memory_total_bytes,
                        disks,
                        net_rx_bytes_per_sec,
                        net_tx_bytes_per_sec,
                        uptime_secs,
                        load_average: None,
                    })
                }
            ),
        (
            uuid(),
            percent(),
            any::<u64>(),
            any::<u64>(),
            opt(any::<u32>()),
            opt(any::<u32>())
        )
            .prop_map(
                |(server_id, cpu_percent, memory_bytes, uptime_secs, players, max_players)| {
                    Event::ServerMetrics(ServerMetrics {
                        server_id,
                        cpu_percent,
                        memory_bytes,
                        uptime_secs,
                        players,
                        max_players,
                        net_rx_bytes_per_sec: None,
                        net_tx_bytes_per_sec: None,
                    })
                }
            ),
        (
            any::<u32>(),
            text(),
            any::<u64>(),
            proptest::collection::vec(disk(), 0..3),
            proptest::collection::vec(
                (uuid(), word(), opt(word()), any::<u64>()).prop_map(
                    |(server_id, game_id, version, size_bytes)| {
                        InstalledServer {
                            server_id,
                            game_id,
                            version,
                            size_bytes,
                            launch_values_hash: None,
                        }
                    }
                ),
                0..3
            )
        )
            .prop_map(
                |(cpu_cores, cpu_model, memory_total_bytes, disks, servers)| {
                    Event::Inventory(Inventory {
                        cpu_cores,
                        cpu_model,
                        memory_total_bytes,
                        disks,
                        servers,
                        ..Inventory::default()
                    })
                }
            ),
        (level, text(), opt(uuid())).prop_map(|(level, message, server_id)| Event::Log {
            level,
            message,
            server_id
        }),
    ]
}

fn body() -> impl Strategy<Value = Body> {
    prop_oneof![
        hello().prop_map(Body::Hello),
        welcome().prop_map(Body::Welcome),
        reject().prop_map(Body::Reject),
        command().prop_map(Body::Command),
        uuid().prop_map(|command_id| Body::Ack(Ack { command_id })),
        (uuid(), word(), opt(0u8..=100), text()).prop_map(
            |(command_id, phase, percent, message)| {
                Body::Progress(Progress {
                    command_id,
                    phase,
                    percent,
                    message,
                })
            }
        ),
        command_result().prop_map(Body::Result),
        event().prop_map(Body::Event),
        (
            prop_oneof![Just(BusyReason::Maintenance), Just(BusyReason::DbRestored)],
            any::<u32>()
        )
            .prop_map(|(reason, retry_after_secs)| Body::Busy(Busy {
                reason,
                retry_after_secs
            })),
        proptest::collection::vec(uuid(), 0..5)
            .prop_map(|running| Body::Heartbeat(Heartbeat { running })),
        proptest::collection::vec(uuid(), 1..=MAX_RECEIPT_IDS)
            .prop_map(|ids| Body::Receipt(Receipt { ids })),
    ]
}

fn envelope() -> impl Strategy<Value = Envelope> {
    (
        1u16..4,
        uuid(),
        opt(uuid()),
        any::<u64>(),
        any::<i64>(),
        body(),
    )
        .prop_map(|(v, id, correlation_id, seq, sent_at, body)| Envelope {
            v,
            id,
            correlation_id,
            seq,
            sent_at,
            body,
        })
}

proptest! {
    #[test]
    fn every_body_round_trips(envelope in envelope()) {
        let text = envelope.encode().expect("generated messages are valid");
        prop_assert!(text.len() <= MAX_FRAME_BYTES);
        let decoded = Envelope::decode(&text).expect("encoded frames decode");
        prop_assert_eq!(decoded, envelope);
    }

    #[test]
    fn arbitrary_text_never_panics(text in "\\PC{0,200}") {
        let _ = Envelope::decode(&text);
    }

    #[test]
    fn kind_names_match_the_wire_tag(kind in command_kind()) {
        let value = serde_json::to_value(&kind).expect("kinds serialize");
        prop_assert_eq!(value["kind"].as_str(), Some(kind.name()));
    }

    #[test]
    fn sensitive_fields_can_be_swapped_and_restored(kind in command_kind()) {
        let mut stored = kind.clone();
        let originals: Vec<String> = stored
            .sensitive_fields_mut()
            .into_iter()
            .enumerate()
            .map(|(i, field)| {
                let original = field.expose().clone();
                *field = Sensitive::new(format!("ref-{i}"));
                original
            })
            .collect();
        let text = serde_json::to_string(&stored).expect("kinds serialize");
        for i in 0..originals.len() {
            let wanted = format!("\"ref-{i}\"");
            prop_assert!(text.contains(&wanted));
        }
        let mut restored: CommandKind = serde_json::from_str(&text).expect("kinds deserialize");
        for (field, original) in restored.sensitive_fields_mut().into_iter().zip(&originals) {
            *field = Sensitive::new(original.clone());
        }
        prop_assert_eq!(restored, kind);
    }
}

#[test]
fn cancel_names_its_target_and_no_server() {
    let target = Uuid::from_u128(7);
    let cancel = CommandKind::Cancel { command_id: target };
    assert_eq!(cancel.name(), "cancel");
    assert_eq!(cancel.target_command(), Some(target));
    assert_eq!(cancel.server_id(), None);
    let text = serde_json::to_string(&cancel).unwrap();
    assert_eq!(
        text,
        r#"{"kind":"cancel","command_id":"00000000-0000-0000-0000-000000000007"}"#
    );
    let start = CommandKind::ServerStart {
        server_id: target,
        profile: None,
        first_start: false,
    };
    assert_eq!(start.server_id(), Some(target));
    assert_eq!(start.target_command(), None);
}

#[test]
fn a_start_without_a_profile_reads_and_writes_as_before() {
    let id = "00000000-0000-0000-0000-000000000007";
    let start = CommandKind::ServerStart {
        server_id: Uuid::from_u128(7),
        profile: None,
        first_start: false,
    };
    let text = format!(r#"{{"kind":"server_start","server_id":"{id}"}}"#);
    assert_eq!(serde_json::to_string(&start).unwrap(), text);
    assert_eq!(serde_json::from_str::<CommandKind>(&text).unwrap(), start);
    let text = format!(r#"{{"server_id":"{id}","running":true,"config_revision":1}}"#);
    let desired: DesiredServer = serde_json::from_str(&text).unwrap();
    assert!(!desired.start_pending);
    assert_eq!(desired.start_command, None);
    assert_eq!(serde_json::to_string(&desired).unwrap(), text);
    let held = serde_json::to_string(&ResultData::ProfileHeld).unwrap();
    let back: ResultData = serde_json::from_str(&held).unwrap();
    assert_eq!(back, ResultData::ProfileHeld);
}

#[test]
fn a_profile_in_a_start_is_checked_and_its_secrets_are_sealed_fields() {
    let profile = |definition: serde_json::Value, path: &str| StartProfile {
        definition,
        files: vec![ConfigFile::whole(path, "zzqq3")],
        values: vec![LaunchValue::new("rcon_password", "zzqq4")],
    };
    let fine = serde_json::json!({ "schema_version": 1 });
    let start = |profile| CommandKind::ServerStart {
        server_id: Uuid::nil(),
        profile: Some(Box::new(profile)),
        first_start: false,
    };
    let mut kind = start(profile(fine.clone(), "a.cfg"));
    assert!(kind.validate().is_ok());
    let shown = format!("{kind:?}");
    assert!(!shown.contains("zzqq"), "{shown}");
    let fields: Vec<String> = kind
        .sensitive_fields_mut()
        .into_iter()
        .map(|f| f.expose().clone())
        .collect();
    assert_eq!(fields, ["zzqq3", "zzqq4"]);
    assert!(
        start(profile(serde_json::json!([]), "a.cfg"))
            .validate()
            .is_err()
    );
    let mut twice = profile(fine, "a.cfg");
    twice.values.push(LaunchValue::new("rcon_password", "x"));
    assert!(start(twice).validate().is_err());
}

fn frame(body: &str) -> String {
    format!(
        r#"{{"v":1,"id":"00000000-0000-0000-0000-000000000001","seq":1,"sent_at":0,"body":{body}}}"#
    )
}

#[test]
fn unknown_body_type_is_a_typed_error() {
    let text = frame(r#"{"type":"teleport","data":{}}"#);
    assert!(matches!(
        Envelope::decode(&text),
        Err(ProtocolError::Malformed(_))
    ));
}

#[test]
fn unknown_command_kind_is_a_typed_error() {
    let text = frame(
        r#"{"type":"command","data":{"command_id":"00000000-0000-0000-0000-000000000002","lease_secs":30,"attempt":1,"kind":{"kind":"run_shell","line":"x"}}}"#,
    );
    assert!(matches!(
        Envelope::decode(&text),
        Err(ProtocolError::Malformed(_))
    ));
}

#[test]
fn oversized_frame_is_rejected_before_parsing() {
    let text = "x".repeat(MAX_FRAME_BYTES + 1);
    assert!(matches!(
        Envelope::decode(&text),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
}

#[test]
fn oversized_console_batch_and_line_are_invalid() {
    let line = |text: String| ConsoleLine {
        at: 0,
        stream: ConsoleStream::Stdout,
        text,
    };
    let batch = Event::ConsoleLines {
        server_id: Uuid::nil(),
        from_seq: 0,
        lines: (0..=MAX_CONSOLE_BATCH)
            .map(|_| line(String::new()))
            .collect(),
        step: None,
    };
    assert!(batch.validate().is_err());
    let long = Event::ConsoleLines {
        server_id: Uuid::nil(),
        from_seq: 0,
        lines: vec![line("a".repeat(MAX_CONSOLE_LINE_BYTES + 1))],
        step: None,
    };
    assert!(long.validate().is_err());
}

#[test]
fn encode_refuses_an_oversized_frame() {
    let envelope = Envelope {
        v: 1,
        id: Uuid::nil(),
        correlation_id: None,
        seq: 1,
        sent_at: 0,
        body: Body::Command(Command {
            command_id: Uuid::nil(),
            lease_secs: 30,
            attempt: 1,
            kind: CommandKind::ConfigApply {
                server_id: Uuid::nil(),
                scope: gw_protocol::command::ConfigScope::Full,
                revision: 1,
                files: (0..10)
                    .map(|i| {
                        gw_protocol::command::ConfigFile::whole(
                            format!("f{i}.txt"),
                            "A".repeat(120 * 1024),
                        )
                    })
                    .collect(),
            },
        }),
    };
    assert!(envelope.encode().is_err());
}

#[test]
fn secrets_are_redacted_in_debug_output() {
    let command = CommandKind::SteamGuardCode {
        command_id: Uuid::nil(),
        code: Sensitive::new("zzqq1".to_owned()),
    };
    assert!(!format!("{command:?}").contains("zzqq1"));
}

#[test]
fn console_input_is_sensitive_and_keeps_its_wire_shape() {
    let mut kind = CommandKind::ConsoleInput {
        server_id: Uuid::nil(),
        line: "set password zzqq2".into(),
        step: None,
    };
    assert!(!format!("{kind:?}").contains("zzqq2"));
    let text = serde_json::to_string(&kind).unwrap();
    assert!(text.contains(r#""line":"set password zzqq2""#), "{text}");
    let back: CommandKind = serde_json::from_str(&text).unwrap();
    assert_eq!(back, kind);
    // The line is one of the fields the server seals at rest.
    let fields = kind.sensitive_fields_mut();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].expose(), "set password zzqq2");
    let broken = CommandKind::ConsoleInput {
        server_id: Uuid::nil(),
        line: "two\nlines".into(),
        step: None,
    };
    assert!(broken.validate().is_err());
}

#[test]
fn console_input_names_a_step_by_key_and_stays_compatible_without_one() {
    let primary = CommandKind::ConsoleInput {
        server_id: Uuid::nil(),
        line: "status".into(),
        step: None,
    };
    let text = serde_json::to_string(&primary).unwrap();
    assert!(!text.contains("step"), "{text}");
    let old: CommandKind =
        serde_json::from_str(r#"{"kind":"console_input","server_id":"00000000-0000-0000-0000-000000000000","line":"status"}"#)
            .unwrap();
    assert_eq!(old, primary);

    let to_step = CommandKind::ConsoleInput {
        server_id: Uuid::nil(),
        line: "status".into(),
        step: Some("db".to_owned()),
    };
    let text = serde_json::to_string(&to_step).unwrap();
    assert!(text.contains(r#""step":"db""#), "{text}");
    assert_eq!(serde_json::from_str::<CommandKind>(&text).unwrap(), to_step);
    assert!(to_step.validate().is_ok());
    for bad in ["", "../db", "a b", "db\n"] {
        let kind = CommandKind::ConsoleInput {
            server_id: Uuid::nil(),
            line: "status".into(),
            step: Some(bad.to_owned()),
        };
        assert!(kind.validate().is_err(), "{bad:?}");
    }
}

#[test]
fn server_state_carries_degraded_steps_only_when_there_are_some() {
    let state = |degraded_steps: Vec<String>| Event::ServerState {
        server_id: Uuid::nil(),
        state: ServerRunState::Running,
        detail: Some("degraded: db".to_owned()),
        exit_code: None,
        config_hash: None,
        console_tail: Vec::new(),
        degraded_steps,
    };
    let none = serde_json::to_string(&state(Vec::new())).unwrap();
    assert!(!none.contains("degraded_steps"), "{none}");
    let old: Event = serde_json::from_str(
        r#"{"kind":"server_state","server_id":"00000000-0000-0000-0000-000000000000","state":"running","detail":"degraded: db"}"#,
    )
    .unwrap();
    assert_eq!(old, state(Vec::new()));

    let some = state(vec!["db".to_owned(), "proxy".to_owned()]);
    let text = serde_json::to_string(&some).unwrap();
    assert!(
        text.contains(r#""degraded_steps":["db","proxy"]"#),
        "{text}"
    );
    assert_eq!(serde_json::from_str::<Event>(&text).unwrap(), some);
    assert!(some.validate().is_ok());
    assert!(state(vec!["../x".to_owned()]).validate().is_err());
    assert!(state(vec!["s".to_owned(); 17]).validate().is_err());
}

#[test]
fn desired_state_sync_defaults_to_no_order() {
    let text = frame(
        r#"{"type":"command","data":{"command_id":"00000000-0000-0000-0000-000000000002","lease_secs":60,"attempt":1,"kind":{"kind":"desired_state_sync","servers":[{"server_id":"00000000-0000-0000-0000-000000000003","running":true,"config_revision":4}]}}}"#,
    );
    let Body::Command(command) = Envelope::decode(&text).expect("sync").body else {
        panic!("not a command");
    };
    assert_eq!(
        command.kind,
        CommandKind::DesiredStateSync {
            servers: vec![DesiredServer {
                server_id: Uuid::from_u128(3),
                running: true,
                config_revision: 4,
                start_pending: false,
                start_command: None,
            }],
            generation: 0,
        }
    );
}

#[test]
fn heartbeat_and_missing_optionals_decode() {
    let text = frame(r#"{"type":"heartbeat","data":{}}"#);
    let envelope = Envelope::decode(&text).expect("heartbeat without running list");
    assert_eq!(
        envelope.body,
        Body::Heartbeat(Heartbeat { running: vec![] })
    );
}

#[test]
fn receipts_name_between_one_and_the_maximum_of_frames() {
    let ids = |n: usize| {
        (0..n)
            .map(|i| Uuid::from_u128(i as u128))
            .collect::<Vec<_>>()
    };
    assert!(Receipt { ids: ids(1) }.validate().is_ok());
    assert!(
        Receipt {
            ids: ids(MAX_RECEIPT_IDS)
        }
        .validate()
        .is_ok()
    );
    assert!(Receipt { ids: Vec::new() }.validate().is_err());
    assert!(
        Receipt {
            ids: ids(MAX_RECEIPT_IDS + 1)
        }
        .validate()
        .is_err()
    );
    let text =
        frame(r#"{"type":"receipt","data":{"ids":["00000000-0000-0000-0000-000000000009"]}}"#);
    assert_eq!(
        Envelope::decode(&text).expect("receipt").body,
        Body::Receipt(Receipt {
            ids: vec![Uuid::from_u128(9)]
        })
    );
    let empty = frame(r#"{"type":"receipt","data":{"ids":[]}}"#);
    assert!(matches!(
        Envelope::decode(&empty),
        Err(ProtocolError::Invalid(_))
    ));
}

#[test]
fn config_edit_items_round_trip_and_are_sensitive_fields() {
    use gw_protocol::command::{ConfigEdit, ConfigEditItem, ConfigFormat, ConfigMode};

    let mut kind = CommandKind::ConfigApply {
        server_id: Uuid::from_u128(1),
        scope: ConfigScope::Full,
        revision: 3,
        files: vec![
            ConfigFile::whole("a.cfg", "whole"),
            ConfigFile {
                path: "b.ini".into(),
                content: Sensitive::new(String::new()),
                edit: Some(ConfigEdit {
                    format: ConfigFormat::Ini,
                    mode: ConfigMode::Merge,
                    items: vec![ConfigEditItem {
                        path: String::new(),
                        category: "S".into(),
                        key: "K".into(),
                        value: Sensitive::new("v".into()),
                        duplicate_key: false,
                        remove: true,
                    }],
                    max_bytes: Some(1024),
                    restart_required: true,
                    resource: Some("main".into()),
                }),
            },
        ],
    };
    assert!(kind.validate().is_ok());
    let text = serde_json::to_string(&kind).unwrap();
    assert_eq!(serde_json::from_str::<CommandKind>(&text).unwrap(), kind);
    assert_eq!(kind.sensitive_fields_mut().len(), 3);
    // A file without an edit keeps the original wire shape.
    let plain = serde_json::to_string(&ConfigFile::whole("a", "b")).unwrap();
    assert!(!plain.contains("edit"), "{plain}");
}

#[test]
fn config_applied_results_validate_their_digests() {
    use gw_protocol::event::ConfigFileResult;

    let ok = ResultData::ConfigApplied {
        config_hash: "a".repeat(64),
        restart_required: false,
        files: vec![ConfigFileResult {
            path: "a.cfg".into(),
            resource: None,
            sha256: Some("b".repeat(64)),
            changed: true,
        }],
    };
    assert!(ok.validate().is_ok());
    let text = serde_json::to_string(&ok).unwrap();
    assert_eq!(serde_json::from_str::<ResultData>(&text).unwrap(), ok);
    let bad = ResultData::ConfigApplied {
        config_hash: "nope".into(),
        restart_required: false,
        files: Vec::new(),
    };
    assert!(bad.validate().is_err());
}
