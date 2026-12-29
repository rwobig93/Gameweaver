//! Woven hosts: the internal certificate authority, enrollment, renewal and revocation, the
//! Woven listener and the session hub.
//!
//! [`WovenState`] holds the trust bundle, the Woven listener's certificate, the enrollment
//! throttle, the revocation signal and the [`hub::WovenHub`]. It is attached to `AppState`
//! at startup by [`start`]. The Woven listener ([`listener`]) serves [`enroll::routes`] and
//! the session WebSocket; the user API is in `api::hosts_enroll`.
//!
//! Module list is append-only: a feature adds one `pub mod` line.

pub mod auto_rollout;
pub mod bundle;
pub mod ca;
pub mod commands;
pub mod dispatcher;
pub mod downloads;
pub mod enroll;
pub mod hosts;
pub mod hub;
pub mod install;
pub mod install_commands;
pub mod listener;
pub mod session;
pub mod telemetry;
pub mod update_source;
pub mod update_target;
pub mod updates;

use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use anyhow::Context;
use tokio::sync::broadcast;

use crate::app::AppState;
use crate::config::ServerConfig;
use crate::email::limiter::RateWindow;
use crate::rbac::ScopeKind;
use ca::{CaError, ServerIdentity, WovenCa};
use hub::WovenHub;

/// Enrollment attempts accepted per client address and [`ENROLL_WINDOW`].
pub const ENROLL_LIMIT: usize = 20;
/// Window of [`ENROLL_LIMIT`].
pub const ENROLL_WINDOW: Duration = Duration::from_mins(1);
/// Revocations a slow subscriber may fall behind by before it must re-check every session.
const REVOCATION_BUFFER: usize = 256;

/// Where Woven reaches this server: the host from `woven.public_host` (or, failing that, the
/// host of `http.public_url`) and the port of `woven.bind`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WovenEndpoint {
    /// DNS name or IP address.
    pub host: String,
    /// TCP port of the Woven listener.
    pub port: u16,
}

impl WovenEndpoint {
    /// The endpoint for `config`, when a usable public host is configured.
    pub fn from_config(config: &ServerConfig) -> Option<Self> {
        let host = match config.woven.public_host.as_deref() {
            Some(host) => host.trim().to_owned(),
            None => crate::http::tls::names_from_public_url(config.http.public_url.as_deref())
                .into_iter()
                .next()?,
        };
        // The host ends up in a command line an operator pastes into a shell.
        let valid = !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'));
        valid.then(|| Self {
            host,
            port: config.woven.bind.port(),
        })
    }

    /// `https://<host>:<port>`, with IPv6 addresses in brackets.
    pub fn url(&self) -> String {
        if self.host.contains(':') {
            format!("https://[{}]:{}", self.host, self.port)
        } else {
            format!("https://{}:{}", self.host, self.port)
        }
    }
}

/// Names the Woven listener certificate carries: the public host and the loopback names.
pub fn listener_names(endpoint: Option<&WovenEndpoint>) -> Vec<String> {
    let mut names: Vec<String> = endpoint.map(|e| e.host.clone()).into_iter().collect();
    for local in ["localhost", "127.0.0.1", "::1"] {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(local)) {
            names.push(local.to_owned());
        }
    }
    names
}

/// Process-wide Woven state.
#[derive(Debug)]
pub struct WovenState {
    ca: WovenCa,
    endpoint: Option<WovenEndpoint>,
    names: Vec<String>,
    server: Mutex<Option<Arc<ServerIdentity>>>,
    /// Enrollment attempts per client address.
    pub enroll_limit: RateWindow,
    /// First-install downloads per client address.
    pub install_limit: RateWindow,
    /// Install script downloads without a token per client address.
    pub script_limit: RateWindow,
    bundle: Arc<bundle::BundledWoven>,
    revocations: broadcast::Sender<String>,
    hub: Arc<WovenHub>,
    commands: Arc<commands::CommandService>,
    telemetry: Option<Arc<telemetry::Telemetry>>,
    update_targets: RwLock<Arc<dyn update_target::UpdateTargets>>,
    desired_states: Arc<crate::servers::desired_state::DesiredStates>,
    update_push: updates::PushState,
}

