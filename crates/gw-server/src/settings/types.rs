//! Setting definitions: what a setting is called, what values it accepts and how it is
//! protected.

use std::fmt;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::rbac::catalog::Verb;

/// Longest setting key.
pub const MAX_KEY_LEN: usize = 64;

/// Extra check of a string value, returning the reason it is refused.
pub type StringCheck = fn(&str) -> Result<(), String>;

/// Check of a structured value, returning its canonical form or the reason it is refused.
pub type JsonCheck = fn(&Value) -> Result<Value, String>;

/// A time of day as `HH:MM` on a 24-hour clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeOfDay {
    /// Hour, 0 to 23.
    pub hour: u8,
    /// Minute, 0 to 59.
    pub minute: u8,
}

impl TimeOfDay {
    /// Parse exactly `HH:MM`.
    pub fn parse(text: &str) -> Option<Self> {
        let (hour, minute) = text.split_once(':')?;
        let digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
        if !digits(hour) || !digits(minute) {
            return None;
        }
        let (hour, minute) = (hour.parse().ok()?, minute.parse().ok()?);
        (hour < 24 && minute < 60).then_some(Self { hour, minute })
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

/// The values a setting accepts. Stored and exchanged as JSON.
#[derive(Debug, Clone, Copy)]
pub enum SettingKind {
    /// `true` or `false`.
    Bool,
    /// An integer within `min..=max`.
    Int {
        /// Smallest value.
        min: i64,
        /// Largest value.
        max: i64,
    },
    /// Text of at most `max_len` characters without control characters.
    String {
        /// Longest value in characters.
        max_len: usize,
        /// Further rule for the text.
        check: Option<StringCheck>,
    },
    /// Text that may span several lines (line breaks and tabs are allowed), such as a PEM
    /// block. Described as a string on the wire.
    Text {
        /// Longest value in characters.
        max_len: usize,
        /// Further rule for the text.
        check: Option<StringCheck>,
    },
    /// One of a fixed set of texts.
    Enum {
        /// The accepted values.
        values: &'static [&'static str],
    },
    /// A span of whole seconds within `min_secs..=max_secs`.
    Duration {
        /// Shortest span.
        min_secs: u64,
        /// Longest span.
        max_secs: u64,
    },
    /// A [`TimeOfDay`] as text.
    TimeOfDay,
    /// A list of distinct texts.
    List {
        /// Most entries.
        max_items: usize,
        /// Longest entry in characters.
        item_max_len: usize,
        /// Further rule for each entry.
        check: Option<StringCheck>,
    },
    /// A structured JSON value of at most `max_len` bytes when written out, checked and
    /// normalised by `check`.
    Json {
        /// Longest value in bytes of its JSON text.
        max_len: usize,
        /// Rule for the value; returns its canonical form.
        check: JsonCheck,
    },
}

/// The wire description of a [`SettingKind`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KindView {
    /// `true` or `false`.
    Bool,
    /// An integer.
    Int {
        /// Smallest value.
        min: i64,
        /// Largest value.
        max: i64,
    },
    /// Text.
    String {
        /// Longest value in characters.
        max_len: usize,
    },
    /// One of a fixed set of texts.
    Enum {
        /// The accepted values.
        values: Vec<&'static str>,
    },
    /// Whole seconds.
    Duration {
        /// Shortest span.
        min_secs: u64,
        /// Longest span.
        max_secs: u64,
    },
    /// `HH:MM` text.
    TimeOfDay,
    /// A list of texts.
    List {
        /// Most entries.
        max_items: usize,
        /// Longest entry in characters.
        item_max_len: usize,
    },
    /// A structured JSON value.
    Json {
        /// Longest value in bytes of its JSON text.
        max_len: usize,
    },
}

fn text(value: &Value) -> Result<&str, String> {
    value.as_str().ok_or_else(|| "must be text".to_owned())
}

fn checked_text(
    value: &str,
    max_len: usize,
    check: Option<StringCheck>,
    multiline: bool,
) -> Result<(), String> {
    if value.chars().count() > max_len {
        return Err(format!("must be at most {max_len} characters"));
    }
    let allowed = |c: char| multiline && matches!(c, '\n' | '\r' | '\t');
    if value.chars().any(|c| c.is_control() && !allowed(c)) {
        return Err("must not contain control characters".to_owned());
    }
    match check {
        Some(check) => check(value),
        None => Ok(()),
    }
}

