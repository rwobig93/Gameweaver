//! The browser WebSocket, `GET /api/ws`.
//!
//! One connection per browser tab carries every topic the page subscribes to. The upgrade
//! needs a valid session cookie (never a query parameter) and an `Origin` equal to the
//! server's, because browsers send cookies on cross-site WebSocket handshakes. After the
//! upgrade each subscription is authorized against the topic's access rule, and authorized
//! again for every event delivered, using the grant cache. Role and grant changes therefore
//! apply at once: the socket stays open, other topics keep flowing, and the topic whose
//! access was lost ends with `unsubscribed`.
//!
//! The session is bound to the socket: sign-out, password change, account disable and
//! sign-out-everywhere close it, a rotated session id moves it to the new id, and a periodic
//! check catches revocations made in another process (the recovery CLI, another instance).
//!
//! Memory is bounded per connection: messages and frames are at most 64 KiB, a connection
//! holds at most 64 subscriptions and a small queue of events, and a subscriber that cannot
//! keep up skips events and is told to resync instead of buffering them.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use gw_db::repo::users::UserRow;
use gw_protocol::browser::{
    ClientMessage, ErrorCode, EventPayload, MAX_MESSAGE_BYTES, MAX_SUBSCRIPTIONS, ServerMessage,
    UnsubscribeReason, close_code,
};
use tokio::sync::{broadcast, mpsc};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, timeout};
use utoipa::OpenApi;

use super::{ConnectionPermit, Refusal, SocketLimits};
use crate::api::openapi::{Forbidden, RateLimited, Unauthorized};
use crate::app::AppState;
use crate::auth::AuthError;
use crate::auth::mfa::{self, MfaState};
use crate::auth::session::{SessionKey, SessionRevoked, Sessions};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::events::{EventBus, Resolved, Resume, Stamped, Topic};
use crate::rbac::cache::Invalidation;
use crate::rbac::{Authz, Policy, Principal, Routes};

/// Close code for a server-side failure (RFC 6455).
const INTERNAL_ERROR: u16 = 1011;
/// Time a closing connection waits for the peer's close reply.
const CLOSE_GRACE: Duration = Duration::from_secs(1);
/// How long a check that found its session gone waits for the notice of a rotation: the
/// database change commits before the notice is published.
const ROTATION_GRACE: Duration = Duration::from_millis(500);
/// Messages a client may send in a burst.
const BURST: f64 = 128.0;
/// Messages per second a client may sustain.
const REFILL_PER_SEC: f64 = 32.0;
/// Read and write buffer per connection.
const BUFFER_BYTES: usize = 16 * 1024;
/// Upper bound for the write buffer, so a stalled peer cannot grow it.
const MAX_WRITE_BUFFER_BYTES: usize = 256 * 1024;

/// The operations of this module, merged into the API document by `api::openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(upgrade))]
pub struct Doc;

/// Routes of the browser socket.
pub fn routes() -> Routes {
    Routes::new().get("/ws", upgrade, Policy::Authenticated)
}

/// Upgrade to the multiplexed browser WebSocket (message types in the generated protocol
/// bindings). Needs the session cookie and an `Origin` equal to the server's.
#[utoipa::path(
    get,
    path = "/api/ws",
    operation_id = "realtime_connect",
    tag = "realtime",
    security(("session_cookie" = [])),
    responses(
        (status = 101, description = "Switching to the WebSocket protocol"),
        Unauthorized,
        Forbidden,
        RateLimited,
    ),
)]
async fn upgrade(
    State(state): State<AppState>,
    authz: Authz,
    client: ClientIp,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    state
        .auth
        .csrf
        .check_websocket(&headers)
        .map_err(|reason| ApiError::Forbidden(reason.to_owned()))?;
    let session = authz
        .session
        .ok_or_else(|| ApiError::Unauthorized("authentication required".into()))?;
    let permit = state
        .sockets
        .admit(&session.user.id)
        .map_err(|refusal| match refusal {
            Refusal::Server | Refusal::Account => ApiError::RateLimited {
                retry_after_secs: Some(5),
            },
        })?;
    // Subscribed before the upgrade completes, so a revocation or change that happens while
    // the handshake finishes is not missed.
    let feeds = Feeds {
        sessions: state.auth.hub.subscribe(),
        access: state.rbac.cache.subscribe(),
    };
    let limits = state.sockets.limits().clone();
    Ok(ws
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .read_buffer_size(BUFFER_BYTES)
        .write_buffer_size(BUFFER_BYTES)
        .max_write_buffer_size(MAX_WRITE_BUFFER_BYTES)
        .on_upgrade(move |socket| async move {
            let (connection, inbox) = Connection::new(
                state,
                socket,
                session.user,
                session.key,
                client,
                limits,
                permit,
            );
            connection.run(inbox, feeds).await;
        }))
}

