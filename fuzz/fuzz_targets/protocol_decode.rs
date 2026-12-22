#![no_main]

use gw_protocol::envelope::Envelope;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(envelope) = Envelope::decode(text) {
        // A frame that decodes is valid, so it must encode and decode to the same message.
        let again = envelope.encode().expect("a decoded frame encodes");
        assert_eq!(Envelope::decode(&again).expect("re-decodes"), envelope);
    }
});
