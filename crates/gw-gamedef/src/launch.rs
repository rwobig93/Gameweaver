//! Launch command construction: argv arrays, never shell command lines.
//!
//! Each rendered template becomes exactly one argv element. Programs are either a file inside
//! the install dir or an allowlisted [`Interpreter`] that Woven resolves to an absolute path;
//! the process runs in the install dir or the folder inside it that its step names.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::model::{Definition, Interpreter, LaunchOption, LaunchStep, Os};
use crate::placeholders::{Escape, Placeholder, PlaceholderValues, RenderError, Template};
use crate::validate::{ValidationErrors, arg_escape, validate_definition, validate_relative_path};

/// The program a launch command runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    /// A file inside the install dir: a normalized relative path with `/` separators.
    ///
    /// Join it to the install dir through the confined path helpers; never pass it to the
    /// process spawner as is, which would search `PATH`.
    InstallDir(String),
    /// An allowlisted interpreter; Woven maps it to a configured absolute path.
    Interpreter(Interpreter),
}

impl Program {
    /// The absolute program path for an install-dir program, joined component by component.
    pub fn install_path(&self, install_dir: &Path) -> Option<PathBuf> {
        match self {
            Self::InstallDir(rel) => {
                let mut path = install_dir.to_path_buf();
                path.extend(rel.split('/'));
                Some(path)
            }
            Self::Interpreter(_) => None,
        }
    }
}

/// One process to start: an explicit program and argv, never a shell string.
///
/// `Debug` hides argument and environment values because they may hold secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    /// Launch step key.
    pub key: String,
    /// Start priority; commands are returned in start order.
    pub priority: u16,
    /// Program to run.
    pub program: Program,
    /// Folder the process starts in: a normalized relative path inside the install dir, or
    /// `None` for the install dir itself.
    pub working_dir: Option<String>,
    /// Arguments after the program, one element each.
    pub args: Vec<String>,
    /// Environment variables to add to the minimal base environment.
    pub env: BTreeMap<String, String>,
    /// The step is marked primary in the definition (see [`primary_index`]).
    pub primary: bool,
}

impl fmt::Debug for LaunchCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchCommand")
            .field("key", &self.key)
            .field("priority", &self.priority)
            .field("program", &self.program)
            .field("working_dir", &self.working_dir)
            .field("args", &format_args!("<{} redacted>", self.args.len()))
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("primary", &self.primary)
            .finish()
    }
}

/// A launch build failure.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// The definition failed validation; nothing is launched.
    #[error("definition is invalid: {0}")]
    Invalid(#[from] ValidationErrors),
    /// A value the game needs is unset or empty.
    #[error("the game does not start without a value for `{0}`")]
    ValueRequired(Placeholder),
    /// A template failed to render.
    #[error("launch step `{step}` {field}: {source}")]
    Render {
        /// Launch step key.
        step: String,
        /// Field, for example `args[2]`.
        field: String,
        /// Cause.
        #[source]
        source: RenderError,
    },
}

/// Fixed PowerShell options placed before `-File`.
const POWERSHELL_PREFIX: &[&str] = &[
    "-NoLogo",
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-File",
];
/// Fixed bash options; `--` ends option parsing before the script path.
const BASH_PREFIX: &[&str] = &["--noprofile", "--norc", "--"];

/// Validates the definition and builds the launch commands for `os`, in start order (ascending
/// priority, ties in declaration order). Fails while a value the game needs is not set.
pub fn build_launch(
    def: &Definition,
    os: Os,
    values: &PlaceholderValues,
) -> Result<Vec<LaunchCommand>, LaunchError> {
    let values = &checked_values(def, values)?;
    launch_order(def, os)
        .into_iter()
        .map(|step| build_step(step, values))
        .collect()
}

/// The command of the step that runs before the first start on `os`, when there is one. Checks
/// what [`build_launch`] checks.
pub fn build_first_start(
    def: &Definition,
    os: Os,
    values: &PlaceholderValues,
) -> Result<Option<LaunchCommand>, LaunchError> {
    let values = &checked_values(def, values)?;
    first_start_step(def, os)
        .map(|step| build_step(step, values))
        .transpose()
}

fn checked_values(
    def: &Definition,
    values: &PlaceholderValues,
) -> Result<PlaceholderValues, LaunchError> {
    validate_definition(def)?;
    let values = values.clone().with_defaults(&def.values);
    let is_set = |value| values.get(value).is_some_and(|text| !text.is_empty());
    if let Some(value) = def.required_values().find(|value| !is_set(*value)) {
        return Err(LaunchError::ValueRequired(value));
    }
    Ok(values)
}

/// The launch steps of the running server that apply to `os`, in start order (ascending priority,
/// ties in declaration order). Nothing is validated or rendered.
pub fn launch_order(def: &Definition, os: Os) -> Vec<&LaunchStep> {
    let mut steps: Vec<&LaunchStep> = def
        .launch
        .iter()
        .filter(|s| s.os.is_none_or(|o| o == os) && s.first_start.is_none())
        .collect();
    steps.sort_by_key(|s| s.priority);
    steps
}

/// The step of `def` that runs on `os` before the first start.
pub fn first_start_step(def: &Definition, os: Os) -> Option<&LaunchStep> {
    let mut steps = def.launch.iter();
    steps.find(|s| s.os.is_none_or(|o| o == os) && s.first_start.is_some())
}

