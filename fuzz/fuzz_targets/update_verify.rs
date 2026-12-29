#![no_main]

use libfuzzer_sys::fuzz_target;

#[path = "../checks/update_verify.rs"]
mod check;

fuzz_target!(|data: &[u8]| check::check(data));
