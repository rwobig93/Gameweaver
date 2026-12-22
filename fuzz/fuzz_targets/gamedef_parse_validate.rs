#![no_main]

use gw_gamedef::{
    Definition, ProfileOverlay, resolve, validate_definition, validate_overlay,
    validate_relative_path,
};
use libfuzzer_sys::fuzz_target;

// The input is a definition, then a NUL, then an overlay used as shared profile and as override.
fuzz_target!(|data: &[u8]| {
    let (definition, overlay) =
        data.split_at(data.iter().position(|b| *b == 0).unwrap_or(data.len()));
    let (Ok(definition), Ok(overlay)) = (
        std::str::from_utf8(definition),
        std::str::from_utf8(overlay.get(1..).unwrap_or_default()),
    ) else {
        return;
    };
    let overlay = ProfileOverlay::from_json(overlay).ok();
    if let Some(overlay) = &overlay {
        let _ = validate_overlay(overlay);
    }
    let Ok(definition) = Definition::from_json(definition) else {
        return;
    };
    if validate_definition(&definition).is_ok() {
        // A valid definition only names confined paths.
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
    let empty = ProfileOverlay::default();
    let overlay = overlay.as_ref().unwrap_or(&empty);
    let _ = resolve(&definition, Some(overlay), overlay);
});
