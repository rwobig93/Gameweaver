#![no_main]

use gw_gamedef::{Escape, PlaceholderValues, Template};
use libfuzzer_sys::fuzz_target;

// The input is a template, then a NUL, then the value rendered into it and into a fixed
// template whose output the escaping must keep well formed.
fuzz_target!(|data: &[u8]| {
    let (template, value) = data.split_at(data.iter().position(|b| *b == 0).unwrap_or(data.len()));
    let (Ok(template), Ok(value)) = (
        std::str::from_utf8(template),
        std::str::from_utf8(value.get(1..).unwrap_or_default()),
    ) else {
        return;
    };
    let values = PlaceholderValues::new()
        .with_server_name(value)
        .with_password(value);
    for escape in [Escape::Raw, Escape::Ini, Escape::Json, Escape::Xml] {
        if let Ok(parsed) = Template::parse(template) {
            let _ = parsed.render(&values, escape);
        }
    }
    let fixed = Template::parse(r#"{"v": "{{gw.server_name}}"}"#).expect("fixed template");
    if let Ok(out) = fixed.render(&values, Escape::Json) {
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(parsed["v"].as_str(), Some(value));
    }
    let line = Template::parse("k={{gw.server_name}}").expect("fixed template");
    for escape in [Escape::Ini, Escape::Raw] {
        if let Ok(out) = line.render(&values, escape) {
            assert!(!out.contains(['\n', '\r']));
        }
    }
    let xml = Template::parse("{{gw.server_name}}").expect("fixed template");
    if let Ok(out) = xml.render(&values, Escape::Xml) {
        assert!(!out.contains(['<', '>', '"', '\'']));
    }
});
