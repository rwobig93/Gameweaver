//! Re-runs the build when a migration file changes so the embedded migrators stay current,
//! and when the commit id stamped into the Woven version changes.

fn main() {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-env-changed=GW_GIT_SHA");
    println!(
        "cargo:rustc-env=GW_TARGET={}",
        std::env::var("TARGET").unwrap_or_default()
    );
}
