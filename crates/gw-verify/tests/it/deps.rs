//! Dependency guard: the checker depends on `minisign-verify` and std only, on every target.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

#[test]
fn only_minisign_verify_is_a_normal_dependency() {
    let manifest = include_str!("../../Cargo.toml");
    let mut section = String::new();
    let mut normal = Vec::new();
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line.to_owned();
            assert!(
                !(section.starts_with("[target.")
                    && section.ends_with("dependencies]")
                    && !section.ends_with(".dev-dependencies]")),
                "target-specific dependencies are not allowed: {section}"
            );
            assert_ne!(
                section, "[build-dependencies]",
                "no build script dependencies"
            );
            continue;
        }
        if section == "[dependencies]" && !line.is_empty() && !line.starts_with('#') {
            normal.push(line.split(['=', '.', ' ']).next().unwrap().to_owned());
        }
    }
    assert_eq!(normal, ["minisign-verify"]);
}
