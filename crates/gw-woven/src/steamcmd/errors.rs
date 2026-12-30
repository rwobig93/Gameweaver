//! Stable error codes of `SteamCMD` runs and the output patterns that map to them.
//!
//! `SteamCMD` often exits with code 0 after a failed update, so the output decides first and
//! the exit code only when the output names no error.

use crate::exec::{CommandError, codes};

/// Why a Steam install, update or validation failed. Every variant has a stable
/// [`code`](Self::code); messages never hold credentials or codes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SteamError {
    /// Not enough free disk space (pre-flight, or `SteamCMD` state `0x202`).
    #[error("not enough disk space: {0}")]
    DiskFull(String),
    /// The update stopped part-way (state `0x602`, a timeout or a lost connection); retried.
    #[error("the Steam update was interrupted: {0}")]
    UpdateInterrupted(String),
    /// Any other failed update state or install error.
    #[error("the Steam update failed: {0}")]
    UpdateFailed(String),
    /// Wrong account name or password, or the login was denied.
    #[error("the Steam login failed: {0}")]
    LoginFailed(String),
    /// Steam refuses logins for a while after too many attempts.
    #[error("Steam is rate limiting logins; wait before trying again")]
    RateLimited,
    /// The account does not own the app.
    #[error("the Steam account does not own app {0} (no subscription)")]
    NoSubscription(u32),
    /// The Steam Guard code was wrong or expired.
    #[error("the Steam Guard code was not accepted")]
    GuardInvalid,
    /// Nobody sent a Steam Guard code in time.
    #[error("no Steam Guard code arrived within {0} seconds")]
    GuardTimeout(u64),
    /// The host lacks the 32-bit libraries `SteamCMD` needs (Linux).
    #[error("SteamCMD cannot run on this host: {0}")]
    MissingLibraries(String),
    /// `SteamCMD` could not read its runscript and fell back to its interactive prompt.
    #[error("SteamCMD did not run its script: {0}")]
    ScriptFailed(String),
    /// `SteamCMD` exited with an error and its output named no known cause.
    #[error("SteamCMD exited with {0}")]
    Exited(String),
    /// Downloading or unpacking `SteamCMD` failed.
    #[error("SteamCMD could not be installed: {0}")]
    Bootstrap(String),
    /// A link appeared in the install directory while `SteamCMD` ran; it was removed.
    #[error("a link appeared in the install directory during the update: {0}")]
    LinkPlanted(String),
    /// The install finished but no app manifest names a build.
    #[error("the app manifest is missing or names no build: {0}")]
    ManifestMissing(String),
    /// `SteamCMD` could not download a Workshop item (any cause but the two below).
    #[error("the workshop item could not be downloaded: {0}")]
    WorkshopDownloadFailed(String),
    /// The Workshop item is visible only to accounts that own it or its game.
    #[error("the workshop item needs a Steam account that owns it: {0}")]
    WorkshopNeedsAccount(String),
    /// The server did not hand out the command's Steam source.
    #[error("the Steam source of this command is not available: {0}")]
    SourceUnavailable(String),
    /// The server's owner no longer owns the selected Steam account.
    #[error("the server's owner does not own the selected Steam account")]
    AccountForbidden,
    /// `SteamCMD` cannot run as its account on this host.
    #[error("SteamCMD cannot run as its account: {0}")]
    Unavailable(String),
    /// The server runs and could not start again on its own.
    #[error("{0}")]
    FirstStartNeeded(String),
    /// The server could not be stopped first.
    #[error("{0}")]
    Runtime(String),
    /// Local I/O or state failed.
    #[error("{0}")]
    Io(String),
    /// The command was canceled.
    #[error("the command was canceled")]
    Canceled,
}

