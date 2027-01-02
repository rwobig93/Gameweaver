//! Topics of the event bus and who may receive them.
//!
//! Append-only registry: a feature that publishes events adds one [`TopicSpec`] line to
//! [`TOPICS`] (and, when it wants a typed constructor, one function to [`Topic`]) and leaves
//! its neighbors alone. A topic key is the topic name, followed by `:` and an id for topics
//! that have one: `server:{id}`, `host:{id}`, `jobs`, `job:{run_id}`, `notifications:{user_id}`,
//! `system`.
//!
//! Payloads published on a topic must contain only what every permitted subscriber may see:
//! subscribers are authorized per topic, not per field, and never receive secrets. Activities
//! whose server the topic does not name, or that was removed, are checked one by one by the
//! socket.

use std::fmt;

use super::EventError;
use crate::jobs::Audience;
use crate::rbac::{Authz, Principal, Scope, ScopeKind, Verb};

/// Longest topic id.
const MAX_ID: usize = 64;

/// Who may subscribe to a topic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Whoever can view the entity named by the topic id: the entity kind's view verb,
    /// held globally, on the entity or (for servers) on its host.
    Entity(ScopeKind),
    /// Whoever holds the verb globally.
    Global(Verb),
    /// Only the account named by the topic id.
    Account,
    /// Any signed-in, enabled account.
    Signed,
    /// Whoever holds the verb on the entity named by the topic id: globally, on the entity
    /// or (for servers) on its host.
    EntityVerb(ScopeKind, Verb),
    /// Whoever may read the job run named by the topic id ([`Audience`]).
    JobRun,
}

/// What the lookups say about the thing a topic id names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// An entity, with its host when it has one.
    Entity(Scope),
    /// A run of a job with this audience.
    JobRun(Audience),
}

/// One kind of topic.
#[derive(Debug, PartialEq, Eq)]
pub struct TopicSpec {
    /// Name before the `:`.
    pub name: &'static str,
    /// Whether the key carries an id after the name.
    pub has_id: bool,
    /// Who may subscribe.
    pub access: Access,
}

/// Every topic kind. Append one line per feature.
pub const TOPICS: &[TopicSpec] = &[
    TopicSpec {
        name: "server",
        has_id: true,
        access: Access::Entity(ScopeKind::Server),
    },
    TopicSpec {
        name: "host",
        has_id: true,
        access: Access::Entity(ScopeKind::Host),
    },
    TopicSpec {
        name: "jobs",
        has_id: false,
        access: Access::Global(Verb::JobsManage),
    },
    TopicSpec {
        name: "notifications",
        has_id: true,
        access: Access::Account,
    },
    TopicSpec {
        name: "system",
        has_id: false,
        access: Access::Signed,
    },
    TopicSpec {
        name: "settings",
        has_id: false,
        access: Access::Global(Verb::SettingsManage),
    },
    TopicSpec {
        name: "game",
        has_id: true,
        access: Access::Global(Verb::GameView),
    },
    TopicSpec {
        name: "console",
        has_id: true,
        access: Access::EntityVerb(ScopeKind::Server, Verb::ServerConsoleRead),
    },
    TopicSpec {
        name: "job",
        has_id: true,
        access: Access::JobRun,
    },
];

/// A parsed topic key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Topic {
    key: String,
    spec: usize,
}

impl Topic {
    /// Parse a key received from a client.
    pub fn parse(key: &str) -> Result<Self, EventError> {
        let (name, id) = match key.split_once(':') {
            Some((name, id)) => (name, Some(id)),
            None => (key, None),
        };
        let (spec, def) = TOPICS
            .iter()
            .enumerate()
            .find(|(_, t)| t.name == name)
            .ok_or_else(|| EventError::UnknownTopic(key.chars().take(64).collect()))?;
        match (def.has_id, id) {
            (true, Some(id)) if valid_id(id) => {}
            (true, Some(id)) if SUB_ID_TOPICS.contains(&def.name) && valid_sub_id(id) => {}
            (false, None) => {}
            _ => return Err(EventError::UnknownTopic(key.chars().take(64).collect())),
        }
        Ok(Self {
            key: key.to_owned(),
            spec,
        })
    }

    fn build(name: &'static str, id: Option<&str>) -> Self {
        let spec = TOPICS
            .iter()
            .position(|t| t.name == name)
            .unwrap_or_default();
        let key = match id {
            Some(id) => format!("{name}:{id}"),
            None => name.to_owned(),
        };
        Self { key, spec }
    }

    /// Events about one game server.
    pub fn server(id: &str) -> Self {
        Self::build("server", Some(id))
    }

    /// Events about one host.
    pub fn host(id: &str) -> Self {
        Self::build("host", Some(id))
    }

    /// Background job activity.
    pub fn jobs() -> Self {
        Self::build("jobs", None)
    }

    /// Progress and log of one run of a background job.
    pub fn job(run_id: &str) -> Self {
        Self::build("job", Some(run_id))
    }