struct Feeds {
    sessions: broadcast::Receiver<SessionRevoked>,
    access: broadcast::Receiver<Invalidation>,
}

/// What the loop does after handling something.
enum Flow {
    Continue,
    /// Send a close frame with this code and reason, then end.
    Close(u16, &'static str),
    /// The peer is gone or unwritable; end without a close frame.
    Dropped,
}

/// Token bucket limiting how fast a client may send messages.
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn new() -> Self {
        Self {
            tokens: BURST,
            at: Instant::now(),
        }
    }

    fn take(&mut self) -> bool {
        self.take_at(Instant::now())
    }

    fn take_at(&mut self, now: Instant) -> bool {
        let elapsed = now.duration_since(self.at).as_secs_f64();
        self.at = now;
        self.tokens = (self.tokens + elapsed * REFILL_PER_SEC).min(BURST);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Something a subscription forwarder hands to the connection.
struct Forwarded {
    sub_id: u64,
    topic: Arc<str>,
    item: ForwardedItem,
}

enum ForwardedItem {
    Event(Arc<Stamped>),
    /// The subscriber fell behind and skipped events; the topic is at `seq` now.
    Resync(u64),
}

struct Sub {
    id: u64,
    topic: Topic,
    /// What the lookups report about the thing the topic names.
    scope: Option<Resolved>,
    task: AbortHandle,
}

/// The account behind a socket, with what is needed to authorize it.
#[derive(Clone)]
struct Identity {
    state: AppState,
    user: UserRow,
    principal: Principal,
}

impl Identity {
    /// The actor with grants as the cache holds them right now, so a change that was just
    /// made is visible. `None` when the grants cannot be loaded; callers then fail closed.
    async fn authz(&self) -> Option<Authz> {
        let db = self.state.db().ok()?;
        match self.state.rbac.cache.get_or_load(db, &self.user.id).await {
            Ok(grants) => Some(Authz {
                principal: self.principal.clone(),
                disabled: self.user.disabled,
                grants,
                session: None,
            }),
            Err(error) => {
                tracing::warn!(%error, "cannot load grants for a websocket");
                None
            }
        }
    }

    /// Re-read the session and the account from the database and apply the second-factor gate.
    async fn check_session(&mut self, key: SessionKey) -> Flow {
        let Ok(db) = self.state.db() else {
            return Flow::Close(INTERNAL_ERROR, "internal error");
        };
        match Sessions::new(db, &self.state.auth).check(key).await {
            Ok(current) => {
                self.user = current.user;
                self.check_mfa(&current.session).await
            }
            Err(AuthError::Unauthenticated) => {
                Flow::Close(close_code::SESSION_ENDED, "session ended")
            }
            Err(error) => {
                // A database hiccup must not sign everyone out; the next check retries.
                tracing::warn!(%error, "websocket session check failed");
                Flow::Continue
            }
        }
    }

    /// Close the socket, without ending the session, when the second factor became
    /// outstanding, such as a role that now requires MFA from an account without it.
    async fn check_mfa(&self, session: &gw_db::repo::sessions::SessionRow) -> Flow {
        let (Ok(db), Some(authz)) = (self.state.db().cloned(), self.authz().await) else {
            return Flow::Close(INTERNAL_ERROR, "internal error");
        };
        match mfa::state_of(&db, session, authz.grants.require_mfa).await {
            Ok(MfaState::Satisfied) => Flow::Continue,
            Ok(_) => Flow::Close(close_code::MFA_REQUIRED, "second factor required"),
            Err(error) => {
                tracing::warn!(%error, "websocket second-factor check failed");
                Flow::Continue
            }
        }
    }

    /// The periodic check: address rules, session, second factor and every subscription.
    /// Reads only; the connection applies the result.
    async fn recheck(
        mut self,
        key: SessionKey,
        client: ClientIp,
        stall: Duration,
        subs: Vec<(Arc<str>, u64, Topic)>,
    ) -> Rechecked {
        if !stall.is_zero() {
            tokio::time::sleep(stall).await;
        }
        let done = |flow, user, verdicts| Rechecked {
            key,
            flow,
            user,
            verdicts,
        };
        if crate::http::ipfilter::refuses(&self.state, &client) {
            return done(
                Flow::Close(close_code::POLICY, "address refused"),
                None,
                Vec::new(),
            );
        }
        let flow = self.check_session(key).await;
        if !matches!(flow, Flow::Continue) {
            return done(flow, None, Vec::new());
        }
        let user = Some(self.user.clone());
        let Some(authz) = self.authz().await else {
            return done(
                Flow::Close(INTERNAL_ERROR, "internal error"),
                user,
                Vec::new(),
            );
        };
        let mut verdicts = Vec::with_capacity(subs.len());
        for (sub_key, id, topic) in subs {
            let scope = self.resolve_scope(&topic).await;
            let allowed = topic.allows(&authz, scope.as_ref());
            verdicts.push(Verdict {
                key: sub_key,
                id,
                scope,
                allowed,
            });
        }
        done(Flow::Continue, user, verdicts)
    }

    /// Whether the account may read `payload` on a topic it receives. An activity that comes
    /// without an entity, on the feed of all servers or after its server was removed, follows the
    /// rule of the activity list.
    async fn may_read(
        &self,
        authz: &Authz,
        scope: Option<&Resolved>,
        payload: &EventPayload,
    ) -> bool {
        let EventPayload::Activity { activity } = payload else {
            return true;
        };
        if scope.is_some() {
            return true;
        }
        let Ok(woven) = self.state.woven() else {
            return false;
        };
        match woven.commands().listed(authz, &activity.id).await {
            Ok(listed) => listed,
            Err(error) => {
                tracing::warn!(%error, "cannot look up an activity for a websocket");
                false
            }
        }
    }

    async fn resolve_scope(&self, topic: &Topic) -> Option<Resolved> {
        if let Some(run) = topic.job_run() {
            return match self.state.jobs.as_ref()?.audience_of(run).await {
                Ok(audience) => audience.map(Resolved::JobRun),
                Err(error) => {
                    tracing::warn!(%error, "cannot look up a job run for a websocket");
                    None
                }
            };
        }
        let bare = topic.entity()?;
        match self.state.rbac.entities.find(bare.kind(), bare.id()).await {
            Ok(found) => found.map(Resolved::Entity),
            Err(error) => {
                tracing::warn!(%error, "cannot look up an entity for a websocket");
                None
            }
        }
    }
}

/// What the periodic check found out about one subscription.
struct Verdict {
    key: Arc<str>,
    id: u64,
    scope: Option<Resolved>,
    allowed: bool,
}

/// The result of a periodic check, for the loop to apply.
struct Rechecked {
    /// The session key the check ran with; a result for a rotated key is stale.
    key: SessionKey,
    flow: Flow,
    user: Option<UserRow>,
    verdicts: Vec<Verdict>,
}

/// One accepted socket.
struct Connection {
    state: AppState,
    socket: WebSocket,
    who: Identity,
    key: SessionKey,
    client: ClientIp,
    limits: SocketLimits,
    subs: HashMap<Arc<str>, Sub>,
    next_sub: u64,
    tasks: JoinSet<()>,
    queue: mpsc::Sender<Forwarded>,
    bucket: Bucket,
    _permit: ConnectionPermit,
}

impl Connection {
    fn new(
        state: AppState,
        socket: WebSocket,
        user: UserRow,
        key: SessionKey,
        client: ClientIp,
        limits: SocketLimits,
        permit: ConnectionPermit,
    ) -> (Self, mpsc::Receiver<Forwarded>) {
        let (queue, inbox) = mpsc::channel(limits.queue.max(1));
        let connection = Self {
            who: Identity {
                principal: Principal::for_user(&user),
                state: state.clone(),
                user,
            },
            state,
            socket,
            key,
            client,
            limits,
            subs: HashMap::new(),
            next_sub: 0,
            tasks: JoinSet::new(),
            queue,
            bucket: Bucket::new(),
            _permit: permit,
        };
        (connection, inbox)
    }

    async fn run(mut self, mut inbox: mpsc::Receiver<Forwarded>, mut feeds: Feeds) {
        let shutdown = self.state.shutdown.clone();
        let mut recheck = tokio::time::interval_at(
            Instant::now() + self.limits.recheck_interval,
            self.limits.recheck_interval,
        );
        recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let idle = tokio::time::sleep(self.limits.idle_timeout);
        tokio::pin!(idle);

        let mut checking: Option<tokio::task::JoinHandle<Rechecked>> = None;
        let mut flow = self.check_session().await;
        flow = self.confirm_ended(&mut feeds.sessions, flow).await;
        while matches!(flow, Flow::Continue) {
            flow = tokio::select! {
                biased;
                () = shutdown.cancelled() => Flow::Close(close_code::GOING_AWAY, "server shutting down"),
                revoked = feeds.sessions.recv() => self.on_session_event(revoked).await,
                changed = feeds.access.recv() => self.on_access_change(changed).await,
                Some(item) = inbox.recv() => self.deliver(item).await,
                () = &mut idle => Flow::Close(close_code::IDLE_TIMEOUT, "idle timeout"),
                message = self.socket.recv() => {
                    idle.as_mut().reset(Instant::now() + self.limits.idle_timeout);
                    match message {
                        Some(Ok(message)) => self.on_message(message).await,
                        Some(Err(_)) | None => Flow::Dropped,
                    }
                }
                result = async {
                    match checking.as_mut() {
                        Some(task) => task.await,
                        None => std::future::pending().await,
                    }
                } => {
                    checking = None;
                    let flow = self.apply_recheck(result).await;
                    self.confirm_ended(&mut feeds.sessions, flow).await
                }
                _ = recheck.tick(), if checking.is_none() => {
                    checking = Some(self.start_recheck());
                    Flow::Continue
                }
            };
        }
        if let Some(task) = checking {
            task.abort();
        }
        if let Flow::Close(code, reason) = flow {
            self.close(code, reason).await;
        }
        self.tasks.shutdown().await;
    }

    async fn close(&mut self, code: u16, reason: &'static str) {
        let frame = Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        }));
        if !matches!(
            timeout(self.limits.write_timeout, self.socket.send(frame)).await,
            Ok(Ok(()))
        ) {
            return;
        }
        // Wait briefly for the peer's reply so the close frame is not lost to a reset.
        let _ = timeout(CLOSE_GRACE, async {
            while let Some(Ok(message)) = self.socket.recv().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        })
        .await;
    }

    async fn send(&mut self, message: &ServerMessage) -> Flow {
        let Ok(text) = serde_json::to_string(message) else {
            return Flow::Close(INTERNAL_ERROR, "internal error");
        };
        match timeout(
            self.limits.write_timeout,
            self.socket.send(Message::Text(text.into())),
        )
        .await
        {
            Ok(Ok(())) => Flow::Continue,
            Ok(Err(_)) | Err(_) => Flow::Dropped,
        }
    }

    async fn error(&mut self, code: ErrorCode, message: &str, topic: Option<String>) -> Flow {
        self.send(&ServerMessage::Error {
            code,
            message: message.to_owned(),
            topic,
        })
        .await
    }

    // --- session ---

    async fn check_session(&mut self) -> Flow {
        self.who.check_session(self.key).await
    }

    async fn on_session_event(
        &mut self,
        event: Result<SessionRevoked, broadcast::error::RecvError>,
    ) -> Flow {
        use broadcast::error::RecvError;
        match event {
            Ok(SessionRevoked::Session { key, .. }) if key == self.key => {
                Flow::Close(close_code::SESSION_ENDED, "session ended")
            }
            Ok(SessionRevoked::User { user_id, keep })
                if user_id == self.who.user.id && keep != Some(self.key) =>
            {
                Flow::Close(close_code::SESSION_ENDED, "session ended")
            }
            Ok(SessionRevoked::Rotated { from, to, .. }) if from == self.key => {
                self.key = to;
                Flow::Continue
            }
            Ok(_) | Err(RecvError::Closed) => Flow::Continue,
            Err(RecvError::Lagged(_)) => self.check_session().await,
        }
    }

    /// A check found the session gone. Wait briefly for the notice of a rotation the check
    /// outran; a session that was rotated is checked again under its new id, and only a
    /// session that is still gone closes the socket.
    async fn confirm_ended(
        &mut self,
        sessions: &mut broadcast::Receiver<SessionRevoked>,
        flow: Flow,
    ) -> Flow {
        if !matches!(flow, Flow::Close(close_code::SESSION_ENDED, _)) {
            return flow;
        }
        let started = self.key;
        let deadline = Instant::now() + ROTATION_GRACE;
        while let Ok(event) = tokio::time::timeout_at(deadline, sessions.recv()).await {
            let next = self.on_session_event(event).await;
            if !matches!(next, Flow::Continue) {
                return next;
            }
            if self.key != started {
                return self.check_session().await;
            }
        }
        flow
    }

    /// Start a periodic check in its own task, so the loop keeps serving the socket meanwhile.
    fn start_recheck(&self) -> tokio::task::JoinHandle<Rechecked> {
        let subs = self
            .subs
            .iter()
            .map(|(key, sub)| (Arc::clone(key), sub.id, sub.topic.clone()))
            .collect();
        tokio::spawn(self.who.clone().recheck(
            self.key,
            self.client,
            self.limits.recheck_stall,
            subs,
        ))
    }

    async fn apply_recheck(&mut self, result: Result<Rechecked, tokio::task::JoinError>) -> Flow {
        let Ok(result) = result else {
            return Flow::Close(INTERNAL_ERROR, "internal error");
        };
        if result.key != self.key {
            // The session id rotated while the check ran; the next check uses the new one.
            return Flow::Continue;
        }
        if let Some(user) = result.user {
            self.who.user = user;
        }
        if !matches!(result.flow, Flow::Continue) {
            return result.flow;
        }
        for verdict in result.verdicts {
            // A subscription replaced or added while the check ran was authorized when it was made.
            let current = self
                .subs
                .get_mut(&verdict.key)
                .filter(|s| s.id == verdict.id);
            let Some(sub) = current else {
                continue;
            };
            if verdict.allowed {
                sub.scope = verdict.scope;
            } else {
                let flow = self.end_subscription(&verdict.key).await;
                if !matches!(flow, Flow::Continue) {
                    return flow;
                }
            }
        }
        Flow::Continue
    }

    // --- access ---

    async fn on_access_change(
        &mut self,
        change: Result<Invalidation, broadcast::error::RecvError>,
    ) -> Flow {
        use broadcast::error::RecvError;
        let affects_me = match &change {
            Ok(Invalidation::All | Invalidation::Server(_)) | Err(RecvError::Lagged(_)) => true,
            Ok(Invalidation::User(id)) => *id == self.who.user.id,
            Err(RecvError::Closed) => false,
        };
        if affects_me {
            let flow = self.check_session().await;
            if !matches!(flow, Flow::Continue) || self.subs.is_empty() {
                return flow;
            }
            return self.recheck_subscriptions().await;
        }
        Flow::Continue
    }

    /// Re-authorize every subscription and end those the account may no longer receive.
    async fn recheck_subscriptions(&mut self) -> Flow {
        let Some(authz) = self.who.authz().await else {
            return Flow::Close(INTERNAL_ERROR, "internal error");
        };
        let keys: Vec<Arc<str>> = self.subs.keys().cloned().collect();
        for key in keys {
            let Some(topic) = self.subs.get(&key).map(|s| s.topic.clone()) else {
                continue;
            };
            let scope = self.who.resolve_scope(&topic).await;
            if topic.allows(&authz, scope.as_ref()) {
                if let Some(sub) = self.subs.get_mut(&key) {
                    sub.scope = scope;
                }
            } else {
                let flow = self.end_subscription(&key).await;
                if !matches!(flow, Flow::Continue) {
                    return flow;
                }
            }
        }
        Flow::Continue
    }

    async fn end_subscription(&mut self, key: &Arc<str>) -> Flow {
        if let Some(sub) = self.subs.remove(key) {
            sub.task.abort();
        }
        self.send(&ServerMessage::Unsubscribed {
            topic: key.to_string(),
            reason: UnsubscribeReason::Forbidden,
        })
        .await
    }

    // --- events from the bus ---

    async fn deliver(&mut self, item: Forwarded) -> Flow {
        let Some(sub) = self.subs.get(&item.topic) else {
            return Flow::Continue;
        };
        if sub.id != item.sub_id {
            return Flow::Continue;
        }
        let (topic, scope) = (sub.topic.clone(), sub.scope.clone());
        let Some(authz) = self.who.authz().await else {
            return Flow::Close(INTERNAL_ERROR, "internal error");
        };
        if !topic.allows(&authz, scope.as_ref()) {
            return self.end_subscription(&item.topic).await;
        }
        if let ForwardedItem::Event(event) = &item.item
            && !(self.who.may_read(&authz, scope.as_ref(), &event.payload)).await
        {
            return Flow::Continue;
        }
        let message = match item.item {
            ForwardedItem::Event(event) => ServerMessage::Event {
                topic: item.topic.to_string(),
                seq: event.seq,
                payload: event.payload.clone(),
            },
            ForwardedItem::Resync(seq) => ServerMessage::ResyncRequired {
                topic: item.topic.to_string(),
                seq,
            },
        };
        self.send(&message).await
    }

    // --- messages from the client ---

    async fn on_message(&mut self, message: Message) -> Flow {
        let text = match message {
            Message::Text(text) => text,
            Message::Binary(_) => {
                return Flow::Close(close_code::POLICY, "text messages only");
            }
            Message::Ping(_) | Message::Pong(_) => return Flow::Continue,
            Message::Close(_) => return Flow::Dropped,
        };
        if !self.bucket.take() {
            return Flow::Close(close_code::RATE_LIMITED, "too many messages");
        }
        let parsed: ClientMessage = match serde_json::from_str(text.as_str()) {
            Ok(parsed) => parsed,
            Err(_) => {
                return self
                    .error(ErrorCode::Validation, "malformed message", None)
                    .await;
            }
        };
        match parsed {
            ClientMessage::Ping => self.send(&ServerMessage::Pong).await,
            ClientMessage::Unsubscribe { topic } => {
                if let Some(sub) = self.subs.remove(topic.as_str()) {
                    sub.task.abort();
                }
                Flow::Continue
            }
            ClientMessage::Subscribe {
                topic,
                since_seq,
                epoch,
            } => self.subscribe(topic, since_seq, epoch).await,
        }
    }

    async fn subscribe(
        &mut self,
        key: String,
        since_seq: Option<u64>,
        epoch: Option<String>,
    ) -> Flow {
        let Ok(topic) = Topic::parse(&key) else {
            return self
                .error(ErrorCode::Validation, "unknown topic", Some(key))
                .await;
        };
        if !self.subs.contains_key(topic.key()) && self.subs.len() >= MAX_SUBSCRIPTIONS {
            return self
                .error(
                    ErrorCode::LimitExceeded,
                    "too many subscriptions on this connection",
                    Some(key),
                )
                .await;
        }
        let Some(authz) = self.who.authz().await else {
            return Flow::Close(INTERNAL_ERROR, "internal error");
        };
        let scope = self.who.resolve_scope(&topic).await;
        if !topic.allows(&authz, scope.as_ref()) {
            // The same answer for a topic that does not exist for the caller and one that
            // is forbidden, so topic ids reveal nothing.
            return self
                .error(
                    ErrorCode::Forbidden,
                    "you cannot subscribe to this topic",
                    Some(key),
                )
                .await;
        }

        let bus = Arc::clone(&self.state.events);
        // Sequence numbers only mean something within one run of the bus.
        let since = match (since_seq, epoch) {
            (None, _) => None,
            (Some(seq), Some(epoch)) if epoch == bus.epoch() => Some(seq),
            (Some(_), _) => Some(u64::MAX),
        };
        let subscription = match bus.subscribe(&topic, since) {
            Ok(subscription) => subscription,
            Err(error) => {
                tracing::warn!(%error, "cannot subscribe a websocket");
                return self
                    .error(ErrorCode::Internal, "cannot subscribe right now", Some(key))
                    .await;
            }
        };
        if let Some(old) = self.subs.remove(topic.key()) {
            old.task.abort();
        }

        let mut replies = vec![ServerMessage::Subscribed {
            topic: key.clone(),
            seq: subscription.seq,
            epoch: bus.epoch().to_owned(),
        }];
        match subscription.resume {
            Resume::Live => {}
            Resume::Replay(events) => {
                for event in events {
                    if !(self.who.may_read(&authz, scope.as_ref(), &event.payload)).await {
                        continue;
                    }
                    replies.push(ServerMessage::Event {
                        topic: key.clone(),
                        seq: event.seq,
                        payload: event.payload.clone(),
                    });
                }
            }
            Resume::Resync => replies.push(ServerMessage::ResyncRequired {
                topic: key.clone(),
                seq: subscription.seq,
            }),
        }
        for reply in &replies {
            let flow = self.send(reply).await;
            if !matches!(flow, Flow::Continue) {
                return flow;
            }
        }

        self.next_sub += 1;
        let sub_id = self.next_sub;
        let shared_key: Arc<str> = Arc::from(key.as_str());
        let task = self.tasks.spawn(forward(
            bus,
            topic.clone(),
            sub_id,
            Arc::clone(&shared_key),
            subscription.events,
            self.queue.clone(),
        ));
        self.subs.insert(
            shared_key,
            Sub {
                id: sub_id,
                topic,
                scope,
                task,
            },
        );
        Flow::Continue
    }
}

