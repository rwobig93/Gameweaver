//! Puts the program icon into the Windows binary.

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    // The target, not the host that runs this script.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        let icon = "../../assets/brand/gameweaver-transparent.ico";
        println!("cargo:rerun-if-changed={icon}");
        winresource::WindowsResource::new()
            .set_icon(icon)
            .compile_for("gw-server")?;
    }
    Ok(())
}