    /// Notifications of one account.
    pub fn notifications(user_id: &str) -> Self {
        Self::build("notifications", Some(user_id))
    }

    /// Notices for every signed-in account.
    pub fn system() -> Self {
        Self::build("system", None)
    }

    /// Changes to the runtime settings.
    pub fn settings() -> Self {
        Self::build("settings", None)
    }

    /// Events about one game, such as a new version.
    pub fn game(id: &str) -> Self {
        Self::build("game", Some(id))
    }

    /// Console output of one game server.
    pub fn console(server_id: &str) -> Self {
        Self::build("console", Some(server_id))
    }

    /// The wire form.
    pub fn key(&self) -> &str {
        &self.key
    }

    fn spec(&self) -> &'static TopicSpec {
        TOPICS.get(self.spec).unwrap_or(&TOPICS[0])
    }

    /// The id part of the key, without a sub-id (`SUB_ID_TOPICS`).
    pub fn id(&self) -> Option<&str> {
        let (_, id) = self.key.split_once(':')?;
        Some(id.split_once(':').map_or(id, |(id, _)| id))
    }

    /// The sub-id after the id, for the topics in `SUB_ID_TOPICS` that carry one.
    pub fn sub_id(&self) -> Option<&str> {
        self.key.splitn(3, ':').nth(2)
    }

    /// Console output of one launch step other than the primary of a game server.
    pub fn console_step(server_id: &str, step: &str) -> Self {
        Self::build("console", Some(&format!("{server_id}:{step}")))
    }

    /// The entity whose view permission governs the topic, when it is an entity topic.
    /// The scope carries no host; callers that know it pass a resolved scope to the
    /// access check.
    pub fn entity(&self) -> Option<Scope> {
        match self.spec().access {
            Access::Entity(kind) | Access::EntityVerb(kind, _) => {
                self.id().map(|id| Scope::new(kind, id))
            }
            _ => None,
        }
    }

    /// The run the topic is about, when it is the topic of a job run.
    pub fn job_run(&self) -> Option<&str> {
        self.id()
            .filter(|_| matches!(self.spec().access, Access::JobRun))
    }

    /// Whether `authz` may receive the topic. `resolved` is what the lookups report about the
    /// thing the topic names; without it only grants on an entity itself and global grants
    /// count, which can only deny more, and nobody receives the topic of a job run.
    pub fn allows(&self, authz: &Authz, resolved: Option<&Resolved>) -> bool {
        if authz.disabled || matches!(authz.principal, Principal::Woven { .. }) {
            return false;
        }
        let entity = match resolved {
            Some(Resolved::Entity(scope)) => Some(scope),
            _ => None,
        };
        match self.spec().access {
            Access::Entity(_) => {
                let bare = self.entity();
                entity
                    .or(bare.as_ref())
                    .is_some_and(|scope| authz.can_view(scope))
            }
            Access::Global(verb) => authz.authorize(verb, None).is_ok(),
            Access::Account => authz.account_id().is_some() && authz.account_id() == self.id(),
            Access::Signed => true,
            Access::EntityVerb(_, verb) => {
                let bare = self.entity();
                entity
                    .or(bare.as_ref())
                    .is_some_and(|scope| authz.authorize(verb, Some(scope)).is_ok())
            }
            Access::JobRun => {
                matches!(resolved, Some(Resolved::JobRun(audience)) if audience.includes(authz))
            }
        }
    }
}

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key)
    }
}

/// Topics whose id may carry one `:{sub}` segment: `console:{server_id}:{step}` for a launch
/// step's console. Access follows the id before it.
const SUB_ID_TOPICS: &[&str] = &["console"];

