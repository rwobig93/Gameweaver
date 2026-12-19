//! Readiness: a started server is ready once any of its definition's checks passes (a port is
//! listening, the query probe answers, or a console line matches a pattern). A server not
//! ready within the stall timeout is reported stalled and left running.
//!
//! Waiting uses `tokio::time`, so tests drive it with a paused clock.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gw_gamedef::validate::MAX_REGEX_NFA_BYTES;
use gw_gamedef::{PortProtocol, QuerySpec};
use regex_automata::meta::Regex;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::probe::QueryProbe;

/// How often port and query checks run while starting.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// A compiled console readiness pattern.
#[derive(Clone)]
pub struct LogPattern(Arc<Regex>);

impl LogPattern {
    /// Compiles `pattern` with the same size limit the definition validator applies.
    pub fn new(pattern: &str) -> Result<Self, String> {
        Regex::builder()
            .configure(Regex::config().nfa_size_limit(Some(MAX_REGEX_NFA_BYTES)))
            .build(pattern)
            .map(|regex| Self(Arc::new(regex)))
            .map_err(|e| format!("readiness pattern: {e}"))
    }

    /// Whether `line` matches.
    pub fn is_match(&self, line: &str) -> bool {
        self.0.is_match(line)
    }
}

impl fmt::Debug for LogPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LogPattern")
    }
}

/// One evaluable readiness check.
#[derive(Debug, Clone)]
pub enum ReadyCheck {
    /// The port is listening (TCP) or bound (UDP) on this host.
    Port {
        /// Port number.
        port: u16,
        /// Transport.
        protocol: PortProtocol,
    },
    /// The query probe answers.
    Query {
        /// Query protocol.
        spec: QuerySpec,
        /// Query port.
        port: u16,
    },
    /// A console line matches.
    Log(LogPattern),
}

/// How one launch decides readiness.
#[derive(Debug, Clone, Default)]
pub struct ReadinessPlan {
    /// Checks that can be evaluated; any one passing means ready.
    pub checks: Vec<ReadyCheck>,
    /// Checks of the definition that cannot be evaluated (a port without a number), for the
    /// log.
    pub unevaluable: Vec<String>,
    /// Time after start without readiness before the server is reported stalled.
    pub stall: Duration,
}

impl ReadinessPlan {
    /// Whether the server is ready as soon as it runs: no check, or none that can be
    /// evaluated.
    pub fn immediate(&self) -> bool {
        self.checks.is_empty()
    }

