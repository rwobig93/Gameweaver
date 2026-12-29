//! Every audited action says what it did: each place that builds an event sets its summary.

use std::path::{Path, PathBuf};

/// Where an event is built.
const CONSTRUCTORS: [&str; 2] = ["AuditEvent::new(", "Self::event("];

/// Helpers that hand the unfinished event to callers, which the scan checks instead
/// (`Self::event(`). An action that has no summary on purpose belongs here too, with why.
const WITHOUT_SUMMARY: [(&str, &str); 2] = [
    (
        "auth/mfa.rs",
        "AuditEvent::new(action, actor(&current.user))",
    ),
    (
        "rbac/manage.rs",
        "AuditEvent::new(action, audit_actor(authz)).target(target.0, target.1)",
    ),
];

/// The statement or argument starting at `code`: up to the first `;` or `,` outside brackets,
/// or the bracket that closes the enclosing call.
fn statement(code: &str) -> &str {
    let mut depth = 0_u32;
    let mut quoted = false;
    let mut chars = code.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' if quoted => drop(chars.next()),
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => match depth.checked_sub(1) {
                Some(less) => depth = less,
                None => return &code[..at],
            },
            ';' | ',' if depth == 0 => return &code[..at],
            _ => {}
        }
    }
    code
}

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.push(path);
        }
    }
}

/// The code of a source file without comment lines and without its unit tests.
fn production(text: &str) -> String {
    text.lines()
        .take_while(|line| !line.starts_with("#[cfg(test)]"))
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn every_audited_action_has_a_summary() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let (mut events, mut missing, mut excused) = (0, Vec::new(), 0);
    for file in files {
        let name = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // The module that defines the event.
        if name.starts_with("audit/") && name != "audit/retention.rs" {
            continue;
        }
        let code = production(&std::fs::read_to_string(&file).unwrap());
        for constructor in CONSTRUCTORS {
            for (at, _) in code.match_indices(constructor) {
                let built = statement(&code[at..]);
                let flat = built.split_whitespace().collect::<Vec<_>>().join(" ");
                events += 1;
                if built.contains(".summary(") && !built.contains(".summary(\"\")") {
                    continue;
                }
                let tight = flat
                    .replace("( ", "(")
                    .replace(" .", ".")
                    .replace(",)", ")");
                if WITHOUT_SUMMARY
                    .iter()
                    .any(|&(f, start)| f == name && tight.starts_with(start))
                {
                    excused += 1;
                } else {
                    missing.push(format!("{name}: {flat}"));
                }
            }
        }
    }
    assert!(events > 100, "the scan found only {events} events");
    assert!(
        missing.is_empty(),
        "audit events without a summary:\n{}",
        missing.join("\n")
    );
    assert_eq!(
        excused,
        WITHOUT_SUMMARY.len(),
        "an exception no longer matches"
    );
}
