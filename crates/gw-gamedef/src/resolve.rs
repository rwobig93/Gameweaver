//! Layered profile resolution with provenance.
//!
//! Layers apply in order: game default, then the optional shared profile, then the server
//! override. Resources merge by key and items by `(path, category, key)`; later layers win.
//! Resolution never fails: patches that point at something a lower layer no longer has are
//! skipped and reported as warnings, so a changed game default cannot stop a server.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::{
    ArchiveFolder, ConfigItem, ContentType, Definition, ItemId, ItemPatch, LaunchPatch, LaunchStep,
    ModSpec, PerSystem, PortRole, PortSpec, ProfileOverlay, QueryProtocol, QuerySpec,
    ReadinessCheck, ReadinessSpec, Requirements, Resource, ResourceType, StepStop, StopMethod,
    StopSpec,
};
use crate::placeholders::{Placeholder, Template};
use crate::values::ValueSpec;
use crate::variables::{Variable, fill_step};

/// The layer a value came from.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// The game's default definition.
    GameDefault,
    /// A shared profile the server inherits from.
    SharedProfile,
    /// The server's own override profile.
    ServerOverride,
}

/// A config item with the layer that set it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedItem {
    /// Effective item.
    pub item: ConfigItem,
    /// Layer that set it.
    pub provenance: Layer,
    /// The game leaves the item out while a value of the user in it is empty. A fixed value has
    /// none, so `item` carries the mark only while its value does.
    #[serde(skip)]
    marked: bool,
}

/// A resource with provenance for itself and each item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedResource {
    /// Resource key.
    pub key: String,
    /// Resource role.
    pub kind: ResourceType,
    /// Content format.
    pub content: ContentType,
    /// Relative path on Windows hosts.
    pub path_windows: Option<String>,
    /// Relative path on Linux hosts.
    pub path_linux: Option<String>,
    /// Merge into the existing file.
    pub load_existing: bool,
    /// Changes need a restart.
    pub restart_required: bool,
    /// Layer that defined the resource.
    pub provenance: Layer,
    /// Layer that set the Windows path.
    pub path_windows_provenance: Layer,
    /// Layer that set the Linux path.
    pub path_linux_provenance: Layer,
    /// Effective items.
    pub items: Vec<ResolvedItem>,
}

impl ResolvedResource {
    fn from_resource(res: &Resource, layer: Layer) -> Self {
        Self {
            key: res.key.clone(),
            kind: res.kind,
            content: res.content,
            path_windows: res.path_windows.clone(),
            path_linux: res.path_linux.clone(),
            load_existing: res.load_existing,
            restart_required: res.restart_required,
            provenance: layer,
            path_windows_provenance: layer,
            path_linux_provenance: layer,
            items: res
                .items
                .iter()
                .map(|item| ResolvedItem {
                    marked: item.omit_when_empty,
                    item: item.clone(),
                    provenance: layer,
                })
                .collect(),
        }
    }

    /// The resource without provenance.
    pub fn to_resource(&self) -> Resource {
        Resource {
            key: self.key.clone(),
            kind: self.kind,
            content: self.content,
            path_windows: self.path_windows.clone(),
            path_linux: self.path_linux.clone(),
            load_existing: self.load_existing,
            restart_required: self.restart_required,
            items: self.items.iter().map(|i| i.item.clone()).collect(),
        }
    }
}

/// Layer of each launch option toggle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OptionProvenance {
    /// Option key.
    pub key: String,
    /// Layer that last set `enabled`.
    pub provenance: Layer,
}

/// A launch step with provenance for overlay-controlled parts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedLaunchStep {
    /// Effective step.
    pub step: LaunchStep,
    /// Layer that defined the step.
    pub provenance: Layer,
    /// Layer that set the program, its interpreter and the interpreter options.
    pub program_provenance: Layer,
    /// Layer that set the arguments.
    pub args_provenance: Layer,
    /// Layer that set each environment variable.
    pub env_provenance: BTreeMap<String, Layer>,
    /// Provenance of each option's enabled state, in option order.
    pub options: Vec<OptionProvenance>,
    /// Layer that set the extra args.
    pub extra_args_provenance: Layer,
    /// Layer that set how the step is asked to stop.
    pub stop_provenance: Layer,
}

