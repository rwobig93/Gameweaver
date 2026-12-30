//! The overlay that turns one definition into another, and overlays folded into one.
//!
//! When the owner of a game default changes, what the old default said differently must stay in
//! force for the servers of the game. [`overlay_between`] expresses it as a layer above the new
//! default and names what a layer cannot express; [`ProfileOverlay::with_beneath`] puts it under
//! an overlay that already exists.

use std::collections::{BTreeMap, BTreeSet};

use crate::launch::launch_order;
use crate::model::{
    ConfigItem, Definition, ItemId, ItemPatch, LaunchPatch, LaunchStep, Os, PortRole,
    ProfileOverlay, ProgramPatch, QueryProtocol, QuerySpec, ReadinessPatch, Resource, ResourceFile,
    ResourcePatch, StepDefinition, StepStop, StopPatch, StopSignal,
};
use crate::resolve::resolve;

/// A difference between two definitions that no overlay expresses.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Difference {
    /// Location in the definition, for example `resources.world.path_linux`.
    pub location: String,
    /// What takes effect instead.
    pub message: String,
}

impl Difference {
    fn new(location: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            location: location.into(),
            message: message.into(),
        }
    }
}

/// The differences between two definitions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// The differences an overlay expresses.
    pub overlay: ProfileOverlay,
    /// The others.
    pub lost: Vec<Difference>,
}