impl SteamError {
    /// Stable machine-readable code for the command result.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::DiskFull(_) => "disk_full",
            Self::UpdateInterrupted(_) => "steam_update_interrupted",
            Self::UpdateFailed(_) => "steam_update_failed",
            Self::LoginFailed(_) => "steam_login_failed",
            Self::RateLimited => "steam_rate_limited",
            Self::NoSubscription(_) => "steam_no_subscription",
            Self::GuardInvalid => "steam_guard_invalid",
            Self::GuardTimeout(_) => "steam_guard_timeout",
            Self::MissingLibraries(_) => "steamcmd_missing_libraries",
            Self::ScriptFailed(_) => "steamcmd_script_failed",
            Self::Exited(_) => "steamcmd_failed",
            Self::Bootstrap(_) => "steamcmd_bootstrap_failed",
            Self::LinkPlanted(_) => "steam_link_planted",
            Self::ManifestMissing(_) => "steam_manifest_missing",
            Self::WorkshopDownloadFailed(_) => "workshop_download_failed",
            Self::WorkshopNeedsAccount(_) => "workshop_needs_account",
            Self::SourceUnavailable(_) => "steam_source_unavailable",
            Self::AccountForbidden => gw_protocol::steam::STEAM_ACCOUNT_FORBIDDEN,
            Self::Unavailable(_) => "steamcmd_unavailable",
            Self::FirstStartNeeded(_) => codes::FIRST_START_NEEDED,
            Self::Runtime(_) => codes::RUNTIME_FAILED,
            Self::Io(_) => "io",
            Self::Canceled => codes::CANCELED,
        }
    }

    /// Whether an automatic retry may help.
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::UpdateInterrupted(_))
    }
}

impl From<SteamError> for CommandError {
    fn from(error: SteamError) -> Self {
        if error == SteamError::Canceled {
            return Self::canceled();
        }
        Self::new(error.code(), error.to_string())
    }
}

/// An `Update state (0x..) <phase>, progress: <pct>` line.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateProgress {
    /// The phase, such as `downloading` or `verifying install`.
    pub phase: String,
    /// Percent done, 0 to 100.
    pub percent: u8,
}

/// What one line of `SteamCMD` output means.
#[derive(Debug, Clone, PartialEq)]
pub enum LineEvent {
    /// Progress of the update.
    Progress(UpdateProgress),
    /// The app is installed and up to date.
    Success,
    /// A failure the run ends with.
    Error(SteamError),
    /// The Steam mobile app asks for a confirmation (no code to type).
    ConfirmInApp,
    /// Nothing of interest.
    Other,
}

// `Error! App '<id>' state is 0x<hex> after update job.`
fn update_state(line: &str) -> Option<u32> {
    let rest = line.split(" state is 0x").nth(1)?;
    let hex: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
    u32::from_str_radix(&hex, 16).ok()
}

