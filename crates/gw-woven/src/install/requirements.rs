//! What the host must provide before a game is installed: an accepted license and, for games
//! that need it, a new enough Java or .NET.
//!
//! The Java binary is the one the operator configured under `[runtime.interpreters]`; it is
//! run with `-version` only, with no shell, a closed stdin and a timeout.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_gamedef::{Definition, Interpreter, Os};

use super::{InstallError, ManualPlan};

/// How long `java -version` may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Reads the major version of a Java binary.
pub trait JavaProbe: Send + Sync + 'static {
    /// The major version `java` reports (8 for `1.8.0_x`, 25 for `25.0.1`).
    fn major<'a>(&'a self, java: &'a Path) -> BoxFuture<'a, Result<u16, InstallError>>;
}

/// Runs `java -version`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommandJavaProbe;

impl JavaProbe for CommandJavaProbe {
    fn major<'a>(&'a self, java: &'a Path) -> BoxFuture<'a, Result<u16, InstallError>> {
        Box::pin(async move {
            let mut command = tokio::process::Command::new(java);
            command
                .arg("-version")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            #[cfg(windows)]
            command.creation_flags(0x0800_0000);
            let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
                .await
                .map_err(|_| InstallError::JavaUnreadable("`java -version` timed out".into()))?
                .map_err(|e| InstallError::JavaUnreadable(e.to_string()))?;
            // Java prints the version banner on stderr; some builds use stdout.
            let text = String::from_utf8_lossy(&output.stderr);
            parse_java_major(&text).ok_or_else(|| {
                InstallError::JavaUnreadable("the output has no version number".into())
            })
        })
    }
}

/// The major version in the output of `java -version`: the first quoted version number, where
/// `1.x` means `x` and anything else means its first number.
pub fn parse_java_major(output: &str) -> Option<u16> {
    let quoted = output.lines().find_map(|line| {
        let start = line.find("version \"")? + "version \"".len();
        let rest = line.get(start..)?;
        rest.split('"').next()
    })?;
    let mut numbers = quoted
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty());
    let first: u16 = numbers.next()?.parse().ok()?;
    if first == 1 {
        numbers.next()?.parse().ok()
    } else {
        Some(first)
    }
}

/// Refuses an install whose license terms were not accepted.
pub fn check_acceptance(plan: &ManualPlan) -> Result<(), InstallError> {
    if !plan.requires_acceptance {
        return Ok(());
    }
    match &plan.acceptance {
        Some(acceptance) => {
            tracing::info!(
                server = %plan.server_id,
                accepted_by = %acceptance.by,
                accepted_at = %acceptance.at,
                "installing a game whose license terms were accepted"
            );
            Ok(())
        }
        None => Err(InstallError::AcceptanceRequired),
    }
}

/// Checks the definition's Java requirement against the configured interpreter.
pub async fn check_java(
    definition: &Definition,
    java: Option<&PathBuf>,
    probe: &dyn JavaProbe,
) -> Result<(), InstallError> {
    let Some(required) = definition.requires.and_then(|r| r.java_min_major) else {
        return Ok(());
    };
    let Some(java) = java else {
        return Err(InstallError::JavaMissing {
            required,
            detail: "set `java` under [runtime.interpreters] in woven.toml".to_owned(),
        });
    };
    if !java.is_file() {
        return Err(InstallError::JavaMissing {
            required,
            detail: "the file named by [runtime.interpreters] java does not exist".to_owned(),
        });
    }
    let found = probe.major(java).await?;
    if found < required {
        return Err(InstallError::JavaTooOld { required, found });
    }
    Ok(())
}

/// Checks that the configured `dotnet` exists when a launch step of this host runs on it. Which
/// runtime versions are installed is left to `dotnet`, which names a missing one at the start.
pub fn check_dotnet(definition: &Definition, dotnet: Option<&Path>) -> Result<(), InstallError> {
    let needed = definition.launch.iter().any(|step| {
        step.interpreter == Some(Interpreter::Dotnet)
            && step.os.is_none_or(|os| os == Os::current())
    });
    if needed && !dotnet.is_some_and(Path::is_file) {
        return Err(InstallError::DotnetMissing);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_java_major;

    #[test]
    fn java_banners_parse_to_a_major_version() {
        for (banner, major) in [
            ("openjdk version \"25.0.1\" 2026-10-21\nOpenJDK Runtime", 25),
            ("openjdk version \"21\" 2023-09-19", 21),
            ("java version \"1.8.0_402\"\nJava(TM) SE Runtime", 8),
            (
                "Picked up JAVA_TOOL_OPTIONS: -Xmx1g\nopenjdk version \"17.0.9\"",
                17,
            ),
        ] {
            assert_eq!(parse_java_major(banner), Some(major), "{banner}");
        }
        assert_eq!(parse_java_major("command not found"), None);
        assert_eq!(parse_java_major("version \"abc\""), None);
    }
}
