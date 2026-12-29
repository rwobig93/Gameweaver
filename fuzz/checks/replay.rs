use std::fs;
use std::path::Path;

/// Runs `check` on every committed seed of `target`; a seed that fails is the last one printed.
pub fn corpus(target: &str, check: fn(&[u8])) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fuzz/corpus")
        .join(target);
    let mut seeds: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.expect("corpus entry").path())
        .collect();
    assert!(!seeds.is_empty(), "no seeds in {}", dir.display());
    seeds.sort();
    for seed in seeds {
        println!("seed {}", seed.display());
        check(&fs::read(&seed).expect("seed"));
    }
}