/// Classifies one line of output (without its line break). `app_id` names the app for
/// messages.
pub fn classify_line(line: &str, app_id: u32) -> LineEvent {
    let line = line.trim();
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("success!") && lower.contains("fully installed") {
        return LineEvent::Success;
    }
    if let Some(progress) = parse_progress(line) {
        return LineEvent::Progress(progress);
    }
    if lower.starts_with("error! download item") {
        // `ERROR! Download item <id> failed (<reason>).`
        if lower.contains("access denied")
            || lower.contains("no subscription")
            || lower.contains("not logged in")
        {
            return LineEvent::Error(SteamError::WorkshopNeedsAccount(clip(line)));
        }
        if lower.contains("timeout")
            || lower.contains("timed out")
            || lower.contains("no connection")
        {
            return LineEvent::Error(SteamError::UpdateInterrupted(clip(line)));
        }
        if lower.contains("disk write failure") || lower.contains("disk space") {
            return LineEvent::Error(SteamError::DiskFull(clip(line)));
        }
        return LineEvent::Error(SteamError::WorkshopDownloadFailed(clip(line)));
    }
    if lower.contains("rate limit exceeded") || lower.contains("ratelimitexceeded") {
        return LineEvent::Error(SteamError::RateLimited);
    }
    if lower.contains("two-factor code mismatch")
        || lower.contains("twofactorcodemismatch")
        || lower.contains("invalid login auth code")
        || lower.contains("invalidloginauthcode")
        || lower.contains("account logon denied")
    {
        return LineEvent::Error(SteamError::GuardInvalid);
    }
    if lower.contains("invalid password")
        || lower.contains("invalidpassword")
        || lower.contains("login failure")
        || lower.contains("failed login with result code")
    {
        return LineEvent::Error(SteamError::LoginFailed(clip(line)));
    }
    if lower.contains("no subscription") {
        return LineEvent::Error(SteamError::NoSubscription(app_id));
    }
    if lower.contains("not enough disk space") || lower.contains("disk space is low") {
        return LineEvent::Error(SteamError::DiskFull(clip(line)));
    }
    if lower.contains("failed to load script file") {
        return LineEvent::Error(SteamError::ScriptFailed(clip(line)));
    }
    if lower.contains("error while loading shared libraries")
        || lower.contains("cannot execute: required file not found")
        || (lower.contains("linux32/steamcmd") && lower.contains("no such file or directory"))
    {
        return LineEvent::Error(SteamError::MissingLibraries(missing_libraries_hint(line)));
    }
    if lower.contains("confirm the login in the steam mobile app") {
        return LineEvent::ConfirmInApp;
    }
    if let Some(state) = update_state(&lower) {
        let message = format!("app {app_id} ended in state 0x{state:x}");
        return LineEvent::Error(match state {
            0x202 => SteamError::DiskFull(message),
            0x602 | 0x6 | 0x2 => SteamError::UpdateInterrupted(message),
            _ => SteamError::UpdateFailed(message),
        });
    }
    if lower.starts_with("error!") {
        if lower.contains("disk write failure") || lower.contains("disk space") {
            return LineEvent::Error(SteamError::DiskFull(clip(line)));
        }
        if lower.contains("timeout")
            || lower.contains("timed out")
            || lower.contains("no connection")
        {
            return LineEvent::Error(SteamError::UpdateInterrupted(clip(line)));
        }
        return LineEvent::Error(SteamError::UpdateFailed(clip(line)));
    }
    LineEvent::Other
}

/// Parses `Update state (0x61) downloading, progress: 12.34 (123 / 1000)`.
pub fn parse_progress(line: &str) -> Option<UpdateProgress> {
    // `SteamCMD` often prints a state line right after other text without a line break.
    const MARK: &str = "Update state (";
    let rest = &line[line.find(MARK)? + MARK.len()..];
    let (_, rest) = rest.split_once(')')?;
    let (phase, rest) = rest.split_once(", progress:")?;
    let number: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let value: f64 = number.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    // Clamped to 0..=100 first, so the cast cannot truncate or wrap.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let percent = value.clamp(0.0, 100.0).floor() as u8;
    Some(UpdateProgress {
        phase: phase.trim().to_owned(),
        percent,
    })
}

/// Whether the unfinished last output line is a Steam Guard code prompt.
pub fn is_guard_prompt(partial: &str) -> bool {
    let lower = partial.trim_end().to_ascii_lowercase();
    lower.ends_with("steam guard code:")
        || lower.ends_with("two-factor code:")
        || lower.ends_with("two factor code:")
}

/// Whether the unfinished last output line is `SteamCMD`'s interactive prompt, which means it
/// is waiting for commands that will never come.
pub fn is_interactive_prompt(partial: &str) -> bool {
    partial.trim_end().ends_with("Steam>")
}

/// The 32-bit library hint for a missing-libraries failure.
pub fn missing_libraries_hint(line: &str) -> String {
    format!(
        "{}; install the 32-bit runtime (Debian and Ubuntu: lib32gcc-s1; Fedora: glibc.i686 libstdc++.i686; Arch: lib32-gcc-libs). Enterprise Linux 10 ships no 32-bit packages and cannot run SteamCMD",
        clip(line)
    )
}

