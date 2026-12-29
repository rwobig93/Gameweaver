//! Re-runs the build when a migration file changes so the embedded migrators stay current,
//! and when the commit id stamped into the Woven version changes. Puts the program icon into
//! the Windows binary.

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-env-changed=GW_GIT_SHA");
    println!(
        "cargo:rustc-env=GW_TARGET={}",
        std::env::var("TARGET").unwrap_or_default()
    );
    // The target, not the host that runs this script.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        let icon = "../../assets/brand/gameweaver-transparent.ico";
        println!("cargo:rerun-if-changed={icon}");
        winresource::WindowsResource::new()
            .set_icon(icon)
            .compile_for("gw-woven")?;
    }
    Ok(())
}
