//! Values a definition lets a user choose, such as the map of a server.
//!
//! A definition declares a variable with its default and, if it wants to, the values to choose
//! from. Templates use it as `{{gw.var.<name>}}`, and a profile sets it. [`crate::resolve()`] writes
//! the chosen value into the templates as plain text, so Woven never sees a variable and an older
//! one takes such a definition as well. Without a default, a variable is `required`: the server
//! refuses to start the game until a profile sets it. Or it is `optional`: launch options with
//! `omit_when_empty` that use it are left out while it is empty.
//!
//! A value goes into arguments, environment variables and files of every format without
//! escaping. [`is_value`] allows only text that has no meaning of its own in any of them.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::Definition;
use crate::placeholders::Template;

/// Most variables of a definition.
pub const MAX_VARIABLES: usize = 32;
/// Most values to choose from.
pub const MAX_CHOICES: usize = 128;
/// Longest name of a variable, in bytes.
pub const MAX_NAME_BYTES: usize = 32;
/// Longest value of a variable, in bytes.
pub const MAX_VALUE_BYTES: usize = 64;

/// A value the user chooses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    /// Display name in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The value while no profile sets one. Not together with `required`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default: String,
    /// The game does not start until somebody sets a value, and the creator of a server is asked
    /// for one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    /// The value may stay empty, and then the launch options that use it are left out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// The values to choose from; without any, every value that [`is_value`] takes will do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// What the value is for, in one or two sentences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// The official page about the value (`https` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Variable {
    /// Whether a profile may set the variable to `value`.
    pub fn takes(&self, value: &str) -> bool {
        if value.is_empty() {
            return self.optional;
        }
        is_value(value) && (self.choices.is_empty() || self.choices.iter().any(|c| c == value))
    }
}

/// Whether `name` can name a variable: lower-case letters, digits and `_`.
pub fn is_name(name: &str) -> bool {
    (1..=MAX_NAME_BYTES).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Whether `value` can be the value of a variable: letters, digits, `_`, `-`, `.` and single
/// spaces, with a letter or digit at both ends, so it is no option, path or structure anywhere.
pub fn is_value(value: &str) -> bool {
    let ends = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    let bytes = value.as_bytes();
    bytes.len() <= MAX_VALUE_BYTES
        && ends(bytes.first())
        && ends(bytes.last())
        && !value.contains("  ")
        && !value.contains("..")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_-. ".contains(b))
}

impl Definition {
    /// Writes `values` into every template in place of the variables; a variable without a value
    /// stays.
    pub fn fill_variables(&mut self, values: &BTreeMap<String, String>) {
        for resource in &mut self.resources {
            for item in &mut resource.items {
                item.value.fill(values);
            }
        }
        for step in &mut self.launch {
            fill_step(step, values);
        }
    }

    /// The names of the variables used where nothing is left out while they are empty.
    pub(crate) fn variables_that_must_be_set(&self) -> std::collections::BTreeSet<&str> {
        let items = self.resources.iter().flat_map(|r| &r.items);
        let steps = self.launch.iter().flat_map(|step| {
            let kept = step.options.iter().filter(|o| !o.omit_when_empty);
            step.interpreter_args
                .iter()
                .chain(&step.args)
                .chain(step.env.values())
                .chain(&step.extra_args)
                .chain(kept.flat_map(|o| &o.args))
        });
        let used = items.map(|item| &item.value).chain(steps);
        used.flat_map(Template::variables).collect()
    }

    /// The names of the variables the templates use.
    pub fn used_variables(&self) -> impl Iterator<Item = &str> {
        let items = self
            .resources
            .iter()
            .flat_map(|r| r.items.iter().map(|i| &i.value));
        let launch = self.launch.iter().flat_map(|step| {
            step.interpreter_args
                .iter()
                .chain(&step.args)
                .chain(step.env.values())
                .chain(&step.extra_args)
                .chain(step.options.iter().flat_map(|o| &o.args))
        });
        items.chain(launch).flat_map(Template::variables)
    }
}

pub(crate) fn fill_step(step: &mut crate::model::LaunchStep, values: &BTreeMap<String, String>) {
    let options = step.options.iter_mut().flat_map(|o| &mut o.args);
    for template in step
        .interpreter_args
        .iter_mut()
        .chain(&mut step.args)
        .chain(step.env.values_mut())
        .chain(&mut step.extra_args)
        .chain(options)
    {
        template.fill(values);
    }
}
