//! Runs every fuzz target on stable: over the saved corpus (`corpus/<target>/`,
//! if any) and over seeded pseudo-random inputs. `FUZZ_ITERATIONS` sets the
//! number of random inputs per target (default 3000).

use std::path::Path;

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn replay(name: &str, run: fn(&[u8])) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus").join(name);
    let mut corpus = 0;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            if let Ok(data) = std::fs::read(e.path()) {
                run(&data);
                corpus += 1;
            }
        }
    }
    let n: u64 = std::env::var("FUZZ_ITERATIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
    let mut seed = 0x9e37_79b9_7f4a_7c15 ^ name.len() as u64;
    for i in 0..n {
        let len = (xorshift(&mut seed) % 4096) as usize;
        // Mix fully random inputs with ones biased to small values, which
        // decode to small parameters and repeated items.
        let small = i % 2 == 0;
        let data: Vec<u8> = (0..len)
            .map(|_| {
                let r = xorshift(&mut seed);
                if small { (r % 8) as u8 } else { r as u8 }
            })
            .collect();
        run(&data);
    }
    run(&[]);
    eprintln!("{name}: {corpus} corpus inputs, {n} random inputs");
}

#[test]
fn bitmap() {
    replay("bitmap", pg_kv_fuzz::bitmap::run);
}

#[test]
fn bloom() {
    replay("bloom", pg_kv_fuzz::bloom::run);
}

#[test]
fn check() {
    replay("check", pg_kv_fuzz::check::run);
}

#[test]
fn cms() {
    replay("cms", pg_kv_fuzz::cms::run);
}

#[test]
fn cuckoo() {
    replay("cuckoo", pg_kv_fuzz::cuckoo::run);
}

#[test]
fn hll() {
    replay("hll", pg_kv_fuzz::hll::run);
}

#[test]
fn topk() {
    replay("topk", pg_kv_fuzz::topk::run);
}
