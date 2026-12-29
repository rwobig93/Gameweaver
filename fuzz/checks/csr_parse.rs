use gw_server::woven::ca::CsrKey;

pub fn check(data: &[u8]) {
    if let Ok(key) = CsrKey::from_der(data) {
        assert_ne!(key.spki_der(), b"");
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = CsrKey::from_pem(text);
    }
}
