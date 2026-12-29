//! The one-line install commands of the Add host dialog: download the install script, check
//! its SHA-256, then run it as root or Administrator to install and enroll Woven.
//!
//! The script comes from this server ([`INSTALL_SH_PATH`], [`INSTALL_PS1_PATH`]) or from the
//! release of the server's own version on GitHub or GitLab. The hash is always the one of the
//! verified bundle, so without a verified bundle there is no command. No command contains the
//! enrollment token; the script asks for it.
//!
//! The commands are pasted into a root shell. Every value in them has to match a strict pattern
//! first (`Values::new`, [`ReleaseDownloads`]); one that does not means no command.

use gw_protocol::listener::{INSTALL_PS1_PATH, INSTALL_SH_PATH};
use gw_update::Version;
use serde::Serialize;
use utoipa::ToSchema;

use super::bundle::BundleStatus;
use super::update_source;

/// What `install.sh` is called in a release.
const INSTALL_SH: &str = "install.sh";
/// What `install.ps1` is called in a release.
const INSTALL_PS1: &str = "install.ps1";
/// The package releases are uploaded to on GitLab.
const PACKAGE: &str = "gameweaver";
/// curl flags for this server: its certificate is not trusted yet, so `-k`, which is
/// acceptable only because the hash is checked before the script runs.
const FROM_SERVER: &str = "-fsSk";
/// curl flags for a release host.
const FROM_RELEASE: &str = "-fsSL";

/// How to install Woven on a new host, per source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct HostInstall {
    /// The source to show first, from the setting `updates.woven_source`.
    pub default_source: InstallSource,
    /// Woven version the commands install, always the server's own.
    pub version: String,
    /// Install from this server.
    pub server: ServerInstall,
    /// Install from the public release of the same version.
    pub release: ReleaseInstall,
}

/// Where a new host gets Woven.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstallSource {
    /// The bundle of this server.
    Server,
    /// The release on GitHub or GitLab.
    Release,
}

impl InstallSource {
    /// The source named by a value of `updates.woven_source`.
    pub fn from_setting(value: &str) -> Self {
        if value == update_source::RELEASE {
            Self::Release
        } else {
            Self::Server
        }
    }
}

/// Install commands that download from this server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ServerInstall {
    /// Whether the commands can be used.
    pub status: ServerInstallStatus,
    /// The commands; null unless ready.
    #[schema(required = true)]
    pub commands: Option<OsCommands>,
}

/// State of the install from this server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerInstallStatus {
    /// The commands are there.
    Ready,
    /// The Woven bundle is still being verified after start-up; ask again shortly.
    Verifying,
    /// This server has no verified Woven bundle, or an address the commands cannot carry.
    Unavailable,
}

/// Install commands that download from a public release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReleaseInstall {
    /// Whether any of the commands can be used.
    pub status: ReleaseInstallStatus,
    /// Commands for the release on GitHub; null when there are none.
    #[schema(required = true)]
    pub github: Option<OsCommands>,
    /// Commands for the release on GitLab; null when there are none.
    #[schema(required = true)]
    pub gitlab: Option<OsCommands>,
}

/// State of the install from a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseInstallStatus {
    /// At least one release host has commands.
    Ready,
    /// No verified bundle, a development build or no built-in release address.
    Unavailable,
}

/// One command per operating system, ready to copy. Neither contains the enrollment token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct OsCommands {
    /// For a Linux shell; uses sudo.
    pub linux: String,
    /// For an elevated PowerShell on Windows.
    pub windows: String,
}

/// What the commands are built from.
#[derive(Debug, Clone, Copy)]
pub struct InstallInputs<'a> {
    /// The source shown first.
    pub default_source: InstallSource,
    /// The server's version.
    pub version: &'a Version,
    /// The bundle, whose script hashes the commands check.
    pub bundle: &'a BundleStatus,
    /// Where Woven reaches this server.
    pub server_url: &'a str,
    /// The CA fingerprint the script pins.
    pub ca_sha256: &'a str,
    /// Where releases are downloaded from.
    pub downloads: &'a ReleaseDownloads,
}

