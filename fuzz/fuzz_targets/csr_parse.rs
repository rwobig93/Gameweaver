#![no_main]

use gw_server::woven::ca::CsrKey;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(key) = CsrKey::from_der(data) {
        assert!(!key.spki_der().is_empty());
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = CsrKey::from_pem(text);
    }
});