/// The overlay that makes `base` resolve to `target`, and what it cannot express.
///
/// The order of config items and labels that only `base` has are not differences.
pub fn overlay_between(base: &Definition, target: &Definition) -> Kept {
    let mut lost = Vec::new();
    let mut overlay = ProfileOverlay::default();
    let mut fixed = BTreeMap::new();
    for (name, variable) in &target.variables {
        let value = &variable.default;
        match base.variables.get(name) {
            Some(now) if now.default == *value => {}
            Some(now) if now.takes(value) => {
                overlay.variables.insert(name.clone(), value.clone());
            }
            Some(now) if value.is_empty() => lost.push(Difference::new(
                format!("variables.{name}"),
                format!("no longer asked for; the default `{}` applies", now.default),
            )),
            None if value.is_empty() => lost.push(Difference::new(
                format!("variables.{name}"),
                "no longer declared; write its value where it is used",
            )),
            _ => {
                fixed.insert(name.clone(), value.clone());
                lost.push(Difference::new(
                    format!("variables.{name}"),
                    format!("no longer a choice of the user; `{value}` stays"),
                ));
            }
        }
    }
    let mut target = target.clone();
    target.fill_variables(&fixed);
    let target = &target;
    for old in &base.resources {
        let patch = match target.resource(&old.key) {
            Some(new) => resource_patch(old, new, &mut lost),
            None => Some(ResourcePatch {
                key: old.key.clone(),
                remove: true,
                ..ResourcePatch::default()
            }),
        };
        overlay.resources.extend(patch);
    }
    for new in &target.resources {
        if base.resource(&new.key).is_none() {
            overlay.resources.push(ResourcePatch {
                key: new.key.clone(),
                define: Some(file_of(new)),
                items: items_as_patches(new),
                ..ResourcePatch::default()
            });
        }
    }

    let find_step = |def: &Definition, key: &str| def.launch.iter().find(|s| s.key == key).cloned();
    for old in &base.launch {
        let patch = match find_step(target, &old.key) {
            Some(new) => step_patch(old, &new),
            None => Some(LaunchPatch {
                step: old.key.clone(),
                remove: true,
                ..LaunchPatch::default()
            }),
        };
        overlay.launch.extend(patch);
    }
    for new in &target.launch {
        if find_step(base, &new.key).is_none() {
            overlay.launch.push(defined_step(new));
        }
    }

    let readiness = ReadinessPatch {
        stall_timeout_secs: (base.readiness.stall_timeout_secs
            != target.readiness.stall_timeout_secs)
            .then_some(target.readiness.stall_timeout_secs),
        checks: (base.readiness.checks != target.readiness.checks)
            .then(|| target.readiness.checks.clone()),
    };
    overlay.readiness = (readiness != ReadinessPatch::default()).then_some(readiness);

    let (old, new) = (&base.stop, &target.stop);
    let method = old.method != new.method
        || old.command != new.command
        || old.signal != new.signal
        || old.before != new.before
        || old.wait_secs != new.wait_secs;
    let stop = StopPatch {
        method: method.then_some(new.method),
        command: new.command.clone().filter(|_| method),
        before: if method {
            new.before.clone()
        } else {
            Vec::new()
        },
        wait_secs: if method { new.wait_secs } else { 0 },
        signal: (method && new.signal != StopSignal::default()).then_some(new.signal),
        graceful_timeout_secs: (old.graceful_timeout_secs != new.graceful_timeout_secs)
            .then_some(new.graceful_timeout_secs),
    };
    overlay.stop = (stop != StopPatch::default()).then_some(stop);

    let off = |query: Option<QuerySpec>| query.filter(|q| q.protocol != QueryProtocol::None);
    if off(base.query) != off(target.query) {
        overlay.query = Some(off(target.query).unwrap_or(QuerySpec {
            protocol: QueryProtocol::None,
            port_role: PortRole::Game,
        }));
    }
    let backup = |def: &Definition| def.backup.clone().unwrap_or_default();
    if backup(base) != backup(target) {
        overlay.backup = Some(backup(target));
    }

    if base.ports != target.ports {
        lost.push(Difference::new("ports", "the ports of the game apply"));
    }
    if base.requires.unwrap_or_default() != target.requires.unwrap_or_default() {
        lost.push(Difference::new(
            "requires",
            "the host requirements of the game apply",
        ));
    }
    if base.mods != target.mods {
        lost.push(Difference::new(
            "mods",
            "the mod support of the game applies",
        ));
    }
    if base.archive_folder.clone().unwrap_or_default()
        != target.archive_folder.clone().unwrap_or_default()
    {
        lost.push(Difference::new(
            "archive_folder",
            "the archive folder of the game applies",
        ));
    }
    if base.profile_folder.clone().unwrap_or_default()
        != target.profile_folder.clone().unwrap_or_default()
    {
        lost.push(Difference::new(
            "profile_folder",
            "the profile folder of the game applies",
        ));
    }
    if base.steam_branch.clone().unwrap_or_default()
        != target.steam_branch.clone().unwrap_or_default()
    {
        lost.push(Difference::new(
            "steam_branch",
            "the Steam branch of the game applies",
        ));
    }
    if base.steam_client != target.steam_client {
        lost.push(Difference::new(
            "steam_client",
            "the setting of the game about the Steam client library applies",
        ));
    }
    if base.values != target.values {
        lost.push(Difference::new("values", "the values the game needs apply"));
    }

    let overlay = overlay.normalized();
    let resolved = resolve(base, None, &overlay).to_definition();
    let order = |def: &Definition, os| -> Vec<String> {
        launch_order(def, os)
            .iter()
            .map(|s| s.key.clone())
            .collect()
    };
    if [Os::Windows, Os::Linux]
        .into_iter()
        .any(|os| order(&resolved, os) != order(target, os))
    {
        lost.push(Difference::new(
            "launch",
            "launch steps of equal priority start in the order of the game",
        ));
    }
    Kept { overlay, lost }
}

fn file_of(res: &Resource) -> ResourceFile {
    let Resource {
        key: _,
        kind,
        content,
        path_windows,
        path_linux,
        load_existing,
        restart_required,
        items: _,
    } = res.clone();
    ResourceFile {
        kind,
        content,
        path_windows,
        path_linux,
        load_existing,
        restart_required,
    }
}

fn items_as_patches(res: &Resource) -> Vec<ItemPatch> {
    res.items
        .iter()
        .map(|item| ItemPatch {
            path: item.path.clone(),
            category: item.category.clone(),
            key: item.key.clone(),
            value: Some(item.value.clone()),
            remove: false,
            duplicate_key: item.duplicate_key,
            friendly_name: item.friendly_name.clone(),
        })
        .collect()
}