fn clip(line: &str) -> String {
    line.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_map_to_stable_codes() {
        let code = |line: &str| match classify_line(line, 896_660) {
            LineEvent::Error(e) => e.code(),
            other => panic!("{line}: {other:?}"),
        };
        assert_eq!(
            code("Error! App '896660' state is 0x202 after update job."),
            "disk_full"
        );
        assert_eq!(
            code("Error! App '896660' state is 0x602 after update job."),
            "steam_update_interrupted"
        );
        assert_eq!(
            code("Error! App '896660' state is 0x10E after update job."),
            "steam_update_failed"
        );
        assert_eq!(
            code("ERROR! Failed to install app '896660' (No subscription)"),
            "steam_no_subscription"
        );
        assert_eq!(
            code("Logging in user 'builder' to Steam Public...FAILED (Invalid Password)"),
            "steam_login_failed"
        );
        assert_eq!(
            code("Logging in user 'builder' to Steam Public...FAILED (Rate Limit Exceeded)"),
            "steam_rate_limited"
        );
        assert_eq!(
            code("FAILED (Two-factor code mismatch)"),
            "steam_guard_invalid"
        );
        assert_eq!(
            code("FAILED (Invalid Login Auth Code)"),
            "steam_guard_invalid"
        );
        assert_eq!(
            code("ERROR! Download item 450814997 failed (Failure)."),
            "workshop_download_failed"
        );
        assert_eq!(
            code("ERROR! Download item 450814997 failed (Access Denied)."),
            "workshop_needs_account"
        );
        assert_eq!(
            code("ERROR! Download item 450814997 failed (No subscription)."),
            "workshop_needs_account"
        );
        assert_eq!(
            code("ERROR! Download item 450814997 failed (Timeout)."),
            "steam_update_interrupted"
        );
        assert_eq!(code("FAILED (Account Logon Denied)"), "steam_guard_invalid");
        assert_eq!(
            code("Failed to load script file '/var/lib/gameweaver-steam/runscripts/x.txt'"),
            "steamcmd_script_failed"
        );
        assert_eq!(
            code(
                "linux32/steamcmd: error while loading shared libraries: libgcc_s.so.1: cannot open shared object file"
            ),
            "steamcmd_missing_libraries"
        );
        assert_eq!(
            code("ERROR! Failed to install app '896660' (Disk write failure)"),
            "disk_full"
        );
        assert!(SteamError::UpdateInterrupted(String::new()).is_transient());
        assert!(!SteamError::RateLimited.is_transient());
    }

    #[test]
    fn progress_lines_parse_and_clamp() {
        assert_eq!(
            parse_progress("Update state (0x61) downloading, progress: 12.34 (1234 / 10000)"),
            Some(UpdateProgress {
                phase: "downloading".to_owned(),
                percent: 12,
            })
        );
        assert_eq!(
            parse_progress(" Update state (0x5) verifying install, progress: 100.00 (1 / 1)"),
            Some(UpdateProgress {
                phase: "verifying install".to_owned(),
                percent: 100,
            })
        );
        assert_eq!(
            parse_progress("Update state (0x11) preallocating, progress: 999.0 (1 / 1)")
                .map(|p| p.percent),
            Some(100)
        );
        assert_eq!(
            parse_progress(
                "[----] Verifying installation... Update state (0x3) reconfiguring, progress: 0.00 (0 / 0)"
            )
            .map(|p| p.phase),
            Some("reconfiguring".to_owned())
        );
        assert_eq!(parse_progress("Update state (0x61) downloading"), None);
        assert_eq!(parse_progress("progress: 50"), None);
        assert_eq!(
            classify_line("Success! App '896660' fully installed.", 896_660),
            LineEvent::Success
        );
    }

    #[test]
    fn prompts_are_recognized_without_a_line_break() {
        assert!(is_guard_prompt("Two-factor code:"));
        assert!(is_guard_prompt("Steam Guard code: "));
        assert!(!is_guard_prompt("Logging in user 'x'"));
        assert!(is_interactive_prompt("\nSteam>"));
        assert!(!is_interactive_prompt("Steam> quit now"));
    }

    #[test]
    fn canceled_becomes_a_canceled_result() {
        assert_eq!(
            CommandError::from(SteamError::Canceled),
            CommandError::canceled()
        );
        let failed = CommandError::from(SteamError::NoSubscription(10));
        assert_eq!(failed.code, "steam_no_subscription");
        assert!(failed.message.contains("10"));
    }
}