impl SettingKind {
    /// The wire description.
    pub fn view(&self) -> KindView {
        match *self {
            Self::Bool => KindView::Bool,
            Self::Int { min, max } => KindView::Int { min, max },
            Self::String { max_len, .. } | Self::Text { max_len, .. } => {
                KindView::String { max_len }
            }
            Self::Enum { values } => KindView::Enum {
                values: values.to_vec(),
            },
            Self::Duration { min_secs, max_secs } => KindView::Duration { min_secs, max_secs },
            Self::TimeOfDay => KindView::TimeOfDay,
            Self::List {
                max_items,
                item_max_len,
                ..
            } => KindView::List {
                max_items,
                item_max_len,
            },
            Self::Json { max_len, .. } => KindView::Json { max_len },
        }
    }

    /// Check `value` and return its canonical form, or the reason it is refused.
    pub fn validate(&self, value: &Value) -> Result<Value, String> {
        match *self {
            Self::Bool => value
                .is_boolean()
                .then(|| value.clone())
                .ok_or_else(|| "must be true or false".to_owned()),
            Self::Int { min, max } => match value.as_i64() {
                Some(n) if (min..=max).contains(&n) => Ok(value.clone()),
                Some(_) => Err(format!("must be between {min} and {max}")),
                None => Err("must be a whole number".to_owned()),
            },
            Self::String { max_len, check } => {
                checked_text(text(value)?, max_len, check, false)?;
                Ok(value.clone())
            }
            Self::Text { max_len, check } => {
                checked_text(text(value)?, max_len, check, true)?;
                Ok(value.clone())
            }
            Self::Enum { values } => {
                let given = text(value)?;
                if values.contains(&given) {
                    Ok(value.clone())
                } else {
                    Err(format!("must be one of: {}", values.join(", ")))
                }
            }
            Self::Duration { min_secs, max_secs } => match value.as_u64() {
                Some(n) if (min_secs..=max_secs).contains(&n) => Ok(value.clone()),
                Some(_) => Err(format!("must be between {min_secs} and {max_secs} seconds")),
                None => Err("must be a whole number of seconds".to_owned()),
            },
            Self::TimeOfDay => TimeOfDay::parse(text(value)?)
                .map(|t| Value::String(t.to_string()))
                .ok_or_else(|| "must be a time of day as HH:MM".to_owned()),
            Self::List {
                max_items,
                item_max_len,
                check,
            } => {
                let items = value
                    .as_array()
                    .ok_or_else(|| "must be a list of text".to_owned())?;
                if items.len() > max_items {
                    return Err(format!("must have at most {max_items} entries"));
                }
                let mut seen = std::collections::HashSet::new();
                for item in items {
                    let entry = text(item).map_err(|_| "every entry must be text".to_owned())?;
                    checked_text(entry, item_max_len, check, false)
                        .map_err(|reason| format!("entry {entry:?}: {reason}"))?;
                    if !seen.insert(entry) {
                        return Err(format!("entry {entry:?} appears twice"));
                    }
                }
                Ok(value.clone())
            }
            Self::Json { max_len, check } => {
                if value.to_string().len() > max_len {
                    return Err(format!("must be at most {max_len} bytes"));
                }
                check(value)
            }
        }
    }

    /// Read the value an operator forced through the environment, where `raw` is the
    /// variable's text. Text kinds take it as is; other kinds parse it as JSON, and a list
    /// may also be written as comma-separated entries.
    pub fn parse_env(&self, raw: &str) -> Result<Value, String> {
        let raw = raw.trim();
        let json = || serde_json::from_str::<Value>(raw).ok();
        match self {
            Self::String { .. } | Self::Text { .. } | Self::Enum { .. } | Self::TimeOfDay => {
                Ok(Value::String(raw.to_owned()))
            }
            Self::List { .. } => Ok(json().filter(Value::is_array).unwrap_or_else(|| {
                Value::Array(
                    raw.split(',')
                        .map(str::trim)
                        .filter(|entry| !entry.is_empty())
                        .map(|entry| Value::String(entry.to_owned()))
                        .collect(),
                )
            })),
            Self::Bool | Self::Int { .. } | Self::Duration { .. } | Self::Json { .. } => {
                json().ok_or_else(|| "is not a valid value".to_owned())
            }
        }
    }
}