/// The items of `patches` by identity, in order of first appearance.
fn groups(patches: Vec<ItemPatch>) -> Vec<(ItemId, Vec<ItemPatch>)> {
    let mut at: BTreeMap<ItemId, usize> = BTreeMap::new();
    let mut out: Vec<(ItemId, Vec<ItemPatch>)> = Vec::new();
    for patch in patches {
        let id = patch.id();
        let index = *at.entry(id.clone()).or_insert_with(|| {
            out.push((id, Vec::new()));
            out.len() - 1
        });
        out[index].1.push(patch);
    }
    out
}

fn resource_patch(
    old: &Resource,
    new: &Resource,
    lost: &mut Vec<Difference>,
) -> Option<ResourcePatch> {
    let at = |field: &str| format!("resources.{}.{field}", new.key);
    let mut fixed = |field: &str, same: bool| {
        if !same {
            lost.push(Difference::new(
                at(field),
                format!("the {field} of the game's resource applies"),
            ));
        }
    };
    fixed("kind", old.kind == new.kind);
    fixed("content", old.content == new.content);
    fixed("load_existing", old.load_existing == new.load_existing);
    fixed(
        "restart_required",
        old.restart_required == new.restart_required,
    );
    let mut changed_path = |field: &str, old: &Option<String>, new: &Option<String>| {
        if old == new {
            return None;
        }
        if new.is_none() {
            lost.push(Difference::new(
                at(field),
                "the resource keeps the path of the game",
            ));
        }
        new.clone()
    };
    let path_windows = changed_path("path_windows", &old.path_windows, &new.path_windows);
    let path_linux = changed_path("path_linux", &old.path_linux, &new.path_linux);

    let mut items = Vec::new();
    if old.content == new.content {
        let omits = |resource: &Resource, id: &ItemId| {
            let mut items = resource.items.iter();
            items.any(|i| i.omit_when_empty && i.id() == *id)
        };
        for id in new
            .items
            .iter()
            .map(ConfigItem::id)
            .collect::<BTreeSet<_>>()
        {
            if omits(old, &id) != omits(new, &id) {
                lost.push(Difference::new(
                    format!("resources.{}.items", new.key),
                    format!("the game decides whether `{id}` is left out while its value is empty"),
                ));
            }
        }
        let before: BTreeMap<_, _> = groups(items_as_patches(old)).into_iter().collect();
        let after = groups(items_as_patches(new));
        let present: BTreeSet<ItemId> = after.iter().map(|(id, _)| id.clone()).collect();
        for (id, members) in after {
            // A label of the game that the other definition lacks stays with the item anyway.
            let label = before
                .get(&id)
                .and_then(|old| old.first())
                .and_then(|p| p.friendly_name.clone());
            let labeled: Vec<ItemPatch> = members
                .iter()
                .cloned()
                .map(|mut p| {
                    p.friendly_name = p.friendly_name.or_else(|| label.clone());
                    p
                })
                .collect();
            if before.get(&id) != Some(&labeled) {
                items.extend(members);
            }
        }
        for (id, _) in groups(items_as_patches(old)) {
            if !present.contains(&id) {
                items.push(ItemPatch {
                    path: id.path,
                    category: id.category,
                    key: id.key,
                    remove: true,
                    ..ItemPatch::default()
                });
            }
        }
    } else if !new.items.is_empty() {
        // Values written for one file format are not safe in another.
        lost.push(Difference::new(
            at("items"),
            "the config items of the game apply because the file format differs",
        ));
    }
    let patch = ResourcePatch {
        key: new.key.clone(),
        path_windows,
        path_linux,
        items,
        ..ResourcePatch::default()
    };
    let empty = ResourcePatch {
        key: new.key.clone(),
        ..ResourcePatch::default()
    };
    (patch != empty).then_some(patch)
}

