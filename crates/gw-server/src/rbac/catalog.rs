//! The permission catalogue: every verb the server authorizes, and the entity levels.
//!
//! Append-only registry: a feature adds one line per new verb to the `verbs!` invocation at
//! the end of the list and leaves neighbouring lines alone. Each line gives the doc text,
//! the variant, the stored string, the entity kinds the verb can be granted on (global is
//! always allowed) and the non-Admin levels that include it. The Admin level of an entity
//! includes every verb that can be granted on its kind, so new verbs join it automatically.

use std::collections::BTreeSet;
use std::fmt;

use serde::Serialize;

use super::scope::ScopeKind;

/// A set of verbs.
pub type VerbSet = BTreeSet<Verb>;

/// Prefix of the stored form of a [`Level`].
pub const LEVEL_PREFIX: &str = "level:";

/// A share level on one entity, standing for a set of verbs on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Every verb on the entity. The owner holds it; only Admins and owners grant it.
    Admin,
    /// Run, configure and change files, console and backups.
    Edit,
    /// Change configuration and read files.
    Configure,
    /// Start the server.
    Start,
    /// Stop the server.
    Stop,
    /// See the entity.
    View,
    /// Share the entity with others, up to the sharer's own level.
    Permission,
}

impl Level {
    /// Every level.
    pub const ALL: &'static [Self] = &[
        Self::Admin,
        Self::Edit,
        Self::Configure,
        Self::Start,
        Self::Stop,
        Self::View,
        Self::Permission,
    ];

    /// Name without the stored prefix.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Edit => "edit",
            Self::Configure => "configure",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::View => "view",
            Self::Permission => "permission",
        }
    }

    /// Stored form, `level:<name>`.
    pub fn stored(self) -> String {
        format!("{LEVEL_PREFIX}{}", self.as_str())
    }

    /// Parse the name without prefix.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|l| l.as_str() == text)
    }

    /// The verbs this level stands for on an entity of `kind`; empty when the level does
    /// not apply to the kind.
    pub fn verbs_at(self, kind: ScopeKind) -> VerbSet {
        Verb::ALL
            .iter()
            .copied()
            .filter(|v| v.scopes().contains(&kind))
            .filter(|v| self == Self::Admin || v.levels().contains(&self))
            .collect()
    }
}

/// What a grant confers: one verb, or a level on an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    /// One verb.
    Verb(Verb),
    /// A level; only on entities.
    Level(Level),
}

impl Permission {
    /// Parse a stored or wire value: a verb or `level:<name>`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.strip_prefix(LEVEL_PREFIX) {
            Some(level) => Level::parse(level).map(Self::Level),
            None => Verb::parse(text).map(Self::Verb),
        }
    }

    /// Stored form.
    pub fn stored(self) -> String {
        match self {
            Self::Verb(verb) => verb.as_str().to_owned(),
            Self::Level(level) => level.stored(),
        }
    }

    /// The verbs conferred at `kind` (`None` for global); empty when the permission cannot
    /// be granted there.
    pub fn verbs_at(self, kind: Option<ScopeKind>) -> VerbSet {
        match (self, kind) {
            (Self::Verb(verb), None) => VerbSet::from([verb]),
            (Self::Verb(verb), Some(kind)) if verb.scopes().contains(&kind) => {
                VerbSet::from([verb])
            }
            (Self::Level(level), Some(kind)) => level.verbs_at(kind),
            _ => VerbSet::new(),
        }
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.stored())
    }
}

/// A verb usable as a type parameter, for [`super::Authorized`].
pub trait VerbMarker: Send + Sync + 'static {
    /// The verb.
    const VERB: Verb;
}

macro_rules! verbs {
    ($(
        $(#[doc = $doc:literal])+
        $name:ident = $text:literal, [$($scope:ident),*], [$($level:ident),*];
    )+) => {
        /// A permission verb. Its stored form is the dotted string, such as `server.start`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Verb {
            $(
                $(#[doc = $doc])+
                $name,
            )+
        }

        impl Verb {
            /// Every verb, in catalogue order.
            pub const ALL: &'static [Self] = &[$(Self::$name),+];

            /// Stored and wire form.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$name => $text,)+
                }
            }

            /// Entity kinds the verb can be granted on, besides globally.
            pub const fn scopes(self) -> &'static [ScopeKind] {
                match self {
                    $(Self::$name => &[$(ScopeKind::$scope),*],)+
                }
            }

            /// Non-Admin levels that include the verb.
            pub const fn levels(self) -> &'static [Level] {
                match self {
                    $(Self::$name => &[$(Level::$level),*],)+
                }
            }

            /// One-line description for the permission editor.
            pub fn description(self) -> &'static str {
                match self {
                    $(Self::$name => concat!($($doc),+).trim(),)+
                }
            }
        }

        /// One marker type per verb, for `Authorized<verb::...>`.
        pub mod verb {
            $(
                $(#[doc = $doc])+
                #[derive(Debug, Clone, Copy)]
                pub struct $name;

                impl super::VerbMarker for $name {
                    const VERB: super::Verb = super::Verb::$name;
                }
            )+
        }
    };
}