/// Moves a subscription's events into the connection's bounded queue.
///
/// When the queue is full the forwarder waits, so the subscriber's position in the bus ring
/// falls behind. Once it is more than the ring's capacity behind, the next receive reports
/// the loss; the forwarder then re-seats at the topic's tail and tells the client to resync
/// rather than replaying what it skipped.
async fn forward(
    bus: Arc<EventBus>,
    topic: Topic,
    sub_id: u64,
    key: Arc<str>,
    mut events: broadcast::Receiver<Arc<Stamped>>,
    queue: mpsc::Sender<Forwarded>,
) {
    use broadcast::error::RecvError;
    loop {
        let item = match events.recv().await {
            Ok(event) => ForwardedItem::Event(event),
            Err(RecvError::Lagged(_)) => match bus.subscribe(&topic, None) {
                Ok(fresh) => {
                    events = fresh.events;
                    ForwardedItem::Resync(fresh.seq)
                }
                Err(_) => return,
            },
            Err(RecvError::Closed) => return,
        };
        let forwarded = Forwarded {
            sub_id,
            topic: Arc::clone(&key),
            item,
        };
        if queue.send(forwarded).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bucket_allows_a_burst_then_throttles() {
        let mut bucket = Bucket::new();
        let start = bucket.at;
        let mut allowed = |now| (0..200).filter(|_| bucket.take_at(now)).count();
        assert_eq!(allowed(start), 128);
        assert_eq!(allowed(start + Duration::from_secs(1)), 32);
    }

    #[tokio::test]
    async fn a_forwarder_that_cannot_keep_up_reports_a_resync_not_a_backlog() {
        let bus = Arc::new(EventBus::with_capacity(4, 0));
        let topic = Topic::system();
        let subscription = bus.subscribe(&topic, None).unwrap();
        let (queue, mut inbox) = mpsc::channel(2);
        let task = tokio::spawn(forward(
            Arc::clone(&bus),
            topic.clone(),
            1,
            Arc::from("system"),
            subscription.events,
            queue,
        ));
        // The consumer is stalled: the queue holds 2 and the forwarder waits on a third.
        for n in 0..50 {
            bus.publish(
                &topic,
                EventPayload::System {
                    message: n.to_string(),
                },
            )
            .unwrap();
            tokio::task::yield_now().await;
        }
        let mut seen = Vec::new();
        let mut resync = None;
        while let Ok(Some(item)) =
            tokio::time::timeout(Duration::from_millis(200), inbox.recv()).await
        {
            match item.item {
                ForwardedItem::Event(event) => seen.push(event.seq),
                ForwardedItem::Resync(seq) => resync = Some(seq),
            }
        }
        assert_eq!(
            resync,
            Some(50),
            "the lost events are reported with the new tail"
        );
        assert!(
            seen.len() < 50,
            "skipped events were not buffered: {seen:?}"
        );
        assert!(seen.windows(2).all(|w| w[0] < w[1]));
        task.abort();
    }
}
