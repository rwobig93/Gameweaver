//! Layered profile resolution with provenance.
//!
//! Layers apply in order: game default, then the optional shared profile, then the server
//! override. Resources merge by key and items by `(path, category, key)`; later layers win.
//! Resolution never fails: patches that point at something a lower layer no longer has are
//! skipped and reported as warnings, so a changed game default cannot stop a server.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::{
    ConfigItem, ContentType, Definition, ItemId, ItemPatch, LaunchStep, ModSpec, PortSpec,
    ProfileOverlay, QuerySpec, ReadinessSpec, Requirements, Resource, ResourceType, StopSpec,
};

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
            items: res
                .items
                .iter()
                .map(|item| ResolvedItem {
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
    /// Effective step (options toggled, extra args replaced).
    pub step: LaunchStep,
    /// Provenance of each option's enabled state, in option order.
    pub options: Vec<OptionProvenance>,
    /// Layer that set the extra args.
    pub extra_args_provenance: Layer,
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

/// Kind of a skipped patch.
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
    /// The patched launch step does not exist.
    UnknownStep,
    /// The toggled launch option does not exist.
    UnknownOption,
}

/// A patch that resolution skipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolveWarning {
    /// Layer of the patch.
    pub layer: Layer,
    /// What went wrong.
    pub code: WarningCode,
    /// What the patch targeted.
    pub target: String,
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
    /// Stop spec (game default only).
    pub stop: StopSpec,
    /// Effective readiness spec.
    pub readiness: ReadinessSpec,
    /// Layer that set the stall timeout.
    pub stall_timeout_provenance: Layer,
    /// Query spec (game default only).
    pub query: Option<QuerySpec>,
    /// Port spec (game default only).
    pub ports: PortSpec,
    /// Host prerequisites (game default only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<Requirements>,
    /// Mod support (game default only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mods: Option<ModSpec>,
    /// Backup spec (game default only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<crate::backup::BackupSpec>,
    /// What later layers removed.
    pub removals: Vec<Removal>,
    /// Patches that were skipped.
    pub warnings: Vec<ResolveWarning>,
}

impl Resolved {
    /// The effective definition without provenance, as Woven receives and re-validates it.
    pub fn to_definition(&self) -> Definition {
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
        }
    }
}

/// Resolves the effective definition: game default, then shared profile, then server override.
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
            .map(|step| ResolvedLaunchStep {
                step: step.clone(),
                options: step
                    .options
                    .iter()
                    .map(|o| OptionProvenance {
                        key: o.key.clone(),
                        provenance: base,
                    })
                    .collect(),
                extra_args_provenance: base,
            })
            .collect(),
        stop: game_default.stop.clone(),
        readiness: game_default.readiness.clone(),
        stall_timeout_provenance: base,
        query: game_default.query,
        ports: game_default.ports.clone(),
        requires: game_default.requires,
        mods: game_default.mods.clone(),
        backup: game_default.backup.clone(),
        removals: Vec::new(),
        warnings: Vec::new(),
    };
    if let Some(shared) = shared_profile {
        apply_overlay(&mut out, shared, Layer::SharedProfile);
    }
    apply_overlay(&mut out, server_override, Layer::ServerOverride);
    out
}

fn apply_overlay(out: &mut Resolved, overlay: &ProfileOverlay, layer: Layer) {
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
        let (removals, warnings) = apply_items(&mut out.resources[index], &patch.items, layer);
        out.removals.extend(removals);
        out.warnings.extend(warnings);
    }

    for patch in &overlay.launch {
        let Some(step) = out.launch.iter_mut().find(|s| s.step.key == patch.step) else {
            out.warn(layer, WarningCode::UnknownStep, &patch.step);
            continue;
        };
        let mut unknown = Vec::new();
        for (key, enabled) in &patch.options {
            let option = step.step.options.iter_mut().find(|o| &o.key == key);
            let source = step.options.iter_mut().find(|o| &o.key == key);
            if let (Some(option), Some(source)) = (option, source) {
                option.enabled = *enabled;
                source.provenance = layer;
            } else {
                unknown.push(format!("{}.{key}", patch.step));
            }
        }
        if let Some(extra) = &patch.extra_args {
            step.step.extra_args.clone_from(extra);
            step.extra_args_provenance = layer;
        }
        if let Some(primary) = patch.primary {
            step.step.primary = Some(primary);
        }
        for target in unknown {
            out.warn(layer, WarningCode::UnknownOption, &target);
        }
    }

    if let Some(secs) = overlay.readiness.and_then(|r| r.stall_timeout_secs) {
        out.readiness.stall_timeout_secs = secs;
        out.stall_timeout_provenance = layer;
    }
}

impl Resolved {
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
                },
                provenance: layer,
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
