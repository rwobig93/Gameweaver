//! Lists the entries of the built-in game catalog and puts the program icon into the Windows
//! binary.

use std::fmt::Write as _;
use std::path::Path;

/// Writes `builtin_games.rs`: the documents `catalog/games/<slug>/game.json` as pairs of slug and
/// text, so a new entry needs no change of the code.
fn list_builtin_games() -> std::io::Result<()> {
    let games = Path::new(env!("CARGO_MANIFEST_DIR")).join("catalog/games");
    println!("cargo:rerun-if-changed={}", games.display());
    let mut slugs = std::fs::read_dir(&games)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    slugs.sort();
    let mut list = String::from("&[\n");
    for slug in slugs {
        let file = games.join(&slug).join("game.json");
        let _ = writeln!(
            list,
            "    ({slug:?}, include_str!({:?})),",
            file.display().to_string()
        );
    }
    list.push_str("]\n");
    let out = std::env::var_os("OUT_DIR").ok_or_else(|| std::io::Error::other("no OUT_DIR"))?;
    std::fs::write(Path::new(&out).join("builtin_games.rs"), list)
}

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    list_builtin_games()?;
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
