use gw_update::fuzzing::parse_manifest;

pub fn check(data: &[u8]) {
    if let Ok(manifest) = parse_manifest(data) {
        for (_, artifact) in manifest.entries() {
            let name = artifact.file_name();
            assert!(!name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\', ':']));
            assert_eq!(artifact.sha256().len(), 64);
            assert!(artifact.size() > 0);
        }
    }
}
