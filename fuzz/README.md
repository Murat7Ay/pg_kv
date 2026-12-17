# Fuzz harness for pg_kv's pure-Rust cores

The probabilistic structures and bitmaps (`src/hll.rs`, `src/bloom.rs`,
`src/cuckoo.rs`, `src/cms.rs`, `src/topk.rs`, `src/bitmap.rs`) work on a plain
byte slice and do not depend on pgrx. This crate compiles those files
unchanged, by path, and drives them with fuzz input.

Each target decodes its input into a structure's parameters and up to a few
hundred operations. It runs them against the core and against a plain model,
and after every operation it checks that:
- the core agrees with the model wherever the structure promises an exact
  answer;
- an operation the core refuses changes nothing, byte for byte;
- the structure's own `check()`, the one `kv.verify()` runs, passes.

| Target | Model and properties |
|---|---|
| `hll` | one byte per register, recomputed from the elements: every register exact after adds, packed merges and raw register writes; `add` reports a change exactly when a register rises; an empty sketch estimates 0 |
| `bloom` | the set of added items: no false negatives; a repeat or a refused add (full) changes nothing; the item count equals the adds that set bits; `max_capacity` is exact for the block |
| `cuckoo` | a multiset: no false negatives; `count` never below the true count; a refused add (full, no free slot, present for `addnx`) changes nothing, so a failed relocation is undone; deleting an added item always succeeds; the item count equals the multiset's size |
| `cms` | exact counts, increments up to `u32::MAX`: never an underestimate; a refused increment changes nothing and happens only when a counter could pass `u32::MAX`; every row sums to the total |
| `topk` | exact counts: no estimate above the true count; the list is ordered and at most `k` long; an expelled item was listed, is no longer listed and was replaced by the added item; a lone item is counted exactly |
| `bitmap` | a `Vec<bool>` and an independent reading of Redis' range rules: `setbit` returns the old bit, `getbit`, `bitcount` and `bitpos` (both units, negative and extreme indexes) match; nothing is written past the data |
| `check` | arbitrary bytes, sometimes with a valid magic: every `check()` returns an error for a corrupt block and never panics or reads out of bounds |

## Running

On stable, as part of CI: every target over the saved corpus (`corpus/<target>/`)
and 3 000 seeded pseudo-random inputs (`FUZZ_ITERATIONS` to change):

```bash
cd fuzz && cargo test --release
```

Coverage-guided, with libFuzzer (nightly and `cargo install cargo-fuzz`):

```bash
cd fuzz
cargo +nightly fuzz run cuckoo --features libfuzzer -- -max_total_time=600
cargo +nightly fuzz cmin cuckoo --features libfuzzer   # shrink the corpus before committing it
```

A crash is saved under `artifacts/<target>/`. Copy it into `corpus/<target>/`
once fixed, so the stable replay keeps checking it.

The release profile keeps overflow checks and debug assertions on, so an
arithmetic overflow or a broken `debug_assert!` in a core is a crash too.
