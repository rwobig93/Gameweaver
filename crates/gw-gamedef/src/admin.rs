//! The patches of an overlay that only an admin may write.
//!
//! A patch that chooses a program, its arguments or environment, a path, a console command or
//! what a backup holds decides what runs on the host as the game account, and with which
//! files. Everything else (config items, option toggles, readiness, query) is open to every
//! editor of the profile.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::{ProfileOverlay, StopPatch};

/// Why a document needs an admin to write it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum AdminReason {
    /// Free-form extra args on a launch step.
    ExtraArgs {
        /// Launch step key.
        step: String,
    },
    /// An overlay defines a resource the game default does not have.
    NewResource {
        /// Resource key.
        key: String,
    },
    /// An overlay replaces the path of a resource.
    ResourcePath {
        /// Resource key.
        key: String,
    },
    /// An overlay defines a launch step.
    NewStep {
        /// Launch step key.
        step: String,
    },
    /// An overlay removes a launch step.
    RemovedStep {
        /// Launch step key.
        step: String,
    },
    /// An overlay replaces the program of a launch step.
    Program {
        /// Launch step key.
        step: String,
    },
    /// An overlay replaces the arguments of a launch step.
    Arguments {
        /// Launch step key.
        step: String,
    },
    /// An overlay changes the environment of a launch step.
    Environment {
        /// Launch step key.
        step: String,
    },
    /// An overlay replaces how a launch step is asked to stop.
    StepStop {
        /// Launch step key.
        step: String,
    },
    /// An overlay replaces the stop method or its commands.
    Stop,
    /// An overlay replaces the backup spec.
    Backup,
}

/// The kinds of [`AdminReason`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdminKind {
    /// [`AdminReason::ExtraArgs`].
    ExtraArgs,
    /// [`AdminReason::NewResource`].
    NewResource,
    /// [`AdminReason::ResourcePath`].
    ResourcePath,
    /// [`AdminReason::NewStep`].
    NewStep,
    /// [`AdminReason::RemovedStep`].
    RemovedStep,
    /// [`AdminReason::Program`].
    Program,
    /// [`AdminReason::Arguments`].
    Arguments,
    /// [`AdminReason::Environment`].
    Environment,
    /// [`AdminReason::StepStop`].
    StepStop,
    /// [`AdminReason::Stop`].
    Stop,
    /// [`AdminReason::Backup`].
    Backup,
}

impl AdminKind {
    /// Every kind.
    pub const ALL: [Self; 11] = [
        Self::ExtraArgs,
        Self::NewResource,
        Self::ResourcePath,
        Self::NewStep,
        Self::RemovedStep,
        Self::Program,
        Self::Arguments,
        Self::Environment,
        Self::StepStop,
        Self::Stop,
        Self::Backup,
    ];

    /// Whether giving a profile that holds such a patch to a server, or taking the patch out
    /// of a profile, needs an admin as well. The two kinds of schema version 1 need one only
    /// to be written.
    pub const fn is_strict(self) -> bool {
        !matches!(self, Self::ExtraArgs | Self::NewResource)
    }
}

impl AdminReason {
    /// The kind of the reason.
    pub const fn kind(&self) -> AdminKind {
        match self {
            Self::ExtraArgs { .. } => AdminKind::ExtraArgs,
            Self::NewResource { .. } => AdminKind::NewResource,
            Self::ResourcePath { .. } => AdminKind::ResourcePath,
            Self::NewStep { .. } => AdminKind::NewStep,
            Self::RemovedStep { .. } => AdminKind::RemovedStep,
            Self::Program { .. } => AdminKind::Program,
            Self::Arguments { .. } => AdminKind::Arguments,
            Self::Environment { .. } => AdminKind::Environment,
            Self::StepStop { .. } => AdminKind::StepStop,
            Self::Stop => AdminKind::Stop,
            Self::Backup => AdminKind::Backup,
        }
    }
}

