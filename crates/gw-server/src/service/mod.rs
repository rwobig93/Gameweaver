//! Running the server as an operating system service.

pub mod systemd;
#[cfg(windows)]
pub mod windows;

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

/// Hooks a service host (the Windows service manager) hands to the server run loop. The
/// default does nothing, which is the console case.
#[derive(Clone, Default)]
pub struct HostHooks {
    stop: Option<CancellationToken>,
    ready: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl HostHooks {
    /// Hooks that cancel `stop` when the host asks the server to stop and call `ready` once the
    /// server serves.
    pub fn new(stop: CancellationToken, ready: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            stop: Some(stop),
            ready: Some(Arc::new(ready)),
        }
    }

    /// Cancels `shutdown` when the host asks the server to stop. Needs a running Tokio runtime.
    pub fn link_stop(&self, shutdown: &CancellationToken) {
        if let Some(stop) = self.stop.clone() {
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                stop.cancelled().await;
                tracing::info!("stop requested by the service manager");
                shutdown.cancel();
            });
        }
    }

    /// Tells the host that start-up finished.
    pub fn ready(&self) {
        if let Some(ready) = &self.ready {
            ready();
        }
    }
}

/// `service install|uninstall|start|stop|status`. The service exists on Windows only; Linux
/// installs use the systemd unit.
#[cfg_attr(
    not(windows),
    allow(
        clippy::needless_pass_by_value,
        reason = "the Windows implementation consumes the action"
    )
)]
pub fn manage(action: crate::cli::ServiceAction) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        windows::manage(action)
    }
    #[cfg(not(windows))]
    {
        let _ = action;
        anyhow::bail!("the service commands exist on Windows only; use the systemd unit on Linux")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[tokio::test]
    async fn a_stop_request_cancels_the_shutdown_token() {
        let stop = CancellationToken::new();
        let called = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&called);
        let hooks = HostHooks::new(stop.clone(), move || flag.store(true, Ordering::SeqCst));
        let shutdown = CancellationToken::new();
        hooks.link_stop(&shutdown);
        hooks.ready();
        assert!(called.load(Ordering::SeqCst));
        stop.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), shutdown.cancelled())
            .await
            .expect("the shutdown token is cancelled");
    }

    #[test]
    fn default_hooks_do_nothing() {
        HostHooks::default().ready();
    }
}
