//! What a game needs of the values that belong to a server, such as its passwords.
//!
//! A template that uses a value renders without one as well: an unset password is empty text.
//! For some games that is not harmless, because an empty admin password makes every player an
//! admin or the first start waits for input. [`ValueSpec`] says which values a server has to
//! have before the game may start. Only the game default can say so.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::Definition;
use crate::placeholders::{Placeholder, PlaceholderValues, Template};

/// What the game needs of one value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValueSpec {
    /// What the company behind the game calls the value, for the forms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The server does not start while the value is unset or empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    /// A new server gets a random value unless its creator sets one. Passwords only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generate: bool,
    /// The limit while the user sets none: players, or megabytes of memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<u32>,
    /// Where a user finds the value and what it is for, in one or two sentences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// The official page about the value (`https` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Longest help text of a value, in bytes.
pub const MAX_HELP_BYTES: usize = 500;
/// Longest address of a page about a value, in bytes.
pub const MAX_URL_BYTES: usize = 500;

/// Whether `url` is a plain `https` address: a host name, and nothing in front of it that could
/// pass for one.
pub fn is_page_address(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.len() <= MAX_URL_BYTES
        && url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"\"'<>\\`{}|^".contains(&b))
        && host.contains('.')
        && !host.starts_with(['.', '-'])
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

impl Placeholder {
    /// The accepted values of a limit: players, or megabytes of memory.
    pub const fn limit_range(self) -> Option<(u32, u32)> {
        match self {
            Self::MaxPlayers => Some((1, 100_000)),
            Self::MemoryMin | Self::MemoryMax => Some((64, 1_048_576)),
            _ => None,
        }
    }

    /// Whether a user sets the value per server, so a definition can say what it needs of it.
    pub const fn is_user_value(self) -> bool {
        matches!(
            self,
            Self::Password
                | Self::AdminPassword
                | Self::RconPassword
                | Self::GameToken
                | Self::MaxPlayers
                | Self::MemoryMin
                | Self::MemoryMax
        )
    }

    /// Whether the value is a password of the server, which can be any text. A token is a secret
    /// too, but only the company behind the game hands it out.
    pub const fn is_password(self) -> bool {
        matches!(
            self,
            Self::Password | Self::AdminPassword | Self::RconPassword
        )
    }
}

impl Template {
    /// Whether the template holds a value a user may leave empty.
    pub fn has_user_value(&self) -> bool {
        self.placeholders().any(Placeholder::is_user_value)
    }

    /// Whether a value of the user in the template is unset or empty.
    pub fn lacks_user_value(&self, values: &PlaceholderValues) -> bool {
        self.placeholders()
            .any(|p| p.is_user_value() && values.get(p).is_none_or(str::is_empty))
    }
}

impl Definition {
    /// Every template that is rendered with the values of a server (config items, arguments and
    /// environment variables), with whether it is left out while its value is empty.
    fn templates(&self) -> impl Iterator<Item = (&Template, bool)> {
        let items = self
            .resources
            .iter()
            .flat_map(|r| r.items.iter().map(|i| (&i.value, i.omit_when_empty)));
        let launch = self.launch.iter().flat_map(|step| {
            let fixed = step
                .interpreter_args
                .iter()
                .chain(&step.args)
                .chain(step.env.values())
                .chain(&step.extra_args);
            let options = step.options.iter();
            fixed
                .map(|template| (template, false))
                .chain(options.flat_map(|o| o.args.iter().map(|a| (a, o.omit_when_empty))))
        });
        items.chain(launch)
    }

    /// Whether a template uses `value`.
    pub fn uses(&self, value: Placeholder) -> bool {
        self.templates()
            .any(|(t, _)| t.placeholders().any(|used| used == value))
    }

    /// The limit the game gets while the user sets none.
    pub fn default_of(&self, value: Placeholder) -> Option<u32> {
        self.values.get(&value).and_then(|spec| spec.default)
    }

    /// Whether a server has to have `value`: the definition says so, or a template that is not
    /// left out uses it and there is no default.
    pub fn needs(&self, value: Placeholder) -> bool {
        if self.default_of(value).is_some() {
            return false;
        }
        self.required_values().any(|required| required == value)
            || self
                .templates()
                .any(|(t, optional)| !optional && t.placeholders().any(|used| used == value))
    }

    /// Whether a host has to leave anything out while a value of the server is empty. Options
    /// without such a value are settled before a host gets the definition.
    pub fn omits_when_empty(&self) -> bool {
        self.templates()
            .any(|(t, optional)| optional && t.has_user_value())
    }

    /// The values the server cannot start without: those marked as required that a template
    /// uses. One that no template uses any more, because a profile replaced it, is not needed.
    pub fn required_values(&self) -> impl Iterator<Item = Placeholder> {
        self.values
            .iter()
            .filter(|(value, spec)| spec.required && self.uses(**value))
            .map(|(value, _)| *value)
    }

    /// The values a new server gets at random unless its creator sets them.
    pub fn generated_values(&self) -> impl Iterator<Item = Placeholder> {
        self.values
            .iter()
            .filter(|(value, spec)| spec.generate && value.is_password())
            .map(|(value, _)| *value)
    }
}