/// One runtime setting.
#[derive(Debug, Clone)]
pub struct SettingDef {
    /// Dotted lowercase key such as `auth.registration_enabled`; the part before the first
    /// dot is the group.
    pub key: &'static str,
    /// The values the setting accepts.
    pub kind: SettingKind,
    /// The value while nobody changed it.
    pub default: Value,
    /// The value is a secret: stored sealed, masked in the API and redacted in the audit
    /// trail. Only text settings can be sensitive.
    pub sensitive: bool,
    /// A change takes effect after the server restarts.
    pub restart_required: bool,
    /// Writing the setting needs this permission as well as `settings.manage`.
    pub required_verb: Option<Verb>,
    /// Only holders of the Admin role may change the setting.
    pub admin_only: bool,
    /// One line for the settings page.
    pub description: &'static str,
}

impl SettingDef {
    /// A setting of `kind` that starts at `default`.
    pub fn new(
        key: &'static str,
        kind: SettingKind,
        default: Value,
        description: &'static str,
    ) -> Self {
        Self {
            key,
            kind,
            default,
            sensitive: false,
            restart_required: false,
            required_verb: None,
            admin_only: false,
            description,
        }
    }

    /// A true-or-false setting.
    pub fn boolean(key: &'static str, default: bool, description: &'static str) -> Self {
        Self::new(key, SettingKind::Bool, Value::Bool(default), description)
    }

    /// Keep the value sealed and out of API responses and the audit trail.
    #[must_use]
    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }

    /// A change needs a restart to take effect.
    #[must_use]
    pub fn restart_required(mut self) -> Self {
        self.restart_required = true;
        self
    }

    /// Require `verb` to write the setting.
    #[must_use]
    pub fn requires(mut self, verb: Verb) -> Self {
        self.required_verb = Some(verb);
        self
    }

    /// Restrict writing the setting to Admins.
    #[must_use]
    pub fn admin_only(mut self) -> Self {
        self.admin_only = true;
        self
    }

    /// The group the setting belongs to.
    pub fn group(&self) -> &'static str {
        self.key
            .split_once('.')
            .map_or(self.key, |(group, _)| group)
    }

    /// Changes to the setting also notify the Admins: everything that decides who may sign
    /// in or which networks the server may reach.
    pub fn security_relevant(&self) -> bool {
        matches!(self.group(), "auth" | "net" | "smtp" | "security")
    }

    /// The environment variable that forces the setting.
    pub fn env_name(&self) -> String {
        env_name(self.key)
    }
}

/// Prefix of the environment variables that force settings.
pub const ENV_PREFIX: &str = "GW_SETTING__";

/// The variable that forces `key`: `auth.sso_only` becomes `GW_SETTING__AUTH__SSO_ONLY`.
pub fn env_name(key: &str) -> String {
    format!(
        "{ENV_PREFIX}{}",
        key.replace('.', "__").to_ascii_uppercase()
    )
}

/// The key a variable name forces, when it carries the prefix.
pub fn key_from_env_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix(ENV_PREFIX)?;
    Some(rest.replace("__", ".").to_ascii_lowercase())
}

