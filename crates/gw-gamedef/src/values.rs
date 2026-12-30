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
    /// The server does not start while the value is unset or empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    /// A new server gets a random value unless its creator sets one. Passwords only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generate: bool,
}

impl Placeholder {
    /// Whether a user sets the value per server, so a definition can say what it needs of it.
    pub const fn is_user_value(self) -> bool {
        matches!(
            self,
            Self::Password
                | Self::AdminPassword
                | Self::RconPassword
                | Self::MaxPlayers
                | Self::MemoryMin
                | Self::MemoryMax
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

    /// Whether a server has to have `value`: the definition says so, or a template that is not
    /// left out uses it.
    pub fn needs(&self, value: Placeholder) -> bool {
        self.required_values().any(|required| required == value)
            || self
                .templates()
                .any(|(t, optional)| !optional && t.placeholders().any(|used| used == value))
    }

    /// Whether anything is left out while its value is empty.
    pub fn omits_when_empty(&self) -> bool {
        self.templates().any(|(_, optional)| optional)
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
            .filter(|(value, spec)| spec.generate && value.is_secret())
            .map(|(value, _)| *value)
    }
}
