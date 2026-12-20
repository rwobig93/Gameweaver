//! Exports the target triple so the helper builds its artifact keys from the target it was
//! compiled for, never from a request.

fn main() {
    println!(
        "cargo:rustc-env=GW_TARGET={}",
        std::env::var("TARGET").unwrap_or_default()
    );
}