impl HostInstall {
    /// Build every command that can be built from `inputs`.
    pub fn new(inputs: InstallInputs<'_>) -> Self {
        let values = Values::new(&inputs);
        let commands = values.as_ref().map(Values::server);
        let status = match (&commands, inputs.bundle) {
            (Some(_), _) => ServerInstallStatus::Ready,
            (None, BundleStatus::Verifying) => ServerInstallStatus::Verifying,
            (None, _) => ServerInstallStatus::Unavailable,
        };
        let released = values
            .as_ref()
            .filter(|_| inputs.version.pre.is_empty() && inputs.version.build.is_empty());
        let github = released.and_then(|v| v.github(inputs.downloads.github.as_deref()?));
        let gitlab = released.and_then(|v| v.gitlab(inputs.downloads.gitlab.as_deref()?));
        Self {
            default_source: inputs.default_source,
            version: inputs.version.to_string(),
            server: ServerInstall { status, commands },
            release: ReleaseInstall {
                status: if github.is_some() || gitlab.is_some() {
                    ReleaseInstallStatus::Ready
                } else {
                    ReleaseInstallStatus::Unavailable
                },
                github,
                gitlab,
            },
        }
    }
}

/// The release hosts this build knows, derived from the update check addresses built into it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseDownloads {
    /// `https://github.com/<owner>/<name>/releases/download`.
    github: Option<String>,
    /// The generic package registry of the GitLab project, without the package name.
    gitlab: Option<String>,
}

impl ReleaseDownloads {
    /// The hosts of this build; none in a development build.
    pub fn built_in() -> Self {
        Self::from_manifest_urls(&[
            crate::updates::default_manifest_url(),
            crate::updates::fallback_manifest_url(),
        ])
    }

    /// The hosts named by update manifest addresses: the newest release on GitHub and the
    /// `gameweaver-latest` pointer on GitLab. Any other address is ignored.
    pub fn from_manifest_urls(urls: &[&str]) -> Self {
        Self {
            github: urls.iter().find_map(|url| github_base(url)),
            gitlab: urls.iter().find_map(|url| gitlab_base(url)),
        }
    }
}

/// `url` without these last path segments. They are compared one by one because a whole path here
/// would put an update check address into every binary, which release assembly refuses.
fn without_segments<'a>(url: &'a str, segments: &[&str]) -> Option<&'a str> {
    segments.iter().rev().try_fold(url, |rest, segment| {
        rest.strip_suffix(segment)?.strip_suffix('/')
    })
}

fn github_base(url: &str) -> Option<String> {
    let base = without_segments(url, &["latest", "download", "manifest-github.json"])?;
    let project = without_segments(base.strip_prefix("https://github.com/")?, &["releases"])?;
    (is_https_url(base) && project.split('/').count() == 2).then(|| format!("{base}/download"))
}

fn gitlab_base(url: &str) -> Option<String> {
    let base = without_segments(url, &["gameweaver-latest", "stable", "manifest.json"])?;
    (is_https_url(base) && base.ends_with("/packages/generic")).then(|| base.to_owned())
}

/// `https://<host>[:<port>]/<path>` made only of characters that mean nothing to sh or
/// PowerShell, without empty, `.` or `..` path segments.
fn is_https_url(url: &str) -> bool {
    let Some((authority, path)) = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    let (host, port) = authority.split_once(':').unwrap_or((authority, "443"));
    is_host(host)
        && is_port(port)
        && path.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// `https://<host>:<port>` with a DNS name or IPv4 address. An IPv6 address is not accepted
/// because `install.sh` takes none.
fn is_server_url(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(host, port)| is_host(host) && is_port(port))
}

fn is_host(host: &str) -> bool {
    host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn is_port(port: &str) -> bool {
    port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p != 0)
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The checked values every command shares.
struct Values<'a> {
    server_url: &'a str,
    ca_sha256: &'a str,
    sh_sha256: &'a str,
    ps1_sha256: &'a str,
    version: String,
}

/// Where one command downloads the script and which arguments the script gets.
struct Source {
    flags: &'static str,
    url: String,
    args: String,
}

impl<'a> Values<'a> {
    /// The values of `inputs`, when the bundle is verified, lists both scripts and every value
    /// has the expected form.
    fn new(inputs: &InstallInputs<'a>) -> Option<Self> {
        let scripts = &inputs.bundle.verified()?.scripts;
        let values = Self {
            server_url: inputs.server_url,
            ca_sha256: inputs.ca_sha256,
            sh_sha256: &scripts.sh.as_ref()?.sha256,
            ps1_sha256: &scripts.ps1.as_ref()?.sha256,
            version: inputs.version.to_string(),
        };
        (is_server_url(values.server_url)
            && [values.ca_sha256, values.sh_sha256, values.ps1_sha256]
                .into_iter()
                .all(is_sha256))
        .then_some(values)
    }