impl ResolvedLaunchStep {
    fn new(step: LaunchStep, layer: Layer) -> Self {
        Self {
            provenance: layer,
            program_provenance: layer,
            args_provenance: layer,
            env_provenance: step.env.keys().map(|name| (name.clone(), layer)).collect(),
            options: step
                .options
                .iter()
                .map(|o| OptionProvenance {
                    key: o.key.clone(),
                    provenance: layer,
                })
                .collect(),
            extra_args_provenance: layer,
            stop_provenance: layer,
            step,
        }
    }

    /// Applies everything but `remove` and `define`; returns the options the step lacks.
    fn patch(&mut self, patch: &LaunchPatch, layer: Layer) -> Vec<String> {
        if let Some(program) = &patch.program {
            self.step.executable.clone_from(&program.executable);
            self.step.working_dir.clone_from(&program.working_dir);
            self.step.interpreter = program.interpreter;
            self.step
                .interpreter_args
                .clone_from(&program.interpreter_args);
            self.program_provenance = layer;
        }
        if let Some(args) = &patch.args {
            self.step.args.clone_from(args);
            self.args_provenance = layer;
        }
        for (name, value) in &patch.env {
            if let Some(value) = value {
                self.step.env.insert(name.clone(), value.clone());
                self.env_provenance.insert(name.clone(), layer);
            } else {
                self.step.env.remove(name);
                self.env_provenance.remove(name);
            }
        }
        let mut unknown = Vec::new();
        for (key, enabled) in &patch.options {
            let option = self.step.options.iter_mut().find(|o| &o.key == key);
            let source = self.options.iter_mut().find(|o| &o.key == key);
            if let (Some(option), Some(source)) = (option, source) {
                option.enabled = *enabled;
                source.provenance = layer;
            } else {
                unknown.push(format!("{}.{key}", patch.step));
            }
        }
        if let Some(extra) = &patch.extra_args {
            self.step.extra_args.clone_from(extra);
            self.extra_args_provenance = layer;
        }
        if let Some(primary) = patch.primary {
            self.step.primary = Some(primary);
        }
        if let Some(stop) = &patch.stop {
            self.step.stop = Some(stop.clone()).filter(|stop| *stop != StepStop::default());
            self.stop_provenance = layer;
        }
        unknown
    }
}

/// Something a layer removed, kept so previews can show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Removal {
    /// Resource key.
    pub resource: String,
    /// Item identity, or `None` when the whole resource was removed.
    pub item: Option<ItemId>,
    /// Layer that removed it.
    pub by: Layer,
}

/// A launch step a layer removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StepRemoval {
    /// Launch step key.
    pub step: String,
    /// Layer that removed it.
    pub by: Layer,
}

/// Kind of a [`ResolveWarning`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarningCode {
    /// The patched or removed resource does not exist in lower layers.
    UnknownResource,
    /// The removed item does not exist in lower layers.
    UnknownItem,
    /// A `define` names a resource that already exists; the definition is ignored.
    RedefineIgnored,
    /// An item patch has neither a value nor `remove`.
    MissingValue,
    /// The patched or removed launch step does not exist.
    UnknownStep,
    /// The toggled launch option does not exist.
    UnknownOption,
    /// A `define` names a launch step that already exists; the definition replaced it.
    StepReplaced,
    /// A readiness check or query names a port role the game does not have.
    UnknownPort,
    /// A query check without a query; the check was dropped.
    CheckWithoutQuery,
    /// The variable does not exist.
    UnknownVariable,
    /// The definition does not offer the value of the variable; the one below it applies.
    ValueNotOffered,
}

/// A patch that resolution skipped, or one that hides something of a lower layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolveWarning {
    /// Layer of the patch.
    pub layer: Layer,
    /// What went wrong.
    pub code: WarningCode,
    /// What the patch targeted.
    pub target: String,
}

