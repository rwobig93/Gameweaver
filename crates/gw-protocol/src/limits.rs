//! Size limits and the validation every decoded or about-to-be-encoded message passes.
//!
//! Limits apply at both ends: the sender refuses to produce an oversized message and the
//! receiver refuses to accept one, so a peer cannot make the other allocate without bound.
//! Path fields are only checked for shape here; the receiver still confines them to the
//! server's directory before touching the filesystem.

/// Largest text frame either side may send or accept.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Most console lines in one `ConsoleLines` event or log result.
pub const MAX_CONSOLE_BATCH: usize = 256;
/// Longest console line, in bytes.
pub const MAX_CONSOLE_LINE_BYTES: usize = 4 * 1024;
/// Most console lines a crash report carries.
pub const MAX_CRASH_TAIL_LINES: usize = 50;
/// Longest identifier-like string (names, codes, versions, hostnames, phases).
pub const MAX_NAME_BYTES: usize = 128;
/// Longest free-text message (progress and failure messages, log messages).
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024;
/// Longest filesystem path, in bytes.
pub const MAX_PATH_BYTES: usize = 4 * 1024;
/// Longest URL, in bytes.
pub const MAX_URL_BYTES: usize = 2 * 1024;
/// Largest serialized game definition carried with an install, in bytes.
pub const MAX_DEFINITION_BYTES: usize = 256 * 1024;
/// Longest signed update manifest carried inline, in bytes.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Largest base64 file chunk in a file read or write, in bytes of base64 text.
pub const MAX_FILE_CHUNK_BYTES: usize = 512 * 1024;
/// Largest configuration file content carried in a `ConfigApply`, in bytes.
pub const MAX_CONFIG_FILE_BYTES: usize = 128 * 1024;
/// Most config items in one file edit of a `ConfigApply`.
pub const MAX_CONFIG_ITEMS: usize = 4096;
/// Most configuration files in one `ConfigApply`.
pub const MAX_CONFIG_FILES: usize = 16;
/// Most entries in a list field (capabilities, running commands, directory entries, disks, servers).
pub const MAX_LIST_ITEMS: usize = 1024;
/// Longest command lease the server may grant, in seconds.
pub const MAX_LEASE_SECS: u32 = 24 * 60 * 60;
/// Longest heartbeat interval, in seconds.
pub const MAX_HEARTBEAT_SECS: u32 = 3600;
/// Longest graceful-stop timeout, in seconds.
pub const MAX_GRACEFUL_TIMEOUT_SECS: u32 = 3600;
/// Most lines one log fetch may ask for.
pub const MAX_LOG_TAIL_LINES: u32 = 10_000;
/// Most bytes one log chunk read may return.
pub const MAX_LOG_CHUNK_BYTES: u32 = 256 * 1024;
/// Most frame ids one `receipt` names.
pub const MAX_RECEIPT_IDS: usize = 256;
/// Longest RCON reply Woven returns, in bytes; longer replies are cut.
pub const MAX_RCON_REPLY_BYTES: usize = 64 * 1024;

/// A message field that broke a limit or a shape rule.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid field `{field}`: {reason}")]
pub struct ValidationError {
    /// Name of the offending field.
    pub field: &'static str,
    /// What is wrong with it.
    pub reason: &'static str,
}

impl ValidationError {
    /// Builds an error for `field`.
    #[must_use]
    pub const fn new(field: &'static str, reason: &'static str) -> Self {
        Self { field, reason }
    }
}

/// Result of a validation.
pub type ValidationResult = Result<(), ValidationError>;

/// A message that checks its own limits.
pub trait Validate {
    /// Returns the first violated limit, if any.
    fn validate(&self) -> ValidationResult;
}

/// Requires `value` to be at most `max` bytes.
pub fn max_len(field: &'static str, value: &str, max: usize) -> ValidationResult {
    if value.len() > max {
        return Err(ValidationError::new(field, "too long"));
    }
    Ok(())
}

/// Requires `value` to be non-empty and at most `max` bytes.
pub fn non_empty(field: &'static str, value: &str, max: usize) -> ValidationResult {
    if value.is_empty() {
        return Err(ValidationError::new(field, "empty"));
    }
    max_len(field, value, max)
}

/// Requires a short single-line name without control characters.
pub fn name(field: &'static str, value: &str) -> ValidationResult {
    non_empty(field, value, MAX_NAME_BYTES)?;
    if value.chars().any(char::is_control) {
        return Err(ValidationError::new(field, "control character"));
    }
    Ok(())
}

/// Requires an optional short name to be valid when present.
pub fn opt_name(field: &'static str, value: Option<&String>) -> ValidationResult {
    value.map_or(Ok(()), |v| name(field, v))
}

/// Requires a free-text message within the message cap; line breaks are allowed.
pub fn message(field: &'static str, value: &str) -> ValidationResult {
    max_len(field, value, MAX_MESSAGE_BYTES)
}

/// Requires a path of bounded size without NUL or other control characters.
pub fn path(field: &'static str, value: &str) -> ValidationResult {
    non_empty(field, value, MAX_PATH_BYTES)?;
    if value.chars().any(char::is_control) {
        return Err(ValidationError::new(field, "control character"));
    }
    Ok(())
}

/// Requires a list to hold at most `max` items.
pub const fn count(field: &'static str, len: usize, max: usize) -> ValidationResult {
    if len > max {
        return Err(ValidationError::new(field, "too many items"));
    }
    Ok(())
}

/// Requires a finite, non-negative number.
pub fn non_negative(field: &'static str, value: f32) -> ValidationResult {
    if !value.is_finite() || value < 0.0 {
        return Err(ValidationError::new(
            field,
            "must be finite and not negative",
        ));
    }
    Ok(())
}

/// Requires a semantic version string.
pub fn semver(field: &'static str, value: &str) -> ValidationResult {
    if crate::version::is_semver(value) {
        Ok(())
    } else {
        Err(ValidationError::new(field, "not a semantic version"))
    }
}