    /// The console patterns of the plan.
    pub fn log_patterns(&self) -> Vec<LogPattern> {
        self.checks
            .iter()
            .filter_map(|c| match c {
                ReadyCheck::Log(pattern) => Some(pattern.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Set when a console line matched one of the launch's patterns.
#[derive(Debug, Default)]
pub struct ReadySignal {
    matched: AtomicBool,
    notify: Notify,
}

impl ReadySignal {
    /// Marks the console check as passed.
    pub fn set(&self) {
        if !self.matched.swap(true, Ordering::SeqCst) {
            self.notify.notify_one();
        }
    }

    /// Whether the console check passed.
    pub fn is_set(&self) -> bool {
        self.matched.load(Ordering::SeqCst)
    }
}

/// Whether a port is in use on this host.
pub trait PortProbe: fmt::Debug + Send + Sync + 'static {
    /// Whether something listens on (TCP) or is bound to (UDP) `port`.
    fn listening(&self, port: u16, protocol: PortProtocol) -> bool;
}

/// Reads the host's socket tables: `/proc/net/{tcp,tcp6,udp,udp6}` on Linux,
/// `GetExtendedTcpTable`/`GetExtendedUdpTable` on Windows.
#[derive(Debug, Default, Clone, Copy)]
pub struct SocketTable;

impl PortProbe for SocketTable {
    fn listening(&self, port: u16, protocol: PortProtocol) -> bool {
        let tcp = || tcp_listening(port);
        let udp = || udp_bound(port);
        match protocol {
            PortProtocol::Tcp => tcp(),
            PortProtocol::Udp => udp(),
            PortProtocol::Both => tcp() || udp(),
        }
    }
}

#[cfg(unix)]
fn tcp_listening(port: u16) -> bool {
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .any(|text| proc_net_has_port(&text, port, Some("0A")))
}

#[cfg(unix)]
fn udp_bound(port: u16) -> bool {
    ["/proc/net/udp", "/proc/net/udp6"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .any(|text| proc_net_has_port(&text, port, None))
}

#[cfg(windows)]
fn tcp_listening(port: u16) -> bool {
    super::net_windows_ffi::tcp_listening_ports().is_ok_and(|ports| ports.contains(&port))
}

#[cfg(windows)]
fn udp_bound(port: u16) -> bool {
    super::net_windows_ffi::udp_bound_ports().is_ok_and(|ports| ports.contains(&port))
}

/// Whether a `/proc/net/{tcp,udp}[6]` table has a socket on local `port`, in `state` (two
/// hex digits, `0A` is listen) when given.
pub fn proc_net_has_port(text: &str, port: u16, state: Option<&str>) -> bool {
    text.lines().skip(1).any(|line| {
        let mut fields = line.split_whitespace();
        let (Some(_), Some(local), Some(_), Some(st)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return false;
        };
        let local_port = local
            .rsplit_once(':')
            .and_then(|(_, hex)| u16::from_str_radix(hex, 16).ok());
        local_port == Some(port) && state.is_none_or(|s| st.eq_ignore_ascii_case(s))
    })
}

/// Evaluates one launch's plan.
#[derive(Debug, Clone)]
pub struct ReadinessWatch {
    plan: ReadinessPlan,
    signal: Arc<ReadySignal>,
    ports: Arc<dyn PortProbe>,
    interval: Duration,
}

impl ReadinessWatch {
    /// A watch over `plan`; `signal` is set by the console sink.
    pub fn new(plan: ReadinessPlan, signal: Arc<ReadySignal>, ports: Arc<dyn PortProbe>) -> Self {
        Self {
            plan,
            signal,
            ports,
            interval: CHECK_INTERVAL,
        }
    }

    /// The stall timeout of the plan.
    pub const fn stall(&self) -> Duration {
        self.plan.stall
    }

    /// Whether any check passes now.
    pub async fn check_once(&self) -> bool {
        if self.plan.immediate() || self.signal.is_set() {
            return true;
        }
        for check in &self.plan.checks {
            let passed = match check {
                ReadyCheck::Port { port, protocol } => self.ports.listening(*port, *protocol),
                ReadyCheck::Query { spec, port } => {
                    QueryProbe::new(spec, *port).run().await.is_ready()
                }
                ReadyCheck::Log(_) => false,
            };
            if passed {
                return true;
            }
        }
        false
    }

    /// Waits until a check passes (`true`) or `until` is reached (`false`).
    pub async fn wait(&self, until: Option<Instant>) -> bool {
        loop {
            if self.check_once().await {
                return true;
            }
            let deadline = until.map_or_else(
                || Instant::now() + self.interval,
                |until| until.min(Instant::now() + self.interval),
            );
            tokio::select! {
                () = self.signal.notify.notified() => {}
                () = tokio::time::sleep_until(deadline) => {}
            }
            if until.is_some_and(|until| Instant::now() >= until) {
                return self.check_once().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::HashSet;
    use std::sync::Mutex;

    use super::*;

    #[derive(Debug, Default)]
    struct Ports(Mutex<HashSet<u16>>);

    impl PortProbe for Ports {
        fn listening(&self, port: u16, _protocol: PortProtocol) -> bool {
            self.0.lock().unwrap().contains(&port)
        }
    }

    fn plan(checks: Vec<ReadyCheck>) -> ReadinessPlan {
        ReadinessPlan {
            checks,
            unevaluable: Vec::new(),
            stall: Duration::from_mins(15),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_listening_port_makes_the_server_ready() {
        let ports = Arc::new(Ports::default());
        let watch = ReadinessWatch::new(
            plan(vec![ReadyCheck::Port {
                port: 27015,
                protocol: PortProtocol::Udp,
            }]),
            Arc::default(),
            Arc::clone(&ports) as Arc<dyn PortProbe>,
        );
        let start = Instant::now();
        let opener = {
            let ports = Arc::clone(&ports);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(30)).await;
                ports.0.lock().unwrap().insert(27015);
            })
        };
        assert!(watch.wait(Some(start + Duration::from_mins(15))).await);
        assert!(start.elapsed() >= Duration::from_secs(30));
        assert!(start.elapsed() <= Duration::from_secs(32));
        opener.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_console_match_makes_the_server_ready_at_once() {
        let pattern = LogPattern::new(r"^Done \(\d+\.\d+s\)").unwrap();
        assert!(pattern.is_match("Done (3.21s)! For help, type \"help\""));
        assert!(!pattern.is_match("Loading Done (3.21s)"));
        let signal = Arc::new(ReadySignal::default());
        let watch = ReadinessWatch::new(
            plan(vec![ReadyCheck::Log(pattern)]),
            Arc::clone(&signal),
            Arc::new(Ports::default()),
        );
        let start = Instant::now();
        let setter = {
            let signal = Arc::clone(&signal);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                signal.set();
            })
        };
        assert!(watch.wait(None).await);
        assert_eq!(start.elapsed(), Duration::from_millis(1500));
        setter.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_stall_deadline_ends_the_wait_without_readiness() {
        let watch = ReadinessWatch::new(
            plan(vec![ReadyCheck::Port {
                port: 1,
                protocol: PortProtocol::Tcp,
            }]),
            Arc::default(),
            Arc::new(Ports::default()),
        );
        let start = Instant::now();
        assert!(!watch.wait(Some(start + watch.stall())).await);
        assert_eq!(start.elapsed(), Duration::from_mins(15));
    }

    #[tokio::test]
    async fn no_checks_means_ready_at_once() {
        let watch = ReadinessWatch::new(plan(Vec::new()), Arc::default(), Arc::new(SocketTable));
        assert!(watch.check_once().await);
    }

    #[test]
    fn proc_net_tables_are_read_by_port_and_state() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 00000000:6987 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1 0000000000000000 100 0 0 10 0\n   1: 0100007F:1F90 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000        0 2 1 0000000000000000 20 4 30 10 -1\n";
        assert!(proc_net_has_port(text, 27015, Some("0A")));
        assert!(!proc_net_has_port(text, 8080, Some("0A")));
        assert!(proc_net_has_port(text, 8080, None));
        assert!(!proc_net_has_port("garbage\nnot a table", 1, None));
    }

    #[test]
    fn oversized_patterns_are_refused() {
        assert!(LogPattern::new(r"\w{1000}{1000}").is_err());
    }
}