/// A variable with the value the layers give it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedVariable {
    /// What the game default says about it.
    pub spec: Variable,
    /// Effective value.
    pub value: String,
    /// Layer that set the value.
    pub provenance: Layer,
}

/// The effective definition with provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Resolved {
    /// Schema version of the game default.
    pub schema_version: u16,
    /// Effective resources.
    pub resources: Vec<ResolvedResource>,
    /// Effective launch steps.
    pub launch: Vec<ResolvedLaunchStep>,
    /// Effective stop spec.
    pub stop: StopSpec,
    /// Layer that set the stop method, its command and its signal.
    pub stop_method_provenance: Layer,
    /// Layer that set the graceful stop timeout.
    pub stop_timeout_provenance: Layer,
    /// Effective readiness spec.
    pub readiness: ReadinessSpec,
    /// Layer that set the stall timeout.
    pub stall_timeout_provenance: Layer,
    /// Layer that set the readiness checks.
    pub readiness_checks_provenance: Layer,
    /// Effective query spec.
    pub query: Option<QuerySpec>,
    /// Layer that set the query spec.
    pub query_provenance: Layer,
    /// Port spec (game default only).
    pub ports: PortSpec,
    /// Host prerequisites (game default only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<Requirements>,
    /// Mod support (game default only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mods: Option<ModSpec>,
    /// Folder of the server files inside an archive (game default only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_folder: Option<ArchiveFolder>,
    /// The user profile of the game; never overridden.
    pub profile_folder: Option<PerSystem>,
    /// Steam branch of the server files; never overridden.
    pub steam_branch: Option<PerSystem>,
    /// Whether Woven keeps the Steam client library in the home folder of the game.
    pub steam_client: bool,
    /// What the game needs of the values of a server (game default only).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<Placeholder, ValueSpec>,
    /// The variables by name. Their values are already in the resources and launch steps.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, ResolvedVariable>,
    /// Effective backup spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<crate::backup::BackupSpec>,
    /// Layer that set the backup spec.
    pub backup_provenance: Layer,
    /// Resources and items that later layers removed.
    pub removals: Vec<Removal>,
    /// Launch steps that later layers removed.
    pub step_removals: Vec<StepRemoval>,
    /// Patches that were skipped.
    pub warnings: Vec<ResolveWarning>,
}

impl Resolved {
    /// The effective definition without provenance, as Woven receives and re-validates it. It
    /// declares only the variables that nobody gave a value yet, and no such definition starts.
    ///
    /// A launch option that is left out because its variable is empty is not in it.
    pub fn to_definition(&self) -> Definition {
        let mut definition = self.without_variables();
        let empty = |name: &str| {
            let variable = self.variables.get(name);
            variable.is_some_and(|v| v.spec.optional && v.value.is_empty())
        };
        for option in definition.launch.iter_mut().flat_map(|s| &mut s.options) {
            // Whether it stays depends on the values of the server from here on.
            option.omit_when_empty &= option.args.iter().any(Template::has_user_value)
                || option.args.iter().flat_map(Template::variables).any(empty);
        }
        for step in &mut definition.launch {
            step.options.retain(|option| {
                let mut used = option.args.iter().flat_map(Template::variables);
                !(option.omit_when_empty && used.any(empty))
            });
        }
        let open: BTreeSet<&str> = definition.used_variables().collect();
        let left = self
            .variables
            .iter()
            .filter(|(name, variable)| variable.value.is_empty() && open.contains(name.as_str()));
        let left = left
            .map(|(name, variable)| (name.clone(), variable.spec.clone()))
            .collect();
        definition.variables = left;
        definition
    }

    /// The variables the game needs and no layer sets. One that no template uses any more,
    /// because a profile replaced it, is not needed.
    pub fn missing_variables(&self) -> BTreeMap<String, Variable> {
        let mut left = self.to_definition().variables;
        left.retain(|_, variable| variable.required);
        left
    }