fn valid_sub_id(id: &str) -> bool {
    id.split_once(':')
        .is_some_and(|(id, sub)| valid_id(id) && gw_protocol::launch::is_step_key(sub))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::rbac::{EffectiveGrants, Level};

    fn authz(id: &str, grants: EffectiveGrants) -> Authz {
        Authz {
            principal: Principal::User {
                id: id.into(),
                username: id.into(),
            },
            disabled: false,
            grants: Arc::new(grants),
            session: None,
        }
    }

    #[test]
    fn keys_parse_and_round_trip() {
        for key in [
            "server:abc-1",
            "host:h_2",
            "jobs",
            "notifications:u",
            "system",
        ] {
            assert_eq!(Topic::parse(key).unwrap().key(), key);
        }
        assert_eq!(Topic::server("s"), Topic::parse("server:s").unwrap());
        assert_eq!(Topic::jobs(), Topic::parse("jobs").unwrap());
        assert_eq!(Topic::notifications("u").id(), Some("u"));
    }

    #[test]
    fn malformed_keys_are_refused() {
        for key in [
            "",
            "server",
            "server:",
            "server:a:b",
            "server:a b",
            "server:../x",
            "jobs:1",
            "job",
            "job:a:b",
            "system:",
            "nope",
            "nope:1",
            &format!("server:{}", "a".repeat(MAX_ID + 1)),
        ] {
            assert!(Topic::parse(key).is_err(), "{key:?}");
        }
    }

    #[test]
    fn every_registered_topic_has_a_unique_name() {
        let mut names: Vec<_> = TOPICS.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TOPICS.len());
        for spec in TOPICS {
            assert!(!spec.name.contains(':'));
        }
    }

    #[test]
    fn entity_topics_follow_view_permission() {
        let view = EffectiveGrants::none().with_scoped(
            Scope::server("a").key().clone(),
            Level::View.verbs_at(ScopeKind::Server),
        );
        let user = authz("u", view);
        assert!(Topic::server("a").allows(&user, None));
        assert!(!Topic::server("b").allows(&user, None));
        assert!(!Topic::host("a").allows(&user, None));
        let start_only = authz(
            "v",
            EffectiveGrants::none().with_scoped(
                Scope::server("a").key().clone(),
                Level::Start.verbs_at(ScopeKind::Server),
            ),
        );
        // Level Start includes server.view, so the server stays visible.
        assert!(Topic::server("a").allows(&start_only, None));
    }

    #[test]
    fn host_grants_reach_server_topics_only_when_the_host_is_known() {
        let on_host = authz(
            "u",
            EffectiveGrants::none().with_scoped(
                Scope::host("h").key().clone(),
                Level::View.verbs_at(ScopeKind::Host),
            ),
        );
        let topic = Topic::server("s");
        assert!(!topic.allows(&on_host, None));
        let on = |host: &str| Resolved::Entity(Scope::server("s").on_host(host));
        assert!(topic.allows(&on_host, Some(&on("h"))));
        assert!(!topic.allows(&on_host, Some(&on("other"))));
    }

    #[test]
    fn a_job_run_is_for_the_audience_of_its_job() {
        let holder = |verb| authz("u", EffectiveGrants::none().with_global([verb].into()));
        let (operator, games) = (holder(Verb::JobsManage), holder(Verb::GameManage));
        let topic = Topic::parse("job:run-1").unwrap();
        assert_eq!(topic.job_run(), Some("run-1"));
        assert_eq!(Topic::game("g").job_run(), None);
        let run = Resolved::JobRun;
        assert!(topic.allows(&operator, Some(&run(Audience::Operators))));
        assert!(topic.allows(&operator, Some(&run(Audience::GameManagers))));
        assert!(!topic.allows(&games, Some(&run(Audience::Operators))));
        assert!(topic.allows(&games, Some(&run(Audience::GameManagers))));
        assert!(!topic.allows(&holder(Verb::GameView), Some(&run(Audience::GameManagers))));
        // A run that does not exist is nobody's, and the list of all runs is for operators.
        assert!(!topic.allows(&operator, None));
        assert!(!topic.allows(&operator, Some(&Resolved::Entity(Scope::server("run-1")))));
        assert!(!Topic::jobs().allows(&games, None));
    }

    #[test]
    fn account_and_global_topics() {
        let me = authz("me", EffectiveGrants::none());
        assert!(Topic::notifications("me").allows(&me, None));
        assert!(!Topic::notifications("you").allows(&me, None));
        assert!(Topic::system().allows(&me, None));
        assert!(!Topic::jobs().allows(&me, None));
        let jobs = authz(
            "j",
            EffectiveGrants::none().with_global([Verb::JobsManage].into()),
        );
        assert!(Topic::jobs().allows(&jobs, None));
        // Even Admin cannot read another account's notifications.
        let admin = authz(
            "a",
            EffectiveGrants::from_rows(Vec::new(), true, false, &[], &[]),
        );
        assert!(Topic::jobs().allows(&admin, None));
        assert!(!Topic::notifications("me").allows(&admin, None));
    }

    #[test]
    fn disabled_and_woven_principals_receive_nothing() {
        let mut me = authz("me", EffectiveGrants::none());
        me.disabled = true;
        assert!(!Topic::system().allows(&me, None));
        assert!(!Topic::notifications("me").allows(&me, None));
        assert!(!Topic::system().allows(&Authz::woven("h"), None));
    }

    #[test]
    fn console_topics_take_one_step_sub_id_governed_by_the_server() {
        let topic = Topic::parse("console:s-1:db.proxy_2").unwrap();
        assert_eq!(topic, Topic::console_step("s-1", "db.proxy_2"));
        assert_eq!(topic.id(), Some("s-1"));
        assert_eq!(topic.sub_id(), Some("db.proxy_2"));
        assert_eq!(topic.entity(), Some(Scope::new(ScopeKind::Server, "s-1")));
        assert_eq!(Topic::console("s-1").sub_id(), None);
        for key in [
            "console:s-1:",
            "console::db",
            "console:s-1:a:b",
            "console:s-1:a b",
            "console:s-1:../x",
            "console:s-1:a/b",
            "server:s-1:db",
            "host:h:db",
            &format!("console:s-1:{}", "a".repeat(65)),
        ] {
            assert!(Topic::parse(key).is_err(), "{key:?}");
        }
    }
}
