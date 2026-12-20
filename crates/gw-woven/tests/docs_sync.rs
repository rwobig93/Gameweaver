//! The Woven handler table in the docs lists every command kind and where it is handled.

use gw_testkit::docs_sync::{self, Report, code_words};

const DOC: &str = "docs/dev/woven.md";

#[test]
fn handler_table_matches_the_command_kinds() {
    let mut report = Report::new();
    let rows = docs_sync::marked_rows(DOC, "woven-handlers");
    let documented = docs_sync::marked_names(DOC, "woven-handlers", 0);
    report.compare(
        "command kinds",
        "CommandKind in gw-protocol",
        DOC,
        "woven-handlers",
        &docs_sync::command_kind_names(),
        &documented,
    );

    // A named source file must exist and mention the kind it handles.
    for row in &rows {
        let kinds = code_words(&row.cells[0]);
        let Some(handler) = row.cells.get(1) else {
            report.fail(format!("{DOC}: a woven-handlers row has no handler column"));
            continue;
        };
        for file in code_words(handler).iter().filter(|w| {
            std::path::Path::new(w)
                .extension()
                .is_some_and(|ext| ext == "rs")
        }) {
            let relative = format!("crates/gw-woven/{file}");
            if !docs_sync::workspace_root().join(&relative).is_file() {
                report.fail(format!("{DOC}: handler file `{file}` does not exist"));
                continue;
            }
            let source = docs_sync::read(&relative);
            for kind in &kinds {
                if !source.contains(&format!("\"{kind}\"")) {
                    report.fail(format!(
                        "{DOC}: `{file}` does not mention the kind `{kind}`"
                    ));
                }
            }
        }
    }
    report.finish();
}