verbs! {
    /// Create, disable and reset accounts and service accounts, and assign roles.
    UserManage = "user.manage", [], [];
    /// Create, edit and delete roles and global grants.
    RoleManage = "role.manage", [], [];
    /// Read the audit log.
    AuditRead = "audit.read", [], [];
    /// Change runtime settings.
    SettingsManage = "settings.manage", [], [];
    /// Run, enable and disable background jobs.
    JobsManage = "jobs.manage", [], [];
    /// Apply server and Woven updates.
    SystemUpdate = "system.update", [], [];
    /// See a host and its status.
    HostView = "host.view", [Host], [View, Start, Stop, Configure, Edit, Permission];
    /// Change a host's settings or remove it.
    HostManage = "host.manage", [Host], [Configure, Edit];
    /// Enroll new hosts.
    HostEnroll = "host.enroll", [], [];
    /// See the game catalogue.
    GameView = "game.view", [], [];
    /// Add, edit and remove games.
    GameManage = "game.manage", [], [];
    /// See a profile.
    ProfileView = "profile.view", [Profile], [View, Configure, Edit, Permission];
    /// Edit a profile.
    ProfileEdit = "profile.edit", [Profile], [Configure, Edit];
    /// See a server and its status.
    ServerView = "server.view", [Host, Server], [View, Start, Stop, Configure, Edit, Permission];
    /// Create servers; on a host when granted there.
    ServerCreate = "server.create", [Host], [];
    /// Change a server's settings and configuration.
    ServerEdit = "server.edit", [Host, Server], [Configure, Edit];
    /// Start a server.
    ServerStart = "server.start", [Host, Server], [Start, Edit];
    /// Stop a server.
    ServerStop = "server.stop", [Host, Server], [Stop, Edit];
    /// Read a server's console.
    ServerConsoleRead = "server.console.read", [Host, Server], [Start, Stop, Configure, Edit];
    /// Send console commands to a server.
    ServerConsoleWrite = "server.console.write", [Host, Server], [Edit];
    /// Read a server's files.
    ServerFilesRead = "server.files.read", [Host, Server], [Configure, Edit];
    /// Change a server's files.
    ServerFilesWrite = "server.files.write", [Host, Server], [Edit];
    /// Back up and restore a server.
    ServerBackup = "server.backup", [Host, Server], [Edit];
    /// Delete a server.
    ServerDelete = "server.delete", [Host, Server], [];
    /// Share a server: manage grants on it.
    ServerPermissions = "server.permissions", [Host, Server], [Permission];
    /// Share a host: manage grants on it.
    HostPermissions = "host.permissions", [Host], [Permission];
    /// Share a profile: manage grants on it.
    ProfilePermissions = "profile.permissions", [Profile], [Permission];
}

impl Verb {
    /// Parse the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|v| v.as_str() == text)
    }

    /// Group shown in the permission editor: the text before the first dot.
    pub fn group(self) -> &'static str {
        self.as_str()
            .split_once('.')
            .map_or(self.as_str(), |(group, _)| group)
    }
}

impl fmt::Display for Verb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Verb {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn verbs_are_unique_and_round_trip() {
        let mut seen = HashSet::new();
        for verb in Verb::ALL {
            assert!(seen.insert(verb.as_str()), "duplicate {verb}");
            assert_eq!(Verb::parse(verb.as_str()), Some(*verb));
            assert!(!verb.as_str().contains(':'), "{verb} clashes with levels");
            assert_ne!(verb.description(), "", "{verb}");
            for level in verb.levels() {
                assert_ne!(*level, Level::Admin, "Admin is implicit for {verb}");
                assert!(!verb.scopes().is_empty(), "{verb} has levels but no scopes");
            }
        }
        assert_eq!(Verb::parse("server.unknown"), None);
    }

    #[test]
    fn levels_map_to_verbs_per_kind() {
        let view = Level::View.verbs_at(ScopeKind::Server);
        assert_eq!(view, VerbSet::from([Verb::ServerView]));
        let admin = Level::Admin.verbs_at(ScopeKind::Server);
        assert!(admin.contains(&Verb::ServerDelete));
        assert!(!admin.contains(&Verb::UserManage));
        assert!(
            !admin.contains(&Verb::ServerCreate),
            "create applies to hosts"
        );
        for level in Level::ALL {
            assert!(
                level.verbs_at(ScopeKind::Server).is_subset(&admin),
                "{level:?} exceeds Admin"
            );
        }
        assert!(Level::Start.verbs_at(ScopeKind::Profile).is_empty());
        assert!(
            Level::Admin
                .verbs_at(ScopeKind::Host)
                .contains(&Verb::ServerCreate)
        );
        let permission = Level::Permission.verbs_at(ScopeKind::Server);
        assert_eq!(
            permission,
            VerbSet::from([Verb::ServerView, Verb::ServerPermissions])
        );
    }

    #[test]
    fn permissions_parse_and_apply_by_scope() {
        assert_eq!(
            Permission::parse("level:edit"),
            Some(Permission::Level(Level::Edit))
        );
        assert_eq!(
            Permission::parse("server.start"),
            Some(Permission::Verb(Verb::ServerStart))
        );
        assert_eq!(Permission::parse("level:owner"), None);
        assert!(Permission::Level(Level::View).verbs_at(None).is_empty());
        assert!(
            Permission::Verb(Verb::UserManage)
                .verbs_at(Some(ScopeKind::Server))
                .is_empty()
        );
        assert_eq!(
            Permission::Verb(Verb::UserManage).verbs_at(None),
            VerbSet::from([Verb::UserManage])
        );
    }
}
