//! Writes the `OpenAPI` document of the REST API for the web client generator.
//!
//! Usage: `gen_openapi [output]`; the default is `web/src/lib/api/gen/openapi.json` in the
//! repository. Run through `just gen`, which also regenerates the TypeScript types.

use std::path::PathBuf;

use anyhow::Context;

/// Output path relative to the repository root.
const DEFAULT_OUTPUT: &str = "web/src/lib/api/gen/openapi.json";

fn main() -> anyhow::Result<()> {
    let output = match std::env::args_os().nth(1) {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(DEFAULT_OUTPUT),
    };
    let text = gw_server::api::openapi::pretty_json().context("cannot serialise the document")?;
    if let Some(dir) = output.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    std::fs::write(&output, text).with_context(|| format!("cannot write {}", output.display()))?;
    Ok(())
}