    fn without_variables(&self) -> Definition {
        Definition {
            schema_version: self.schema_version,
            resources: self
                .resources
                .iter()
                .map(ResolvedResource::to_resource)
                .collect(),
            launch: self.launch.iter().map(|s| s.step.clone()).collect(),
            stop: self.stop.clone(),
            readiness: self.readiness.clone(),
            query: self.query,
            ports: self.ports.clone(),
            requires: self.requires,
            mods: self.mods.clone(),
            backup: self.backup.clone(),
            archive_folder: self.archive_folder.clone(),
            profile_folder: self.profile_folder.clone(),
            // The install names it, so hosts of every version take the definition.
            steam_branch: None,
            steam_client: self.steam_client,
            values: self.values.clone(),
            variables: BTreeMap::new(),
        }
    }

    fn fill_variables(&mut self) {
        let values: BTreeMap<String, String> = self
            .variables
            .iter()
            .map(|(name, variable)| (name.clone(), variable.value.clone()))
            .collect();
        for resource in &mut self.resources {
            for item in &mut resource.items {
                item.item.value.fill(&values);
            }
        }
        for step in &mut self.launch {
            fill_step(&mut step.step, &values);
        }
    }
}

/// Resolves the effective definition: game default, then shared profile, then server override.
#[allow(clippy::too_many_lines)] // One literal with a provenance per field.
pub fn resolve(
    game_default: &Definition,
    shared_profile: Option<&ProfileOverlay>,
    server_override: &ProfileOverlay,
) -> Resolved {
    let base = Layer::GameDefault;
    let mut out = Resolved {
        schema_version: game_default.schema_version,
        resources: game_default
            .resources
            .iter()
            .map(|r| ResolvedResource::from_resource(r, base))
            .collect(),
        launch: game_default
            .launch
            .iter()
            .map(|step| ResolvedLaunchStep::new(step.clone(), base))
            .collect(),
        stop: game_default.stop.clone(),
        stop_method_provenance: base,
        stop_timeout_provenance: base,
        readiness: game_default.readiness.clone(),
        stall_timeout_provenance: base,
        readiness_checks_provenance: base,
        query: game_default.query,
        query_provenance: base,
        ports: game_default.ports.clone(),
        requires: game_default.requires,
        mods: game_default.mods.clone(),
        archive_folder: game_default.archive_folder.clone(),
        profile_folder: game_default.profile_folder.clone(),
        steam_branch: game_default.steam_branch.clone(),
        steam_client: game_default.steam_client,
        values: game_default.values.clone(),
        variables: game_default
            .variables
            .iter()
            .map(|(name, spec)| {
                let variable = ResolvedVariable {
                    spec: spec.clone(),
                    value: spec.default.clone(),
                    provenance: base,
                };
                (name.clone(), variable)
            })
            .collect(),
        backup: game_default.backup.clone(),
        backup_provenance: base,
        removals: Vec::new(),
        step_removals: Vec::new(),
        warnings: Vec::new(),
    };
    if let Some(shared) = shared_profile {
        apply_overlay(&mut out, shared, Layer::SharedProfile);
    }
    apply_overlay(&mut out, server_override, Layer::ServerOverride);
    out.fill_variables();
    out.drop_dangling();
    out
}

