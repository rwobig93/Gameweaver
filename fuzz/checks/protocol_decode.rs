use gw_protocol::envelope::Envelope;

pub fn check(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(envelope) = Envelope::decode(text) {
        // A frame that decodes is valid, so it must encode and decode to the same message.
        let again = envelope.encode().expect("a decoded frame encodes");
        assert_eq!(Envelope::decode(&again).expect("re-decodes"), envelope);
    }
}
