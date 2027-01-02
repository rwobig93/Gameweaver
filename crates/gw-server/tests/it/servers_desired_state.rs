//! Desired state delivery: a fake Woven on the real listener receives its servers' desired
//! state when it connects and when it changes while it is online.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{authz, harness, woven_session, woven_support};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gw_protocol::command::{CommandKind, DesiredServer};
use gw_server::servers::desired_state::{DesiredStateSource, DesiredStates, SourceFuture};
use harness::with_each_backend;
use tokio::sync::Notify;
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use woven_support::rig;

/// How long a test listens to be sure nothing more arrives.
const QUIET: Duration = Duration::from_millis(600);

#[derive(Debug, Default)]
struct Source {
    servers: Mutex<Vec<DesiredServer>>,
    asked: Mutex<Vec<String>>,
}

impl DesiredStateSource for Source {
    fn host_servers<'a>(&'a self, host_id: &'a str) -> SourceFuture<'a> {
        self.asked.lock().unwrap().push(host_id.to_owned());
        let servers = self.servers.lock().unwrap().clone();
        Box::pin(std::future::ready(Ok(servers)))
    }
}

/// A source that hands over what it read late, when `slow` is set.
#[derive(Debug, Default)]
struct SlowSource {
    source: Source,
    slow: AtomicBool,
    read: Notify,
    go_on: Notify,
}

impl DesiredStateSource for SlowSource {
    fn host_servers<'a>(&'a self, host_id: &'a str) -> SourceFuture<'a> {
        Box::pin(async move {
            let servers = self.source.host_servers(host_id).await;
            if self.slow.swap(false, Ordering::SeqCst) {
                self.read.notify_one();
                self.go_on.notified().await;
            }
            servers
        })
    }
}

fn desired(n: u128, running: bool) -> DesiredServer {
    DesiredServer {
        server_id: Uuid::from_u128(n),
        running,
        config_revision: 1,
        start_pending: false,
        start_command: None,
    }
}

/// The next `desired_state_sync` within `wait`, skipping other commands.
async fn next_sync(fake: &mut FakeWoven, wait: Duration) -> Option<(Vec<DesiredServer>, u64)> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let command = fake.command_within(left).await?;
        if let CommandKind::DesiredStateSync {
            servers,
            generation,
        } = command.kind
        {
            return Some((servers, generation));
        }
    }
}

fn desired_states(world: &authz::World) -> Arc<DesiredStates> {
    Arc::clone(world.app.state.woven.as_ref().unwrap().desired_states())
}

#[tokio::test]
async fn a_host_gets_its_desired_state_on_connect_and_on_change_while_online() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let states = desired_states(&world);
        let source = Arc::new(Source::default());
        *source.servers.lock().unwrap() = vec![desired(1, true), desired(2, false)];
        states.register_source(Arc::clone(&source) as Arc<dyn DesiredStateSource>);

        let identity = Identity::enroll(&world, 41).await;
        let mut fake = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let (servers, first) = next_sync(&mut fake, WAIT).await.expect("a sync on connect");
        assert_eq!(servers, [desired(1, true), desired(2, false)]);
        assert!(first > 0);
        assert_eq!(
            *source.asked.lock().unwrap(),
            vec![identity.host_id.clone()]
        );

        *source.servers.lock().unwrap() = vec![desired(1, false), desired(2, false)];
        let queued = states.changed(&identity.host_id).await.unwrap();
        assert_eq!(queued.len(), 1);
        let (servers, second) = next_sync(&mut fake, WAIT).await.expect("a sync on change");
        assert_eq!(servers, [desired(1, false), desired(2, false)]);
        assert!(second > first);

        // An offline host gets nothing now; its next connection brings the current state.
        fake.close().await;
        let hub = Arc::clone(world.app.state.woven.as_ref().unwrap().hub());
        let deadline = tokio::time::Instant::now() + WAIT;
        while hub.is_online(&identity.host_id) {
            assert!(tokio::time::Instant::now() < deadline, "host stayed online");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        *source.servers.lock().unwrap() = vec![desired(1, true)];
        assert_eq!(states.changed(&identity.host_id).await.unwrap().len(), 0);

        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test]
async fn nothing_is_sent_without_a_source_or_without_servers() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 42).await;
        let mut fake = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        assert_eq!(next_sync(&mut fake, QUIET).await, None);

        let states = desired_states(&world);
        states.register_source(Arc::new(Source::default()));
        assert_eq!(states.changed(&identity.host_id).await.unwrap().len(), 0);
        assert_eq!(next_sync(&mut fake, QUIET).await, None);
        fake.close().await;
        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test]
async fn a_state_read_before_a_change_never_passes_for_the_newer_one() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let states = desired_states(&world);
        let slow = Arc::new(SlowSource::default());
        *slow.source.servers.lock().unwrap() = vec![desired(1, true)];
        states.register_source(Arc::clone(&slow) as Arc<dyn DesiredStateSource>);
        let identity = Identity::enroll(&world, 43).await;
        let mut fake = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        next_sync(&mut fake, WAIT).await.expect("a sync on connect");

        slow.slow.store(true, Ordering::SeqCst);
        let (sync, host) = (Arc::clone(&states), identity.host_id.clone());
        let late = tokio::spawn(async move { sync.changed(&host).await.unwrap().len() });
        slow.read.notified().await;
        *slow.source.servers.lock().unwrap() = vec![desired(1, false)];
        assert_eq!(states.changed(&identity.host_id).await.unwrap().len(), 1);
        slow.go_on.notify_one();
        assert_eq!(late.await.unwrap(), 1);

        let one = next_sync(&mut fake, WAIT).await.expect("a sync");
        let other = next_sync(&mut fake, WAIT).await.expect("another sync");
        let newest = if one.1 > other.1 { one } else { other };
        assert_eq!(newest.0, [desired(1, false)], "Woven keeps the newest");
        fake.close().await;
        stop(&world, handle).await;
    })
    .await;
}
