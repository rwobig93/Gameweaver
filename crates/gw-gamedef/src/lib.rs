//! Game definitions, profile layering and placeholder rendering for supported game servers.
//!
//! - [`model`]: the definition ([`Definition`]) and overlay ([`ProfileOverlay`]) types.
//! - [`mod@resolve`]: game default, then shared profile, then server override, with provenance.
//! - [`placeholders`]: `{{gw.<name>}}` templates and per-format escaping.
//! - [`formats`]: the INI, XML, JSON and raw config merge engine.
//! - [`launch`]: argv construction for launch steps; no shell is ever involved.
//! - [`admin`]: the overlay patches only an admin may write.
//! - [`diff`]: the overlay that turns one definition into another.
//! - [`values`]: which values of a server the game cannot start without.
//! - [`validate`]: path, launch, interpreter and template rules plus admin-only flags.
//!
//! The crate performs no IO.

pub mod admin;
pub mod backup;
pub mod diff;
pub mod formats;
pub mod launch;
pub mod model;
pub mod placeholders;
pub mod resolve;
pub mod validate;
pub mod values;
pub mod variables;

pub use admin::{AdminKind, AdminPatch, AdminReason};
pub use diff::{Difference, Kept, overlay_between};
pub use launch::{
    LaunchCommand, LaunchError, Program, build_first_start, build_launch, first_start_step,
    launch_order, primary_index, primary_step, secondary_steps,
};
pub use model::{
    ArchiveFolder, ConfigItem, ContentType, Definition, FirstStart, Interpreter, ItemId, ItemPatch,
    LaunchOption, LaunchPatch, LaunchStep, ModFileLayout, ModSpec, OVERLAY_SCHEMA_VERSION, Os,
    ParseError, PerSystem, PortOffset, PortProtocol, PortRequirement, PortRole, PortSpec,
    ProfileOverlay, ProgramPatch, QueryProtocol, QuerySpec, ReadinessCheck, ReadinessPatch,
    ReadinessSpec, Requirements, Resource, ResourceFile, ResourcePatch, ResourceType,
    SCHEMA_VERSION, StepDefinition, StepStop, StopMethod, StopPatch, StopSignal, StopSpec,
};
pub use placeholders::{
    Escape, Placeholder, PlaceholderValues, RenderError, RenderedItem, Template, TemplateError,
    render_resource,
};
pub use resolve::{Layer, Resolved, ResolvedItem, ResolvedLaunchStep, ResolvedResource, resolve};
pub use validate::{
    Issue, IssueCode, PathError, Validated, ValidationErrors, profile_variables,
    validate_definition, validate_overlay, validate_relative_path,
};
pub use values::{TextRule, ValueSpec};

/// JSON Schema of [`Definition`] for import validation and docs.
pub fn definition_schema() -> serde_json::Value {
    schemars::schema_for!(Definition).to_value()
}

/// JSON Schema of [`ProfileOverlay`] for import validation and docs.
pub fn overlay_schema() -> serde_json::Value {
    schemars::schema_for!(ProfileOverlay).to_value()
}