impl std::fmt::Display for AdminReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExtraArgs { step } => write!(f, "extra arguments of launch step `{step}`"),
            Self::NewResource { key } => write!(f, "new resource `{key}`"),
            Self::ResourcePath { key } => write!(f, "path of resource `{key}`"),
            Self::NewStep { step } => write!(f, "new launch step `{step}`"),
            Self::RemovedStep { step } => write!(f, "removal of launch step `{step}`"),
            Self::Program { step } => write!(f, "program of launch step `{step}`"),
            Self::Arguments { step } => write!(f, "arguments of launch step `{step}`"),
            Self::Environment { step } => write!(f, "environment of launch step `{step}`"),
            Self::StepStop { step } => write!(f, "stop of launch step `{step}`"),
            Self::Stop => f.write_str("stop method and command"),
            Self::Backup => f.write_str("backup settings"),
        }
    }
}

/// One admin-only patch with what it says, so two versions of an overlay can be compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminPatch {
    /// What the patch does and to what.
    pub reason: AdminReason,
    content: Value,
}

impl ProfileOverlay {
    /// The patches only an admin may write.
    pub fn admin_patches(&self) -> Vec<AdminPatch> {
        let mut out = Vec::new();
        let mut push = |reason, content| out.push(AdminPatch { reason, content });
        for patch in &self.resources {
            let key = || patch.key.clone();
            if let Some(file) = &patch.define {
                push(AdminReason::NewResource { key: key() }, json!(file));
            }
            if patch.path_windows.is_some() || patch.path_linux.is_some() {
                push(
                    AdminReason::ResourcePath { key: key() },
                    json!([patch.path_windows, patch.path_linux]),
                );
            }
        }
        let mut defined = 0_usize;
        for patch in &self.launch {
            let step = || patch.step.clone();
            if patch.remove {
                push(AdminReason::RemovedStep { step: step() }, Value::Null);
            }
            if let Some(define) = &patch.define {
                // Steps of equal priority start in declaration order, so the order counts.
                push(
                    AdminReason::NewStep { step: step() },
                    json!([defined, define]),
                );
                defined += 1;
            }
            if let Some(program) = &patch.program {
                push(AdminReason::Program { step: step() }, json!(program));
            }
            if let Some(args) = &patch.args {
                push(AdminReason::Arguments { step: step() }, json!(args));
            }
            if !patch.env.is_empty() {
                push(AdminReason::Environment { step: step() }, json!(patch.env));
            }
            if let Some(stop) = &patch.stop {
                push(AdminReason::StepStop { step: step() }, json!(stop));
            }
            if let Some(extra) = patch.extra_args.as_ref().filter(|a| !a.is_empty()) {
                push(AdminReason::ExtraArgs { step: step() }, json!(extra));
            }
        }
        if let Some(stop) = &self.stop
            && *stop
                != (StopPatch {
                    graceful_timeout_secs: stop.graceful_timeout_secs,
                    ..StopPatch::default()
                })
        {
            push(
                AdminReason::Stop,
                json!([
                    stop.method,
                    stop.command,
                    stop.signal,
                    stop.before,
                    stop.wait_secs
                ]),
            );
        }
        if let Some(backup) = &self.backup {
            push(AdminReason::Backup, json!(backup));
        }
        out
    }

    /// What replacing `stored` with this overlay changes that only an admin may change. Empty
    /// means any editor of the profile may write it: patches an admin made before may stay as
    /// they are.
    pub fn admin_changes(&self, stored: Option<&Self>) -> Vec<AdminReason> {
        let before = stored.map_or_default(Self::admin_patches);
        let after = self.admin_patches();
        let mut changed: Vec<AdminReason> = after
            .iter()
            .filter(|patch| !before.contains(patch))
            .map(|patch| patch.reason.clone())
            .collect();
        for patch in before {
            let gone = !after.iter().any(|a| a.reason == patch.reason);
            if gone && patch.reason.kind().is_strict() {
                changed.push(patch.reason);
            }
        }
        changed
    }

    /// The patches that keep a user who is no admin from giving this overlay to a server.
    pub fn admin_only_to_assign(&self) -> Vec<AdminReason> {
        self.admin_patches()
            .into_iter()
            .map(|patch| patch.reason)
            .filter(|reason| reason.kind().is_strict())
            .collect()
    }
}
