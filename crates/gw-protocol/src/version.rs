//! Protocol version constants and negotiation.
//!
//! The server accepts Woven instances that speak a protocol from [`MIN_PROTOCOL_VERSION`] to
//! [`PROTOCOL_VERSION`]. From 1.0.0 that is the current protocol and the one before it (N-1),
//! so a fleet can be updated server first; before 1.0.0 a breaking change raises both. The
//! server always replies with the highest version both sides support; a Woven that supports
//! none is rejected.

use crate::envelope::{Reject, RejectReason};

/// Protocol version this build speaks.
pub const PROTOCOL_VERSION: u16 = 2;
/// Oldest protocol version this build still accepts.
pub const MIN_PROTOCOL_VERSION: u16 = 2;
/// First Woven release that speaks [`MIN_PROTOCOL_VERSION`], named in the `UpdateRequired`
/// rejection of an older protocol. A build between releases may carry a lower version, so the
/// protocol decides and not the release.
pub const MIN_PROTOCOL_RELEASE: &str = "0.2.0";
/// Oldest Woven release the server accepts, reported in `UpdateRequired` rejections.
pub const MIN_WOVEN_VERSION: &str = "0.0.0";

/// Picks the protocol version for a Woven that supports `woven_min..=woven_max`.
///
/// Returns the rejection to send when the ranges do not overlap: `UpdateRequired` when Woven
/// is too old, `Unsupported` when it is newer than this server or the range is malformed.
pub fn negotiate(woven_min: u16, woven_max: u16) -> Result<u16, Reject> {
    if woven_min == 0 || woven_min > woven_max || woven_min > PROTOCOL_VERSION {
        return Err(Reject {
            reason: RejectReason::Unsupported,
        });
    }
    if woven_max < MIN_PROTOCOL_VERSION {
        return Err(Reject {
            reason: RejectReason::UpdateRequired {
                min_version: MIN_PROTOCOL_RELEASE.to_owned(),
            },
        });
    }
    Ok(woven_max.min(PROTOCOL_VERSION))
}

/// Whether `value` is a semantic version (`major.minor.patch` with optional pre-release and build parts).
#[must_use]
pub fn is_semver(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let (rest, build) = match value.split_once('+') {
        Some((rest, build)) => (rest, Some(build)),
        None => (value, None),
    };
    let (core, pre) = match rest.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (rest, None),
    };
    let numeric = |part: &str| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && (part == "0" || !part.starts_with('0'))
    };
    let mut parts = core.split('.');
    let core_ok = (0..3).all(|_| parts.next().is_some_and(numeric)) && parts.next().is_none();
    let idents_ok = |text: Option<&str>, check_leading_zero: bool| {
        text.is_none_or(|t| {
            t.split('.').all(|id| {
                !id.is_empty()
                    && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    && !(check_leading_zero
                        && id.bytes().all(|b| b.is_ascii_digit())
                        && id.len() > 1
                        && id.starts_with('0'))
            })
        })
    };
    core_ok && idents_ok(pre, true) && idents_ok(build, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_shapes() {
        for ok in [
            "0.0.0",
            "1.2.3",
            "1.2.3-rc.1",
            "1.2.3+build.5",
            "1.0.0-alpha+001",
        ] {
            assert!(is_semver(ok), "{ok}");
        }
        for bad in [
            "", "1", "1.2", "1.2.3.4", "01.2.3", "1.2.x", "1.2.3-", "1.2.3-01", "v1.2.3",
        ] {
            assert!(!is_semver(bad), "{bad}");
        }
    }

    #[test]
    fn negotiation() {
        assert_eq!(
            negotiate(PROTOCOL_VERSION, PROTOCOL_VERSION),
            Ok(PROTOCOL_VERSION)
        );
        assert_eq!(negotiate(1, 5), Ok(PROTOCOL_VERSION));
        assert_eq!(
            negotiate(1, MIN_PROTOCOL_VERSION - 1).map_err(|r| r.reason),
            Err(RejectReason::UpdateRequired {
                min_version: MIN_PROTOCOL_RELEASE.to_owned()
            })
        );
        assert_eq!(
            negotiate(PROTOCOL_VERSION + 1, PROTOCOL_VERSION + 2).map_err(|r| r.reason),
            Err(RejectReason::Unsupported)
        );
        assert!(negotiate(0, 1).is_err());
        assert!(negotiate(3, 2).is_err());
    }
}