fn defined_step(step: &LaunchStep) -> LaunchPatch {
    LaunchPatch {
        step: step.key.clone(),
        define: Some(Box::new(StepDefinition::of(step))),
        extra_args: (!step.extra_args.is_empty()).then(|| step.extra_args.clone()),
        primary: step.primary.filter(|primary| *primary),
        ..LaunchPatch::default()
    }
}

fn step_patch(old: &LaunchStep, new: &LaunchStep) -> Option<LaunchPatch> {
    let declared = |step: &LaunchStep| {
        let mut options = step.options.clone();
        for option in &mut options {
            option.enabled = false;
        }
        options
    };
    if old.os != new.os
        || old.priority != new.priority
        || old.first_start != new.first_start
        || declared(old) != declared(new)
    {
        return Some(defined_step(new));
    }
    let mut env: BTreeMap<_, _> = new
        .env
        .iter()
        .filter(|(name, value)| old.env.get(*name) != Some(value))
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect();
    env.extend(
        old.env
            .keys()
            .filter(|name| !new.env.contains_key(*name))
            .map(|name| (name.clone(), None)),
    );
    let program = |step: &LaunchStep| ProgramPatch {
        executable: step.executable.clone(),
        working_dir: step.working_dir.clone(),
        interpreter: step.interpreter,
        interpreter_args: step.interpreter_args.clone(),
    };
    let patch = LaunchPatch {
        step: new.key.clone(),
        remove: false,
        define: None,
        program: Some(program(new)).filter(|p| *p != program(old)),
        args: (old.args != new.args).then(|| new.args.clone()),
        env,
        options: old
            .options
            .iter()
            .zip(&new.options)
            .filter(|(old, new)| old.enabled != new.enabled)
            .map(|(_, new)| (new.key.clone(), new.enabled))
            .collect(),
        extra_args: (old.extra_args != new.extra_args).then(|| new.extra_args.clone()),
        primary: (old.primary.unwrap_or_default() != new.primary.unwrap_or_default())
            .then(|| new.primary.unwrap_or_default()),
        // A stop that is gone is the default one.
        stop: Some(new.stop.clone().unwrap_or_default())
            .filter(|stop| *stop != old.stop.clone().unwrap_or_default()),
    };
    let empty = LaunchPatch {
        step: new.key.clone(),
        ..LaunchPatch::default()
    };
    (patch != empty).then_some(patch)
}

impl ProfileOverlay {
    /// This overlay with `lower` folded in beneath it: over any base for which `lower` came from
    /// [`overlay_between`], the result resolves like the two layers one after the other.
    pub fn with_beneath(self, lower: Self) -> Kept {
        let mut lost = Vec::new();
        let mut upper: Vec<ResourcePatch> = self.resources;
        let mut resources = Vec::with_capacity(lower.resources.len() + upper.len());
        for beneath in lower.resources {
            resources.push(match upper.iter().position(|p| p.key == beneath.key) {
                Some(at) => merge_resource(beneath, upper.remove(at), &mut lost),
                None => beneath,
            });
        }
        resources.append(&mut upper);

        let mut upper: Vec<LaunchPatch> = self.launch;
        let mut launch = Vec::with_capacity(lower.launch.len() + upper.len());
        for beneath in lower.launch {
            launch.push(match upper.iter().position(|p| p.step == beneath.step) {
                Some(at) => merge_step(beneath, upper.remove(at)),
                None => beneath,
            });
        }
        launch.append(&mut upper);

        let readiness = match (self.readiness, lower.readiness) {
            (Some(top), Some(beneath)) => Some(ReadinessPatch {
                stall_timeout_secs: top.stall_timeout_secs.or(beneath.stall_timeout_secs),
                checks: top.checks.or(beneath.checks),
            }),
            (top, beneath) => top.or(beneath),
        };
        let stop = match (self.stop, lower.stop) {
            (Some(top), Some(beneath)) => {
                let method = if top.method.is_some() { &top } else { &beneath };
                Some(StopPatch {
                    method: method.method,
                    command: method.command.clone(),
                    before: method.before.clone(),
                    wait_secs: method.wait_secs,
                    signal: method.signal,
                    graceful_timeout_secs: top
                        .graceful_timeout_secs
                        .or(beneath.graceful_timeout_secs),
                })
            }
            (top, beneath) => top.or(beneath),
        };
        let overlay = Self {
            schema_version: self.schema_version,
            resources,
            launch,
            readiness,
            stop,
            query: self.query.or(lower.query),
            backup: self.backup.or(lower.backup),
            variables: {
                let mut variables = lower.variables;
                variables.extend(self.variables);
                variables
            },
        };
        Kept {
            overlay: overlay.normalized(),
            lost,
        }
    }
}

