//! Launch command construction: argv arrays, never shell command lines.
//!
//! Each rendered template becomes exactly one argv element. Programs are either a file inside
//! the install dir or an allowlisted [`Interpreter`] that Woven resolves to an absolute path;
//! the process runs with the install dir as its working directory.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::model::{Definition, Interpreter, LaunchStep, Os};
use crate::placeholders::{Escape, PlaceholderValues, RenderError, Template};
use crate::validate::{ValidationErrors, arg_escape, validate_definition, validate_relative_path};

/// The program a launch command runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    /// A file inside the install dir: a normalised relative path with `/` separators.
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
    /// Arguments after the program, one element each.
    pub args: Vec<String>,
    /// Environment variables to add to the minimal base environment.
    pub env: BTreeMap<String, String>,
}

impl fmt::Debug for LaunchCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchCommand")
            .field("key", &self.key)
            .field("priority", &self.priority)
            .field("program", &self.program)
            .field("args", &format_args!("<{} redacted>", self.args.len()))
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// A launch build failure.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// The definition failed validation; nothing is launched.
    #[error("definition is invalid: {0}")]
    Invalid(#[from] ValidationErrors),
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
/// priority, ties in declaration order).
pub fn build_launch(
    def: &Definition,
    os: Os,
    values: &PlaceholderValues,
) -> Result<Vec<LaunchCommand>, LaunchError> {
    validate_definition(def)?;
    let mut steps: Vec<&LaunchStep> = def
        .launch
        .iter()
        .filter(|s| s.os.is_none_or(|o| o == os))
        .collect();
    steps.sort_by_key(|s| s.priority);
    steps
        .into_iter()
        .map(|step| build_step(step, values))
        .collect()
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

    // Validation already normalised this path; re-check so this function is safe on its own.
    let executable = validate_relative_path(&step.executable).map_err(|e| {
        LaunchError::Invalid(ValidationErrors {
            issues: vec![crate::validate::Issue {
                location: format!("launch.{}.executable", step.key),
                code: crate::validate::IssueCode::InvalidPath,
                message: e.to_string(),
            }],
        })
    })?;
    let script = format!("./{executable}");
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
    for option in step.options.iter().filter(|o| o.enabled) {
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
        args,
        env,
    })
}
