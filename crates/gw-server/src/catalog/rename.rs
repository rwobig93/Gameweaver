//! Carries stored settings over to the new names of a changed entry.
//!
//! A catalog entry records every element it ever renamed ([`Changes`]). A profile that patches
//! an element by its old name would lose the patch, so the patches move along. Only elements
//! the previous definition had are followed: a profile's own additions keep their names.

use std::collections::{BTreeMap, HashSet};

use gw_gamedef::{Definition, ItemPatch, LaunchPatch, ProfileOverlay, ResourcePatch};

use super::entry::{Changes, Destination, Element};

/// A profile after its patches moved to the new names.
#[derive(Debug, Default)]
pub struct Carried {
    /// The patches.
    pub overlay: ProfileOverlay,
    /// Patched elements the entry removed; their patches stay and do nothing or stand alone.
    pub removed: Vec<Element>,
    /// New names the profile already had a patch for; that patch wins where both set a value.
    pub taken: Vec<Element>,
}

/// The names of one entry before and after a change of its definition.
pub struct Names<'a> {
    changes: &'a Changes,
    before: HashSet<Element>,
    after: HashSet<Element>,
}

impl<'a> Names<'a> {
    /// The names of `before` and `after`, connected by `changes`.
    pub fn new(changes: &'a Changes, before: &Definition, after: &Definition) -> Self {
        Self {
            changes,
            before: Element::all(before),
            after: Element::all(after),
        }
    }

    /// Where `element` went, when the previous definition had it.
    fn follow(&self, element: &Element) -> Destination {
        if self.before.contains(element) {
            self.changes.destination(element, &self.after)
        } else {
            Destination::Unknown
        }
    }

    /// The new key of a resource or launch step; the old one when it has none.
    fn key(&self, element: &Element) -> String {
        let name = match self.follow(element) {
            Destination::Present(new) => new,
            Destination::Removed | Destination::Unknown => element.clone(),
        };
        match name {
            Element::Resource { key } | Element::Step { key } => key,
            Element::Item { resource, .. } => resource,
            Element::Option { step, .. } => step,
        }
    }

    fn resource(&self, mut patch: ResourcePatch, out: &mut Carried) -> ResourcePatch {
        let from = Element::Resource {
            key: patch.key.clone(),
        };
        if self.follow(&from) == Destination::Removed {
            out.removed.push(from.clone());
        }
        let own: HashSet<_> = patch.items.iter().map(ItemPatch::id).collect();
        let mut items = Vec::with_capacity(patch.items.len());
        for mut item in patch.items {
            let id = item.id();
            let old = Element::Item {
                resource: patch.key.clone(),
                item: id.clone().into(),
            };
            match self.follow(&old) {
                Destination::Present(new @ Element::Item { .. }) => {
                    let Element::Item { item: name, .. } = &new else {
                        continue;
                    };
                    (item.path, item.category, item.key) =
                        (name.path.clone(), name.category.clone(), name.key.clone());
                    if item.id() != id && own.contains(&item.id()) {
                        out.taken.push(new);
                        continue;
                    }
                }
                Destination::Removed if !out.removed.contains(&from) => out.removed.push(old),
                _ => {}
            }
            items.push(item);
        }
        patch.items = items;
        patch.key = self.key(&from);
        patch
    }

    fn step(&self, mut patch: LaunchPatch, out: &mut Carried) -> LaunchPatch {
        let from = Element::Step {
            key: patch.step.clone(),
        };
        if self.follow(&from) == Destination::Removed {
            out.removed.push(from.clone());
        }
        // The options of a step this profile defines are its own.
        if patch.define.is_none() {
            let own: HashSet<String> = patch.options.keys().cloned().collect();
            let mut options = BTreeMap::new();
            for (key, enabled) in patch.options {
                let old = Element::Option {
                    step: patch.step.clone(),
                    key: key.clone(),
                };
                let name = match self.follow(&old) {
                    Destination::Present(Element::Option { step, key: new }) => {
                        if new != key && own.contains(&new) {
                            out.taken.push(Element::Option { step, key: new });
                            continue;
                        }
                        new
                    }
                    Destination::Removed if !out.removed.contains(&from) => {
                        out.removed.push(old);
                        key
                    }
                    _ => key,
                };
                options.insert(name, enabled);
            }
            patch.options = options;
        }
        patch.step = self.key(&from);
        patch
    }

