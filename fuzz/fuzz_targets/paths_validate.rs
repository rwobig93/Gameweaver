#![no_main]

use gw_common::paths::validate_relative;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(clean) = validate_relative(text) {
        assert!(!clean.starts_with('/') && !clean.contains('\\'));
        for part in clean.split('/') {
            assert!(!part.is_empty() && part != "." && part != "..");
            assert!(!part.contains(':') && !part.ends_with(['.', ' ']));
        }
        assert_eq!(validate_relative(&clean).as_deref(), Ok(clean.as_str()));
    }
});