fn merge_resource(
    beneath: ResourcePatch,
    mut top: ResourcePatch,
    lost: &mut Vec<Difference>,
) -> ResourcePatch {
    if top.remove {
        return top;
    }
    if beneath.remove {
        let Some(file) = top.define.take() else {
            // The patch had no resource to apply to.
            return beneath;
        };
        lost.push(Difference::new(
            format!("resources.{}", top.key),
            "the game has a resource with this key; its kind, format and other items apply",
        ));
        return ResourcePatch {
            path_windows: file.path_windows,
            path_linux: file.path_linux,
            ..top
        };
    }
    let (mut path_windows, mut path_linux) = (
        top.path_windows.or(beneath.path_windows),
        top.path_linux.or(beneath.path_linux),
    );
    let define = if let Some(mut file) = beneath.define {
        file.path_windows = path_windows.take().or(file.path_windows);
        file.path_linux = path_linux.take().or(file.path_linux);
        Some(file)
    } else if path_windows.is_some() || path_linux.is_some() {
        // The game has the resource, so a definition of it is ignored.
        None
    } else {
        top.define
    };
    let mut upper = groups(top.items);
    let mut items = Vec::new();
    for (id, members) in groups(beneath.items) {
        let Some(at) = upper.iter().position(|(top, _)| *top == id) else {
            items.extend(members);
            continue;
        };
        let label = members.first().and_then(|p| p.friendly_name.clone());
        items.extend(upper.remove(at).1.into_iter().map(|mut patch| {
            if !patch.remove {
                patch.friendly_name = patch.friendly_name.or_else(|| label.clone());
            }
            patch
        }));
    }
    items.extend(upper.into_iter().flat_map(|(_, members)| members));
    ResourcePatch {
        key: top.key,
        remove: false,
        define,
        path_windows,
        path_linux,
        items,
    }
}

fn merge_step(beneath: LaunchPatch, mut top: LaunchPatch) -> LaunchPatch {
    if top.remove || top.define.is_some() {
        return top;
    }
    if beneath.remove {
        return beneath;
    }
    let mut options = beneath.options;
    options.append(&mut top.options);
    let mut merged = LaunchPatch {
        step: top.step,
        remove: false,
        define: beneath.define,
        program: top.program.or(beneath.program),
        args: top.args.or(beneath.args),
        env: beneath.env,
        options,
        extra_args: top.extra_args.or(beneath.extra_args),
        primary: top.primary.or(beneath.primary),
        stop: top.stop.or(beneath.stop),
    };
    merged.env.append(&mut top.env);
    if let Some(define) = &mut merged.define {
        if let Some(program) = merged.program.take() {
            define.executable = program.executable;
            define.working_dir = program.working_dir;
            define.interpreter = program.interpreter;
            define.interpreter_args = program.interpreter_args;
        }
        if let Some(args) = merged.args.take() {
            define.args = args;
        }
        if let Some(stop) = merged.stop.take() {
            define.stop = Some(stop).filter(|stop| *stop != StepStop::default());
        }
        for (name, value) in std::mem::take(&mut merged.env) {
            match value {
                Some(value) => define.env.insert(name, value),
                None => define.env.remove(&name),
            };
        }
    }
    merged
}