    fn server(&self) -> OsCommands {
        let url = self.server_url;
        OsCommands {
            linux: self.linux(&Source {
                flags: FROM_SERVER,
                url: format!("{url}{INSTALL_SH_PATH}"),
                args: format!("--server {url}"),
            }),
            windows: self.windows(&Source {
                flags: FROM_SERVER,
                url: format!("{url}{INSTALL_PS1_PATH}"),
                args: format!("-Server {url}"),
            }),
        }
    }

    fn github(&self, base: &str) -> Option<OsCommands> {
        self.release(&format!("{base}/v{}", self.version), "", "")
    }

    fn gitlab(&self, base: &str) -> Option<OsCommands> {
        self.release(
            &format!("{base}/{PACKAGE}/{}", self.version),
            &format!(" --registry-base {base}"),
            &format!(" -RegistryBase {base}"),
        )
    }

    fn release(&self, dir: &str, linux_args: &str, windows_args: &str) -> Option<OsCommands> {
        let url = self.server_url;
        is_https_url(dir).then(|| OsCommands {
            linux: self.linux(&Source {
                flags: FROM_RELEASE,
                url: format!("{dir}/{INSTALL_SH}"),
                args: format!("--enroll {url}{linux_args}"),
            }),
            windows: self.windows(&Source {
                flags: FROM_RELEASE,
                url: format!("{dir}/{INSTALL_PS1}"),
                args: format!("-Enroll {url}{windows_args}"),
            }),
        })
    }

    fn linux(&self, source: &Source) -> String {
        let Source { flags, url, args } = source;
        let (sha256, ca) = (self.sh_sha256, self.ca_sha256);
        format!(
            r#"d=$(mktemp -d) && curl {flags} {url} -o "$d/s" && echo "{sha256}  $d/s" | sha256sum -c --quiet - && sudo sh "$d/s" woven {args} --ca-sha256 {ca} --yes"#
        )
    }

