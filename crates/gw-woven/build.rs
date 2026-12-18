//! Re-runs the build when a migration file changes so the embedded migrators stay current.

fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
