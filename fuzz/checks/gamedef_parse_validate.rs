use gw_gamedef::{
    Definition, ProfileOverlay, overlay_between, resolve, validate_definition, validate_overlay,
    validate_relative_path,
};

/// The input is a definition, then a NUL, then an overlay used as shared profile and as override.
pub fn check(data: &[u8]) {
    let (definition, overlay) =
        data.split_at(data.iter().position(|b| *b == 0).unwrap_or(data.len()));
    let (Ok(definition), Ok(overlay)) = (
        std::str::from_utf8(definition),
        std::str::from_utf8(overlay.get(1..).unwrap_or_default()),
    ) else {
        return;
    };
    let overlay = ProfileOverlay::from_json(overlay).ok();
    if let Some(overlay) = &overlay
        && validate_overlay(overlay).is_ok()
    {
        assert_overlay(overlay);
    }
    let Ok(definition) = Definition::from_json(definition) else {
        return;
    };
    if validate_definition(&definition).is_ok() {
        assert_confined(&definition);
    }
    let empty = ProfileOverlay::default();
    let overlay = overlay.as_ref().unwrap_or(&empty);
    let resolved = resolve(&definition, Some(overlay), overlay).to_definition();
    if validate_definition(&resolved).is_ok() {
        assert_confined(&resolved);
    }
    // What the overlay does to the definition can be written down as an overlay again.
    let _ = overlay_between(&definition, &resolved);
    let _ = overlay.clone().with_beneath(overlay.clone());
}

/// A valid definition only names confined paths.
fn assert_confined(definition: &Definition) {
    for resource in &definition.resources {
        for path in [&resource.path_windows, &resource.path_linux]
            .into_iter()
            .flatten()
        {
            assert!(validate_relative_path(path).is_ok(), "{path:?}");
        }
    }
    for step in &definition.launch {
        assert!(validate_relative_path(&step.executable).is_ok());
    }
}

/// A valid overlay only names confined paths, and every program, argument, environment or path
/// it chooses is reported as admin-only.
fn assert_overlay(overlay: &ProfileOverlay) {
    let mut chosen = 0;
    for patch in &overlay.resources {
        for path in [&patch.path_windows, &patch.path_linux]
            .into_iter()
            .flatten()
        {
            assert!(validate_relative_path(path).is_ok(), "{path:?}");
        }
        chosen += usize::from(patch.path_windows.is_some() || patch.path_linux.is_some());
        chosen += usize::from(patch.define.is_some());
    }
    for patch in &overlay.launch {
        let programs = [
            patch.program.as_ref().map(|p| &p.executable),
            patch.define.as_ref().map(|d| &d.executable),
        ];
        for path in programs.into_iter().flatten() {
            assert!(validate_relative_path(path).is_ok(), "{path:?}");
            chosen += 1;
        }
        chosen += usize::from(patch.args.is_some()) + usize::from(!patch.env.is_empty());
    }
    chosen += usize::from(overlay.backup.is_some());
    assert!(overlay.admin_patches().len() >= chosen);
}