    /// The script runs from a new folder under Program Files, because a file in the user's
    /// TEMP can be swapped between the hash check and the run by a program without
    /// administrator rights. Creating that folder fails in a window that is not elevated,
    /// before anything is downloaded.
    fn windows(&self, source: &Source) -> String {
        let Source { flags, url, args } = source;
        let (sha256, ca) = (self.ps1_sha256, self.ca_sha256);
        format!(
            r#"$d="$env:ProgramFiles\gw-$([guid]::NewGuid())"; mkdir $d -ErrorAction Stop | Out-Null; $f="$d\install.ps1"; curl.exe {flags} -o $f '{url}'; if ($LASTEXITCODE -ne 0) {{ Write-Error 'download failed' }} elseif ((Get-FileHash $f).Hash -ne '{sha256}') {{ Write-Error 'hash mismatch' }} else {{ powershell -NoProfile -ExecutionPolicy Bypass -File $f -Component woven {args} -CaSha256 {ca} -Yes }}; Remove-Item -Recurse -Force $d"#
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::*;
    use crate::woven::bundle::{InstallScript, InstallScripts, VerifiedBundle};

    const GITHUB: &str =
        "https://github.com/example/Project/releases/latest/download/manifest-github.json";
    const GITLAB: &str = "https://gitlab.example.test/api/v4/projects/7/packages/generic/gameweaver-latest/stable/manifest.json";
    const URL: &str = "https://gw.example.test:7443";

    fn bundle(scripts: InstallScripts) -> BundleStatus {
        BundleStatus::Verified(Arc::new(VerifiedBundle {
            version: Version::new(0, 3, 0),
            dir: std::path::PathBuf::new(),
            entries: BTreeMap::new(),
            scripts,
            manifest: Vec::new(),
            signature: Vec::new(),
            notes_url: None,
            verified_at: jiff::Timestamp::UNIX_EPOCH,
            signer: None,
            warnings: Vec::new(),
        }))
    }

    fn scripts() -> InstallScripts {
        let script = |digit: &str| {
            Some(InstallScript {
                sha256: digit.repeat(64),
                bytes: axum::body::Bytes::new(),
            })
        };
        InstallScripts {
            sh: script("a"),
            ps1: script("b"),
        }
    }

    fn install(version: &str, bundle: &BundleStatus, url: &str, manifests: &[&str]) -> HostInstall {
        HostInstall::new(InstallInputs {
            default_source: InstallSource::Server,
            version: &Version::parse(version).unwrap(),
            bundle,
            server_url: url,
            ca_sha256: &"c".repeat(64),
            downloads: &ReleaseDownloads::from_manifest_urls(manifests),
        })
    }

    #[test]
    fn six_commands_check_the_hash_before_they_run_the_script() {
        let install = install("0.3.0", &bundle(scripts()), URL, &[GITHUB, GITLAB]);
        let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let linux = |flags: &str, dl: &str, args: &str| {
            format!(
                r#"d=$(mktemp -d) && curl {flags} {dl} -o "$d/s" && echo "{a}  $d/s" | sha256sum -c --quiet - && sudo sh "$d/s" woven {args} --ca-sha256 {c} --yes"#
            )
        };
        let windows = |flags: &str, dl: &str, args: &str| {
            [
                r#"$d="$env:ProgramFiles\gw-$([guid]::NewGuid())"; mkdir $d -ErrorAction Stop | Out-Null; $f="$d\install.ps1"; "#,
                &format!("curl.exe {flags} -o $f '{dl}'; "),
                "if ($LASTEXITCODE -ne 0) { Write-Error 'download failed' } ",
                &format!("elseif ((Get-FileHash $f).Hash -ne '{b}') {{ Write-Error 'hash mismatch' }} "),
                &format!("else {{ powershell -NoProfile -ExecutionPolicy Bypass -File $f -Component woven {args} -CaSha256 {c} -Yes }}; "),
                "Remove-Item -Recurse -Force $d",
            ]
            .concat()
        };
        let github = "https://github.com/example/Project/releases/download/v0.3.0";
        let registry = "https://gitlab.example.test/api/v4/projects/7/packages/generic";
        let gitlab = format!("{registry}/gameweaver/0.3.0");
        assert_eq!(install.server.status, ServerInstallStatus::Ready);
        assert_eq!(
            install.server.commands,
            Some(OsCommands {
                linux: linux(
                    "-fsSk",
                    &format!("{URL}/woven/v1/install/script/install.sh"),
                    &format!("--server {URL}")
                ),
                windows: windows(
                    "-fsSk",
                    &format!("{URL}/woven/v1/install/script/install.ps1"),
                    &format!("-Server {URL}")
                ),
            })
        );
        assert_eq!(install.release.status, ReleaseInstallStatus::Ready);
        assert_eq!(
            install.release.github,
            Some(OsCommands {
                linux: linux(
                    "-fsSL",
                    &format!("{github}/install.sh"),
                    &format!("--enroll {URL}")
                ),
                windows: windows(
                    "-fsSL",
                    &format!("{github}/install.ps1"),
                    &format!("-Enroll {URL}")
                ),
            })
        );
        assert_eq!(
            install.release.gitlab,
            Some(OsCommands {
                linux: linux(
                    "-fsSL",
                    &format!("{gitlab}/install.sh"),
                    &format!("--enroll {URL} --registry-base {registry}")
                ),
                windows: windows(
                    "-fsSL",
                    &format!("{gitlab}/install.ps1"),
                    &format!("-Enroll {URL} -RegistryBase {registry}")
                ),
            })
        );
        assert_eq!(
            serde_json::to_value(&install).unwrap()["server"]["status"],
            "ready"
        );
    }

    #[test]
    fn no_verified_hash_means_no_command() {
        let missing = BundleStatus::Missing {
            reason: String::new(),
        };
        let invalid = BundleStatus::Invalid {
            reason: String::new(),
        };
        let without_ps1 = bundle(InstallScripts {
            ps1: None,
            ..scripts()
        });
        for (status, expected) in [
            (BundleStatus::Verifying, ServerInstallStatus::Verifying),
            (missing, ServerInstallStatus::Unavailable),
            (invalid, ServerInstallStatus::Unavailable),
            (without_ps1, ServerInstallStatus::Unavailable),
        ] {
            let install = install("0.3.0", &status, URL, &[GITHUB, GITLAB]);
            assert_eq!(install.server.status, expected);
            assert_eq!(install.server.commands, None);
            assert_eq!(install.release.status, ReleaseInstallStatus::Unavailable);
            assert_eq!(
                (install.release.github, install.release.gitlab),
                (None, None)
            );
        }
    }

    #[test]
    fn release_commands_need_a_released_version_and_a_known_address() {
        let verified = bundle(scripts());
        for (version, manifests) in [
            ("0.3.0", &[][..]),
            ("0.3.0", &["", ""][..]),
            ("0.3.0-dev.1a2b3c", &[GITHUB, GITLAB][..]),
            ("0.3.0+local", &[GITHUB, GITLAB][..]),
        ] {
            let install = install(version, &verified, URL, manifests);
            assert_eq!(
                install.server.status,
                ServerInstallStatus::Ready,
                "{version}"
            );
            assert_eq!(
                install.release.status,
                ReleaseInstallStatus::Unavailable,
                "{version} {manifests:?}"
            );
            assert_eq!(
                (install.release.github, install.release.gitlab),
                (None, None)
            );
        }
        let gitlab_only = install("0.3.0", &verified, URL, &[GITLAB, ""]);
        assert_eq!(gitlab_only.release.status, ReleaseInstallStatus::Ready);
        assert_eq!(gitlab_only.release.github, None);
        assert!(gitlab_only.release.gitlab.is_some());
    }

    #[test]
    fn hostile_server_addresses_never_reach_a_command() {
        let verified = bundle(scripts());
        for url in [
            "https://gw.test:7443; rm -rf /",
            "https://gw.test:7443' ; calc '",
            "https://gw.test:7443\" ; calc \"",
            "https://$(id):7443",
            "https://`id`:7443",
            "https://${HOME}:7443",
            "https://$env:TEMP:7443",
            "https://a|b:7443",
            "https://a&b:7443",
            "https://a>b:7443",
            "https://a*:7443",
            "https://a\nb:7443",
            "https://gw.test:7443\n",
            "https://a b:7443",
            "https://a\u{2019}b:7443",
            "https://-k:7443",
            "https://:7443",
            "https://user@gw.test:7443",
            "https://gw.test:7443/path",
            "https://gw.test:7443#x",
            "https://gw.test",
            "https://gw.test:",
            "https://gw.test:0",
            "https://gw.test:+1",
            "https://gw.test:65536",
            "http://gw.test:7443",
            "--config=/etc/shadow",
            "https://[2001:db8::1]:7443",
            "",
        ] {
            let install = install("0.3.0", &verified, url, &[GITHUB, GITLAB]);
            assert_eq!(install.server.commands, None, "{url:?}");
            assert_eq!(install.server.status, ServerInstallStatus::Unavailable);
            assert_eq!(
                (install.release.github, install.release.gitlab),
                (None, None),
                "{url:?}"
            );
        }
    }

    #[test]
    fn other_values_that_are_not_plain_give_no_command() {
        let version = Version::new(0, 3, 0);
        let downloads = ReleaseDownloads::from_manifest_urls(&[GITHUB, GITLAB]);
        let upper = "C".repeat(64);
        let quoted = format!("{}'", "c".repeat(63));
        for ca in ["", "c", upper.as_str(), quoted.as_str()] {
            let install = HostInstall::new(InstallInputs {
                default_source: InstallSource::Release,
                version: &version,
                bundle: &bundle(scripts()),
                server_url: URL,
                ca_sha256: ca,
                downloads: &downloads,
            });
            assert_eq!(install.server.commands, None, "{ca}");
            assert_eq!(install.release.github, None, "{ca}");
            assert_eq!(install.default_source, InstallSource::Release);
        }
    }

    #[test]
    fn only_the_known_release_addresses_become_download_bases() {
        let gitlab = |base: &str| format!("{base}/gameweaver-latest/stable/manifest.json");
        let github = |base: &str| format!("{base}/releases/latest/download/manifest-github.json");
        for url in [
            github("https://github.com/owner"),
            github("https://github.com/owner/name/more"),
            github("https://github.com/owner/.."),
            github("https://github.com/own;er/name"),
            github("https://github.com/$(id)/name"),
            github("https://github.com.example.test/owner/name"),
            github("http://github.com/owner/name"),
            gitlab("https://gitlab.example.test/api/v4/projects/7"),
            gitlab("https://user@gitlab.example.test/api/v4/projects/7/packages/generic"),
            gitlab("https://gitlab.example.test/api/../projects/7/packages/generic"),
            gitlab("https://gitlab.example.test/a'b/packages/generic"),
            gitlab("https://gitlab.example.test//packages/generic"),
            gitlab("http://gitlab.example.test/api/v4/projects/7/packages/generic"),
            GITLAB.replace("gameweaver-latest", "gameweaver-dryrun-latest"),
            "https://updates.example.test/manifest.json".to_owned(),
        ] {
            assert_eq!(
                ReleaseDownloads::from_manifest_urls(&[&url]),
                ReleaseDownloads::default(),
                "{url}"
            );
        }
        // The order does not matter, and a port is allowed.
        assert_eq!(
            ReleaseDownloads::from_manifest_urls(&[GITLAB, GITHUB]),
            ReleaseDownloads::from_manifest_urls(&[GITHUB, GITLAB])
        );
        let with_port = gitlab("https://gitlab.example.test:8443/api/packages/generic");
        assert_ne!(
            ReleaseDownloads::from_manifest_urls(&[&with_port]),
            ReleaseDownloads::default()
        );
    }
}