fn apply_overlay(out: &mut Resolved, overlay: &ProfileOverlay, layer: Layer) {
    for (name, value) in &overlay.variables {
        match out.variables.get_mut(name) {
            Some(variable) if variable.spec.takes(value) => {
                variable.value.clone_from(value);
                variable.provenance = layer;
            }
            Some(_) => out.warn(layer, WarningCode::ValueNotOffered, name),
            None => out.warn(layer, WarningCode::UnknownVariable, name),
        }
    }
    for patch in &overlay.resources {
        let index = out.resources.iter().position(|r| r.key == patch.key);
        if patch.remove {
            if let Some(i) = index {
                out.resources.remove(i);
                out.removals.push(Removal {
                    resource: patch.key.clone(),
                    item: None,
                    by: layer,
                });
            } else {
                out.warn(layer, WarningCode::UnknownResource, &patch.key);
            }
            continue;
        }
        let index = match (index, &patch.define) {
            (Some(i), None) => i,
            (Some(i), Some(_)) => {
                out.warn(layer, WarningCode::RedefineIgnored, &patch.key);
                i
            }
            (None, Some(file)) => {
                let res = Resource::from_file(patch.key.clone(), file);
                out.resources
                    .push(ResolvedResource::from_resource(&res, layer));
                out.resources.len() - 1
            }
            (None, None) => {
                out.warn(layer, WarningCode::UnknownResource, &patch.key);
                continue;
            }
        };
        let resource = &mut out.resources[index];
        if let Some(path) = &patch.path_windows {
            resource.path_windows = Some(path.clone());
            resource.path_windows_provenance = layer;
        }
        if let Some(path) = &patch.path_linux {
            resource.path_linux = Some(path.clone());
            resource.path_linux_provenance = layer;
        }
        let (removals, warnings) = apply_items(&mut out.resources[index], &patch.items, layer);
        out.removals.extend(removals);
        out.warnings.extend(warnings);
    }

    for patch in &overlay.launch {
        apply_launch(out, patch, layer);
    }

    if let Some(readiness) = &overlay.readiness {
        if let Some(secs) = readiness.stall_timeout_secs {
            out.readiness.stall_timeout_secs = secs;
            out.stall_timeout_provenance = layer;
        }
        if let Some(checks) = &readiness.checks {
            let (known, unknown) = checks.iter().cloned().partition(|check| match check {
                ReadinessCheck::Port { role } => out.has_port(*role),
                _ => true,
            });
            out.readiness.checks = known;
            out.readiness_checks_provenance = layer;
            let unknown: Vec<ReadinessCheck> = unknown;
            for _ in unknown {
                out.warn(layer, WarningCode::UnknownPort, "readiness.checks");
            }
        }
    }
    if let Some(stop) = &overlay.stop {
        if let Some(method) = stop.method {
            out.stop.method = method;
            // The command belongs to the method, so the inherited one goes with it.
            out.stop.command = stop
                .command
                .clone()
                .filter(|_| method != StopMethod::Signal);
            out.stop.before.clone_from(&stop.before);
            out.stop.wait_secs = stop.wait_secs;
            out.stop.signal = stop
                .signal
                .filter(|_| method != StopMethod::Stdin)
                .unwrap_or_default();
            out.stop_method_provenance = layer;
        }
        if let Some(secs) = stop.graceful_timeout_secs {
            out.stop.graceful_timeout_secs = secs;
            out.stop_timeout_provenance = layer;
        }
    }
    if let Some(query) = overlay.query {
        if query.protocol == QueryProtocol::None || out.has_port(query.port_role) {
            out.query = Some(query);
            out.query_provenance = layer;
        } else {
            out.warn(layer, WarningCode::UnknownPort, "query");
        }
    }
    if let Some(backup) = &overlay.backup {
        out.backup = Some(backup.clone());
        out.backup_provenance = layer;
    }
}

fn apply_launch(out: &mut Resolved, patch: &LaunchPatch, layer: Layer) {
    let mut index = out.launch.iter().position(|s| s.step.key == patch.step);
    if patch.remove {
        if let Some(i) = index {
            out.launch.remove(i);
            out.step_removals.push(StepRemoval {
                step: patch.step.clone(),
                by: layer,
            });
        } else {
            out.warn(layer, WarningCode::UnknownStep, &patch.step);
        }
        return;
    }
    if let Some(define) = &patch.define {
        let step = ResolvedLaunchStep::new(define.to_step(patch.step.clone()), layer);
        if let Some(i) = index {
            // A program an admin chose stays the one that runs, also when a lower layer gets
            // a step with the same key later.
            out.launch[i] = step;
            out.warn(layer, WarningCode::StepReplaced, &patch.step);
        } else {
            out.launch.push(step);
            index = Some(out.launch.len() - 1);
        }
    }
    let Some(i) = index else {
        out.warn(layer, WarningCode::UnknownStep, &patch.step);
        return;
    };
    for target in out.launch[i].patch(patch, layer) {
        out.warn(layer, WarningCode::UnknownOption, &target);
    }
}

