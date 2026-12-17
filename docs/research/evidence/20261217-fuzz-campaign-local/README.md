# Local libFuzzer campaign, 2026-12-17

Seven targets, 600 s each, run in parallel on a 4-vCPU cloud container (nightly 1.102.0-nightly (09a4ad6b6 2026-12-16), cargo-fuzz 0.13.2), against the cores at 927c3d4 (src/ unchanged on feat/fuzz). Release profile with overflow checks and debug assertions, AddressSanitizer on (cargo-fuzz default). No crash, leak or timeout; every run ended with exit 0.

| Target | Runs | Coverage (edges) | Features | Corpus after (before cmin) |
|---|---:|---:|---:|---|
| hll | 36270 | 130 | 461 | 122/3858b |
| bloom | 1319682 | 357 | 1839 | 442/152Kb |
| cuckoo | 454102 | 471 | 2551 | 509/216Kb |
| cms | 975733 | 360 | 1760 | 383/122Kb |
| topk | 180448 | 547 | 2830 | 509/70Kb |
| bitmap | 11740488 | 295 | 1522 | 378/96Kb |
| check | 1505104 | 174 | 287 | 84/6950b |

The minimized corpus (`cargo fuzz cmin`) is committed under `fuzz/corpus/`; `cargo test --release` in `fuzz/` replays it.

Mutation check of the harness (each mutant applied to src/, then reverted): a bitmap bit-count off-by-one, a Cuckoo insert that does not undo its relocations, Count-Min counters that wrap, a HyperLogLog add reporting a change on an equal rank and a broken Top-K sift-up were all caught by the stable replay. A Top-K takeover that counts the whole increment instead of the units left was not: it never exceeds the true count, so no guarantee the structure states can observe it.