    /// `overlay` with its patches at the new names.
    pub fn carry(&self, overlay: ProfileOverlay) -> Carried {
        let mut out = Carried::default();
        let (mut top, mut beneath) = (
            ProfileOverlay {
                resources: Vec::new(),
                launch: Vec::new(),
                ..overlay.clone()
            },
            ProfileOverlay::default(),
        );
        let mut used: HashSet<String> = overlay.resources.iter().map(|p| p.key.clone()).collect();
        for patch in overlay.resources {
            let old = patch.key.clone();
            let patch = self.resource(patch, &mut out);
            if patch.key != old && !used.insert(patch.key.clone()) {
                out.taken.push(Element::Resource {
                    key: patch.key.clone(),
                });
                beneath.resources.push(patch);
            } else {
                top.resources.push(patch);
            }
        }
        let mut used: HashSet<String> = overlay.launch.iter().map(|p| p.step.clone()).collect();
        for patch in overlay.launch {
            let old = patch.step.clone();
            let patch = self.step(patch, &mut out);
            if patch.step != old && !used.insert(patch.step.clone()) {
                out.taken.push(Element::Step {
                    key: patch.step.clone(),
                });
                beneath.launch.push(patch);
            } else {
                top.launch.push(patch);
            }
        }
        if let Some(backup) = &mut top.backup {
            for key in &mut backup.include {
                *key = self.key(&Element::Resource { key: key.clone() });
            }
            let mut seen = HashSet::new();
            backup.include.retain(|key| seen.insert(key.clone()));
            if let Some(quiesce) = &mut backup.quiesce {
                for key in &mut quiesce.steps {
                    *key = self.key(&Element::Step { key: key.clone() });
                }
                let mut seen = HashSet::new();
                quiesce.steps.retain(|key| seen.insert(key.clone()));
            }
        }
        out.overlay = if beneath == ProfileOverlay::default() {
            top.normalized()
        } else {
            top.with_beneath(beneath).overlay
        };
        out
    }

    /// The previous definition with its elements at their new names, so that a comparison with
    /// the next one shows changed values and not renames. A name that is already in use there
    /// stays as it is.
    pub fn renamed(&self, mut before: Definition) -> Definition {
        let free = |new: &Element| !self.before.contains(new);
        for res in &mut before.resources {
            let old_key = res.key.clone();
            for item in &mut res.items {
                let old = Element::Item {
                    resource: old_key.clone(),
                    item: item.id().into(),
                };
                if let Destination::Present(Element::Item {
                    resource,
                    item: new,
                }) = self.follow(&old)
                    && (free(&Element::Item {
                        resource: old_key.clone(),
                        item: new.clone(),
                    }) || resource != old_key)
                {
                    (item.path, item.category, item.key) = (new.path, new.category, new.key);
                }
            }
            let new = self.key(&Element::Resource { key: old_key });
            if free(&Element::Resource { key: new.clone() }) {
                if let Some(backup) = &mut before.backup {
                    for key in backup.include.iter_mut().filter(|key| **key == res.key) {
                        key.clone_from(&new);
                    }
                }
                res.key = new;
            }
        }
        for step in &mut before.launch {
            let old_key = step.key.clone();
            for option in &mut step.options {
                let old = Element::Option {
                    step: old_key.clone(),
                    key: option.key.clone(),
                };
                if let Destination::Present(Element::Option { key, .. }) = self.follow(&old)
                    && free(&Element::Option {
                        step: old_key.clone(),
                        key: key.clone(),
                    })
                {
                    option.key = key;
                }
            }
            let new = self.key(&Element::Step { key: old_key });
            if free(&Element::Step { key: new.clone() }) {
                step.key = new;
            }
        }
        before
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use gw_gamedef::{Layer, resolve};
    use serde_json::{Value, json};

    use super::*;

    fn definition(resource: &str, item: &str, step: &str, option: &str) -> Definition {
        Definition::from_json(
            &json!({
                "schema_version": 1,
                "resources": [{
                    "key": resource, "kind": "config_file", "content": "ini", "path_linux": "a.ini",
                    "items": [{ "category": "S", "key": item, "value": "default" }]
                }],
                "launch": [{
                    "key": step, "executable": "bin/server",
                    "options": [{ "key": option, "args": ["-log"] }]
                }]
            })
            .to_string(),
        )
        .expect("definition")
    }

    fn overlay(document: &Value) -> ProfileOverlay {
        ProfileOverlay::from_json(&document.to_string()).expect("overlay")
    }

    fn changes() -> Changes {
        serde_json::from_value(json!({ "renamed": [
            { "type": "resource", "key": "b", "renamed_from": "a" },
            { "type": "resource", "key": "c", "renamed_from": "b" },
            { "type": "item", "resource": "c", "item": { "category": "S", "key": "New" },
              "renamed_from": { "category": "S", "key": "Old" } },
            { "type": "step", "key": "run", "renamed_from": "start" },
            { "type": "option", "step": "run", "key": "logs", "renamed_from": "log" }
        ] }))
        .expect("changes")
    }

    #[test]
    fn patches_follow_a_chain_of_renames() {
        let (old, new) = (
            definition("a", "Old", "start", "log"),
            definition("c", "New", "run", "logs"),
        );
        let changes = changes();
        let names = Names::new(&changes, &old, &new);
        let stored = overlay(&json!({
            "schema_version": 2,
            "resources": [{ "key": "a", "path_linux": "b.ini",
                "items": [{ "category": "S", "key": "Old", "value": "mine" },
                          { "category": "S", "key": "Added", "value": "1" }] }],
            "launch": [{ "step": "start", "options": { "log": true }, "args": ["-x"] }],
            "backup": { "include": ["a"] }
        }));
        let carried = names.carry(stored.clone());
        assert!(carried.removed.is_empty() && carried.taken.is_empty());
        let resolved = resolve(&new, None, &carried.overlay);
        assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);
        let item = &resolved.resources[0].items[0];
        assert_eq!(item.item.value.as_str(), "mine");
        assert_eq!(item.provenance, Layer::ServerOverride);
        assert!(resolved.launch[0].step.options[0].enabled);
        // The effective configuration is the old one at the new names.
        assert_eq!(
            resolved.to_definition(),
            names.renamed(resolve(&old, None, &stored).to_definition())
        );
        assert_eq!(names.renamed(old), new);
    }