/// Whether `key` is well formed: two or more dot-separated parts of lowercase letters,
/// digits and single underscores.
pub fn valid_key(key: &str) -> bool {
    key.len() <= MAX_KEY_LEN
        && key.split('.').count() >= 2
        && key.split('.').all(|part| {
            !part.is_empty()
                && !part.contains("__")
                && !part.starts_with('_')
                && !part.ends_with('_')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// A Rust type a setting value converts to; see [`super::Settings::get`].
pub trait FromSetting: Sized {
    /// Convert a validated value, or `None` when it has another shape.
    fn from_setting(value: &Value) -> Option<Self>;
}

impl FromSetting for bool {
    fn from_setting(value: &Value) -> Option<Self> {
        value.as_bool()
    }
}

impl FromSetting for i64 {
    fn from_setting(value: &Value) -> Option<Self> {
        value.as_i64()
    }
}

impl FromSetting for u64 {
    fn from_setting(value: &Value) -> Option<Self> {
        value.as_u64()
    }
}

impl FromSetting for String {
    fn from_setting(value: &Value) -> Option<Self> {
        value.as_str().map(str::to_owned)
    }
}

impl FromSetting for Vec<String> {
    fn from_setting(value: &Value) -> Option<Self> {
        value
            .as_array()?
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect()
    }
}

impl FromSetting for Duration {
    fn from_setting(value: &Value) -> Option<Self> {
        value.as_u64().map(Duration::from_secs)
    }
}

impl FromSetting for TimeOfDay {
    fn from_setting(value: &Value) -> Option<Self> {
        TimeOfDay::parse(value.as_str()?)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn keys_map_to_environment_names_and_back() {
        assert_eq!(env_name("auth.sso_only"), "GW_SETTING__AUTH__SSO_ONLY");
        assert_eq!(
            key_from_env_name("GW_SETTING__AUTH__STEPUP__UPDATES").as_deref(),
            Some("auth.stepup.updates")
        );
        assert_eq!(key_from_env_name("GW__AUTH__X"), None);
        for key in ["auth.sso_only", "a.b.c", "smtp.port"] {
            assert!(valid_key(key), "{key}");
            assert_eq!(key_from_env_name(&env_name(key)).as_deref(), Some(key));
        }
        for key in [
            "auth",
            "Auth.x",
            "a..b",
            "a.b_",
            "a._b",
            "a.b__c",
            "a.b-c",
            "",
            ".a",
            "a.",
            &format!("a.{}", "b".repeat(MAX_KEY_LEN)),
        ] {
            assert!(!valid_key(key), "{key:?}");
        }
    }

    #[test]
    fn each_kind_accepts_its_values_and_refuses_the_rest() {
        let int = SettingKind::Int { min: 1, max: 10 };
        assert!(int.validate(&json!(5)).is_ok());
        for bad in [json!(0), json!(11), json!(1.5), json!("5"), json!(null)] {
            assert!(int.validate(&bad).is_err(), "{bad}");
        }
        let text = SettingKind::String {
            max_len: 4,
            check: None,
        };
        assert!(text.validate(&json!("four")).is_ok());
        assert!(text.validate(&json!("fives")).is_err());
        assert!(text.validate(&json!("a\nb")).is_err());
        let choice = SettingKind::Enum {
            values: &["a", "b"],
        };
        assert!(choice.validate(&json!("a")).is_ok());
        assert!(choice.validate(&json!("c")).is_err());
        let span = SettingKind::Duration {
            min_secs: 5,
            max_secs: 60,
        };
        assert!(span.validate(&json!(30)).is_ok());
        assert!(span.validate(&json!(-1)).is_err());
        assert!(span.validate(&json!(61)).is_err());
        assert!(SettingKind::TimeOfDay.validate(&json!("04:05")).is_ok());
        for bad in ["4:05", "24:00", "04:60", "04:5", "0405", " 04:05"] {
            assert!(
                SettingKind::TimeOfDay.validate(&json!(bad)).is_err(),
                "{bad}"
            );
        }
        let list = SettingKind::List {
            max_items: 2,
            item_max_len: 3,
            check: None,
        };
        assert!(list.validate(&json!(["a", "b"])).is_ok());
        for bad in [
            json!(["a", "b", "c"]),
            json!(["abcd"]),
            json!(["a", "a"]),
            json!([1]),
            json!("a"),
        ] {
            assert!(list.validate(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn environment_text_is_read_per_kind() {
        let list = SettingKind::List {
            max_items: 9,
            item_max_len: 9,
            check: None,
        };
        assert_eq!(list.parse_env("a, b").unwrap(), json!(["a", "b"]));
        assert_eq!(list.parse_env("[\"a\"]").unwrap(), json!(["a"]));
        assert_eq!(list.parse_env("").unwrap(), json!([]));
        assert_eq!(SettingKind::Bool.parse_env("true").unwrap(), json!(true));
        assert!(SettingKind::Bool.parse_env("maybe").is_err());
        let text = SettingKind::String {
            max_len: 9,
            check: None,
        };
        assert_eq!(text.parse_env("123").unwrap(), json!("123"));
    }
}