impl Resolved {
    /// No layer changes the ports, so the game default's are final.
    fn has_port(&self, role: PortRole) -> bool {
        self.ports.ports.iter().any(|p| p.role == role)
    }

    /// Drops what a later layer refers to and no layer has any more. References of the game
    /// default stay, so validation reports them, and so does a backup of nothing but missing
    /// resources.
    fn drop_dangling(&mut self) {
        let base = Layer::GameDefault;
        let layer = self.query_provenance.max(self.readiness_checks_provenance);
        let has_query = self
            .query
            .is_some_and(|q| q.protocol != QueryProtocol::None);
        let checks = &mut self.readiness.checks;
        if layer != base && !has_query && checks.contains(&ReadinessCheck::Query) {
            checks.retain(|check| *check != ReadinessCheck::Query);
            self.warn(layer, WarningCode::CheckWithoutQuery, "readiness.checks");
        }
        let layer = self.backup_provenance;
        if layer != base
            && let Some(backup) = &mut self.backup
        {
            let known = |key: &String| self.resources.iter().any(|r| r.key == *key);
            let (keep, unknown): (Vec<_>, Vec<_>) = std::mem::take(&mut backup.include)
                .into_iter()
                .partition(known);
            // An empty list would mean every save and configuration file.
            if keep.is_empty() && !unknown.is_empty() {
                backup.include = unknown;
                return;
            }
            backup.include = keep;
            for key in unknown {
                self.warn(layer, WarningCode::UnknownResource, &key);
            }
        }
    }

    fn warn(&mut self, layer: Layer, code: WarningCode, target: &str) {
        self.warnings.push(ResolveWarning {
            layer,
            code,
            target: target.to_owned(),
        });
    }
}

/// Applies item patches to one resource. Patches with the same identity form a group that
/// replaces the inherited group in place (or is appended when new).
fn apply_items(
    res: &mut ResolvedResource,
    patches: &[ItemPatch],
    layer: Layer,
) -> (Vec<Removal>, Vec<ResolveWarning>) {
    let mut removals = Vec::new();
    let mut warnings = Vec::new();
    let mut groups: Vec<(ItemId, Vec<&ItemPatch>)> = Vec::new();
    for patch in patches {
        let id = patch.id();
        match groups.iter_mut().find(|(g, _)| *g == id) {
            Some((_, members)) => members.push(patch),
            None => groups.push((id, vec![patch])),
        }
    }

    for (id, members) in groups {
        let first = res.items.iter().position(|i| i.item.id() == id);
        if members.iter().any(|p| p.remove) {
            if first.is_some() {
                res.items.retain(|i| i.item.id() != id);
                removals.push(Removal {
                    resource: res.key.clone(),
                    item: Some(id),
                    by: layer,
                });
            } else {
                warnings.push(ResolveWarning {
                    layer,
                    code: WarningCode::UnknownItem,
                    target: format!("{}/{id}", res.key),
                });
            }
            continue;
        }
        let inherited_name = first.and_then(|i| res.items[i].item.friendly_name.clone());
        let marked = res.items.iter().any(|i| i.marked && i.item.id() == id);
        let mut replacement = Vec::with_capacity(members.len());
        for patch in members {
            let Some(value) = &patch.value else {
                warnings.push(ResolveWarning {
                    layer,
                    code: WarningCode::MissingValue,
                    target: format!("{}/{id}", res.key),
                });
                continue;
            };
            replacement.push(ResolvedItem {
                item: ConfigItem {
                    path: patch.path.clone(),
                    category: patch.category.clone(),
                    key: patch.key.clone(),
                    value: value.clone(),
                    duplicate_key: patch.duplicate_key,
                    friendly_name: patch
                        .friendly_name
                        .clone()
                        .or_else(|| inherited_name.clone()),
                    omit_when_empty: marked && value.has_user_value(),
                },
                provenance: layer,
                marked,
            });
        }
        if replacement.is_empty() {
            continue;
        }
        match first {
            Some(at) => {
                res.items.retain(|i| i.item.id() != id);
                res.items.splice(at..at, replacement);
            }
            None => res.items.extend(replacement),
        }
    }
    (removals, warnings)
}