/// Index of the primary step among `primary` flags in start order: the one marked primary,
/// otherwise the last (helpers start first, the game last). `None` for no steps.
pub fn primary_position(primary: impl IntoIterator<Item = bool>) -> Option<usize> {
    let mut last = None;
    for (index, marked) in primary.into_iter().enumerate() {
        if marked {
            return Some(index);
        }
        last = Some(index);
    }
    last
}

/// Index of the primary command in `commands` (start order, as [`build_launch`] returns them).
pub fn primary_index(commands: &[LaunchCommand]) -> Option<usize> {
    primary_position(commands.iter().map(|c| c.primary))
}

/// The primary launch step of `def` on `os`, when any step applies.
pub fn primary_step(def: &Definition, os: Os) -> Option<&LaunchStep> {
    let steps = launch_order(def, os);
    primary_position(steps.iter().map(|s| s.primary == Some(true))).map(|i| steps[i])
}

/// The launch steps of `def` on `os` other than the primary, in start order, each with its
/// index (1, 2, ...). The index, never the key, names a step's unit, job and state directory
/// (`.gameweaver/s<index>`) on the host.
pub fn secondary_steps(def: &Definition, os: Os) -> Vec<(&LaunchStep, u8)> {
    let steps = launch_order(def, os);
    let primary = primary_position(steps.iter().map(|s| s.primary == Some(true)));
    steps
        .into_iter()
        .enumerate()
        .filter(|(position, _)| Some(*position) != primary)
        .zip(1_u8..)
        .map(|((_, step), index)| (step, index))
        .collect()
}

/// How an interpreter that starts in `dir` finds `executable`; both are normalized paths inside
/// the install dir. Woven checks that no part of `dir` is a link, so `..` leads back.
fn script_from(dir: Option<&str>, executable: &str) -> String {
    let Some(dir) = dir else {
        return format!("./{executable}");
    };
    match executable
        .strip_prefix(dir)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        Some(inside) => format!("./{inside}"),
        None => format!("{}{executable}", "../".repeat(dir.split('/').count())),
    }
}

fn build_step(step: &LaunchStep, values: &PlaceholderValues) -> Result<LaunchCommand, LaunchError> {
    let render = |field: String, template: &Template, escape: Escape| {
        template
            .render(values, escape)
            .map_err(|source| LaunchError::Render {
                step: step.key.clone(),
                field,
                source,
            })
    };
    let render_list = |name: &str, list: &[Template], escape: Escape, out: &mut Vec<String>| {
        for (i, template) in list.iter().enumerate() {
            out.push(render(format!("{name}[{i}]"), template, escape)?);
        }
        Ok::<(), LaunchError>(())
    };

    // Validation already normalized this path; re-check so this function is safe on its own.
    let relative = |field: &str, path: &str| {
        validate_relative_path(path).map_err(|e| {
            LaunchError::Invalid(ValidationErrors {
                issues: vec![crate::validate::Issue {
                    location: format!("launch.{}.{field}", step.key),
                    code: crate::validate::IssueCode::InvalidPath,
                    message: e.to_string(),
                }],
            })
        })
    };
    let executable = relative("executable", &step.executable)?;
    let dir = step.working_dir.as_deref();
    let working_dir = dir.map(|dir| relative("working_dir", dir)).transpose()?;
    let script = script_from(working_dir.as_deref(), &executable);
    let escape = arg_escape(step.interpreter);

    let mut args = Vec::new();
    let program = match step.interpreter {
        None | Some(Interpreter::Cmd) => Program::InstallDir(executable),
        Some(Interpreter::Java) => {
            render_list(
                "interpreter_args",
                &step.interpreter_args,
                escape,
                &mut args,
            )?;
            args.push("-jar".to_owned());
            args.push(script);
            Program::Interpreter(Interpreter::Java)
        }
        Some(Interpreter::Dotnet) => {
            // `exec` never falls back to a command of the SDK when the file is missing.
            args.push("exec".to_owned());
            render_list(
                "interpreter_args",
                &step.interpreter_args,
                escape,
                &mut args,
            )?;
            args.push(script);
            Program::Interpreter(Interpreter::Dotnet)
        }
        Some(Interpreter::Powershell) => {
            args.extend(POWERSHELL_PREFIX.iter().map(|s| (*s).to_owned()));
            args.push(script);
            Program::Interpreter(Interpreter::Powershell)
        }
        Some(Interpreter::Bash) => {
            args.extend(BASH_PREFIX.iter().map(|s| (*s).to_owned()));
            args.push(script);
            Program::Interpreter(Interpreter::Bash)
        }
    };
    render_list("args", &step.args, escape, &mut args)?;
    let left_out = |option: &LaunchOption| {
        option.omit_when_empty && option.args.iter().any(|a| a.lacks_user_value(values))
    };
    for option in step.options.iter().filter(|o| o.enabled && !left_out(o)) {
        render_list(
            &format!("options.{}.args", option.key),
            &option.args,
            escape,
            &mut args,
        )?;
    }
    render_list("extra_args", &step.extra_args, escape, &mut args)?;

    let mut env = BTreeMap::new();
    for (name, template) in &step.env {
        env.insert(
            name.clone(),
            render(format!("env.{name}"), template, Escape::Env)?,
        );
    }

    Ok(LaunchCommand {
        key: step.key.clone(),
        priority: step.priority,
        program,
        working_dir,
        args,
        env,
        primary: step.primary == Some(true),
    })
}
