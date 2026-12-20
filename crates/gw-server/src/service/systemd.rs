//! systemd integration for `Type=notify` units: readiness, stopping and the watchdog. Every
//! call is a no-op outside a unit that sets `NOTIFY_SOCKET`, and on other platforms.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// How often to ping when the unit sets a watchdog timeout: half of it, as `sd_watchdog_enabled(3)`
/// recommends, but never faster than once a second.
pub fn ping_interval(timeout: Duration) -> Duration {
    (timeout / 2).max(Duration::from_secs(1))
}

/// Tells systemd the server is ready, keeps the watchdog fed while the runtime is responsive and
/// reports `STOPPING=1` when `shutdown` is cancelled.
#[cfg(target_os = "linux")]
pub fn start(shutdown: &CancellationToken) {
    use sd_notify::NotifyState;

    if let Err(error) = sd_notify::notify(&[NotifyState::Ready, NotifyState::Status("running")]) {
        tracing::warn!(%error, "cannot notify systemd");
    }
    let interval = sd_notify::watchdog_enabled().map(ping_interval);
    let shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut ticker = interval.map(tokio::time::interval);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = async {
                    match ticker.as_mut() {
                        Some(ticker) => ticker.tick().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let _ = sd_notify::notify(&[NotifyState::Watchdog]);
                }
            }
        }
        let _ = sd_notify::notify(&[NotifyState::Stopping, NotifyState::Status("stopping")]);
    });
}

/// No systemd on this platform.
#[cfg(not(target_os = "linux"))]
pub fn start(_shutdown: &CancellationToken) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pings_at_half_the_timeout() {
        assert_eq!(
            ping_interval(Duration::from_secs(30)),
            Duration::from_secs(15)
        );
    }

    #[test]
    fn never_pings_faster_than_once_a_second() {
        assert_eq!(
            ping_interval(Duration::from_millis(500)),
            Duration::from_secs(1)
        );
    }
}