    #[test]
    fn own_additions_with_an_old_name_stay() {
        let (old, new) = (
            definition("b", "Old", "start", "log"),
            definition("c", "New", "run", "logs"),
        );
        let changes = changes();
        let own = overlay(&json!({ "schema_version": 1, "resources": [{
            "key": "a", "define": { "kind": "config_file", "content": "raw", "path_linux": "x" }
        }] }));
        let carried = Names::new(&changes, &old, &new).carry(own.clone());
        assert_eq!(carried.overlay, own);
    }

    #[test]
    fn a_taken_name_keeps_its_own_values() {
        let (old, new) = (
            definition("a", "Old", "start", "log"),
            definition("c", "New", "run", "logs"),
        );
        let changes = changes();
        let carried = Names::new(&changes, &old, &new).carry(overlay(&json!({
            "schema_version": 1,
            "resources": [
                { "key": "a", "items": [{ "category": "S", "key": "Old", "value": "old" },
                                        { "category": "S", "key": "Other", "value": "kept" }] },
                { "key": "c", "items": [{ "category": "S", "key": "New", "value": "new" }] }
            ],
            "launch": [{ "step": "start", "options": { "log": true, "logs": false } }]
        })));
        assert_eq!(carried.taken.len(), 2);
        assert_eq!(carried.overlay.resources.len(), 1);
        let resolved = resolve(&new, None, &carried.overlay);
        let values: Vec<_> = resolved.resources[0]
            .items
            .iter()
            .map(|i| i.item.value.as_str().to_owned())
            .collect();
        assert_eq!(values, ["new", "kept"]);
        assert!(!resolved.launch[0].step.options[0].enabled);
    }

    #[test]
    fn a_patch_of_a_removed_element_is_reported_once() {
        let old = definition("a", "Old", "start", "log");
        let changes: Changes = serde_json::from_value(json!({ "removed": [
            { "type": "resource", "key": "a" }, { "type": "option", "step": "start", "key": "log" }
        ] }))
        .expect("changes");
        let mut new = old.clone();
        new.resources.clear();
        new.launch[0].options.clear();
        let carried = Names::new(&changes, &old, &new).carry(overlay(&json!({
            "schema_version": 1,
            "resources": [{ "key": "a",
                "items": [{ "category": "S", "key": "Old", "value": "x" }] }],
            "launch": [{ "step": "start", "options": { "log": true } }]
        })));
        assert_eq!(carried.removed.len(), 2, "{:?}", carried.removed);
    }
}
