#![no_main]

use std::sync::OnceLock;

use gw_shim::protocol::{encode, read_message};
use libfuzzer_sys::fuzz_target;
use tokio::runtime::{Builder, Runtime};

fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| Builder::new_current_thread().build().expect("runtime"))
}

fuzz_target!(|data: &[u8]| {
    let mut reader = data;
    if let Ok(message) = runtime().block_on(read_message(&mut reader)) {
        let frame = encode(&message).expect("a decoded message encodes");
        let mut again = frame.as_slice();
        let decoded = runtime()
            .block_on(read_message(&mut again))
            .expect("re-decodes");
        assert_eq!(decoded, message);
    }
});