impl WovenState {
    /// State over `ca` for `config`, with `hub` tracking the live sessions and `commands`
    /// queueing work for them.
    pub fn new(
        ca: WovenCa,
        config: &ServerConfig,
        hub: Arc<WovenHub>,
        commands: Arc<commands::CommandService>,
    ) -> Self {
        let endpoint = WovenEndpoint::from_config(config);
        let desired_states = Arc::new(crate::servers::desired_state::DesiredStates::new(
            Arc::clone(&commands),
            Arc::clone(&hub),
        ));
        Self {
            desired_states,
            ca,
            names: listener_names(endpoint.as_ref()),
            endpoint,
            server: Mutex::new(None),
            enroll_limit: RateWindow::new(ENROLL_LIMIT, ENROLL_WINDOW),
            install_limit: RateWindow::new(install::INSTALL_LIMIT, install::INSTALL_WINDOW),
            script_limit: RateWindow::new(install::SCRIPT_LIMIT, install::SCRIPT_WINDOW),
            bundle: Arc::new(bundle::BundledWoven::new(
                config.updates.woven_bundle_dir.clone(),
                crate::updates::running_version(),
            )),
            revocations: broadcast::channel(REVOCATION_BUFFER).0,
            hub,
            commands,
            telemetry: None,
            update_targets: RwLock::new(Arc::new(update_target::ServerVersionTargets::current())),
            update_push: updates::PushState::default(),
        }
    }

    /// Woven update pushes: download slots and the release cache's fetches.
    pub fn update_push(&self) -> &updates::PushState {
        &self.update_push
    }

    /// The live Woven sessions: sending to hosts, inbound handlers, presence and connection
    /// diagnostics.
    pub fn hub(&self) -> &Arc<WovenHub> {
        &self.hub
    }

    /// The command queue: enqueueing work for hosts, activities, cancellation and the
    /// dispatcher's state.
    pub fn commands(&self) -> &Arc<commands::CommandService> {
        &self.commands
    }

    /// Delivery of game servers' desired state to their hosts.
    pub fn desired_states(&self) -> &Arc<crate::servers::desired_state::DesiredStates> {
        &self.desired_states
    }

    /// Attach the telemetry service that stores inventory and metrics.
    #[must_use]
    pub fn with_telemetry(mut self, telemetry: Arc<telemetry::Telemetry>) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    /// Inventory and metrics of hosts, when the server runs it.
    pub fn telemetry(&self) -> Option<&Arc<telemetry::Telemetry>> {
        self.telemetry.as_ref()
    }

    /// The Woven bundle shipped with this server.
    pub fn bundle(&self) -> &Arc<bundle::BundledWoven> {
        &self.bundle
    }

    /// The provider that decides which Woven version each host should run.
    pub fn update_targets(&self) -> Arc<dyn update_target::UpdateTargets> {
        Arc::clone(
            &self
                .update_targets
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Replace the update-target provider.
    pub fn set_update_targets(&self, targets: Arc<dyn update_target::UpdateTargets>) {
        *self
            .update_targets
            .write()
            .unwrap_or_else(PoisonError::into_inner) = targets;
    }

    /// The certificate authority and trust bundle.
    pub fn ca(&self) -> &WovenCa {
        &self.ca
    }

    /// Where Woven reaches this server; `None` when no public host is configured.
    pub fn endpoint(&self) -> Option<&WovenEndpoint> {
        self.endpoint.as_ref()
    }

    /// The listener certificate, issued on first use and reissued once two thirds of its
    /// validity have passed. Woven pins the CA, so a new leaf never breaks a connection.
    pub async fn server_identity(&self) -> Result<Arc<ServerIdentity>, CaError> {
        let now = crate::auth::now();
        if let Some(current) = self.cached_server_identity()
            && !current.due_for_renewal(now)
        {
            return Ok(current);
        }
        let issued = Arc::new(self.ca.key().await?.issue_server(&self.names, now)?);
        *self.server.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&issued));
        Ok(issued)
    }

    /// The listener certificate last issued by [`WovenState::server_identity`], without
    /// reissuing; for synchronous certificate resolvers.
    pub fn cached_server_identity(&self) -> Option<Arc<ServerIdentity>> {
        self.server
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Host ids whose certificates were just revoked; the session hub closes their live
    /// connections. A receiver that lags must re-check every open session.
    pub fn subscribe_revocations(&self) -> broadcast::Receiver<String> {
        self.revocations.subscribe()
    }

    /// Announce that `host_id` lost its certificates.
    pub fn announce_revocation(&self, host_id: &str) {
        // Having no subscribers (no listener running) is not an error.
        let _ = self.revocations.send(host_id.to_owned());
    }
}

/// Load or create the CA, issue the listener certificate, register the host lookup for
/// authorization, and attach the result to `state`.
pub async fn start(state: AppState) -> anyhow::Result<AppState> {
    let db = state.db.clone().context("no database is attached")?;
    let store = state
        .secrets
        .clone()
        .context("no secret store is attached")?;
    let ca = WovenCa::load_or_create(&db, Arc::clone(&store))
        .await
        .context("cannot load the Woven certificate authority")?;
    let hub = Arc::new(WovenHub::new(db.clone(), Arc::clone(&state.events)));
    let commands = Arc::new(commands::CommandService::new(
        db.clone(),
        Arc::clone(&store),
        Arc::clone(&hub),
        Arc::clone(&state.events),
        Arc::clone(&state.auth),
        Arc::clone(&state.rbac),
        state.shutdown.clone(),
    ));
    let telemetry = Arc::new(telemetry::Telemetry::new(
        db.clone(),
        Arc::clone(&hub),
        Arc::clone(&state.events),
    ));
    let woven =
        WovenState::new(ca, &state.config, hub, commands).with_telemetry(Arc::clone(&telemetry));
    if woven.endpoint().is_none() {
        tracing::warn!(
            "woven.public_host is not set and http.public_url has no usable host; hosts cannot be enrolled until one is configured"
        );
    }
    woven
        .server_identity()
        .await
        .context("cannot issue the Woven listener certificate")?;
    state
        .rbac
        .entities
        .register(ScopeKind::Host, Arc::new(hosts::HostLookup::new(db)));
    drop(telemetry.start(state.shutdown.clone()));
    // Subscribed before the listener starts, so no connection is missed.
    drop(Arc::clone(woven.desired_states()).start(state.shutdown.clone()));
    Ok(state.with_woven(Arc::new(woven)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_prefers_the_woven_host_and_validates_it() {
        let mut config = ServerConfig::default();
        assert_eq!(WovenEndpoint::from_config(&config), None);
        config.http.public_url = Some("https://panel.example.com:8443/x".into());
        let endpoint = WovenEndpoint::from_config(&config).unwrap();
        assert_eq!(endpoint.url(), "https://panel.example.com:7443");
        config.woven.public_host = Some("woven.example.com".into());
        assert_eq!(
            WovenEndpoint::from_config(&config).unwrap().host,
            "woven.example.com"
        );
        config.woven.public_host = Some("2001:db8::1".into());
        assert_eq!(
            WovenEndpoint::from_config(&config).unwrap().url(),
            "https://[2001:db8::1]:7443"
        );
        config.woven.public_host = Some("bad host;rm".into());
        assert_eq!(WovenEndpoint::from_config(&config), None);
    }

    #[test]
    fn listener_names_include_loopback_once() {
        let endpoint = WovenEndpoint {
            host: "localhost".into(),
            port: 7443,
        };
        assert_eq!(
            listener_names(Some(&endpoint)),
            ["localhost", "127.0.0.1", "::1"]
        );
        assert_eq!(listener_names(None).len(), 3);
    }
}
