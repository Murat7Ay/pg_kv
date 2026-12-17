//! Count-Min sketches against exact counts: never an underestimate, a refused
//! increment changes nothing and happens only when a counter could overflow,
//! every row sums to the total.

use crate::core_cms as cms;
use crate::{item, Input};
use std::collections::HashMap;

pub fn run(data: &[u8]) {
    let mut inp = Input::new(data);
    let width = inp.range(1, 64) as u32;
    let depth = inp.range(1, 8) as u32;
    let need = cms::needed_bytes(width as u64, depth as u64) as usize;
    let mut block = vec![0u8; need + inp.range(0, 16) as usize];
    cms::init(&mut block, width, depth);
    let universe = crate::universe(&mut inp);
    let mut model: HashMap<Vec<u8>, u64> = HashMap::new();
    let mut total = 0u64;
    for _ in 0..512 {
        if inp.is_empty() {
            break;
        }
        let it = item(inp.range(0, universe));
        let by = match inp.u8() % 8 {
            0 => u32::MAX - inp.u8() as u32,
            1 => inp.u32(),
            2 => 0,
            _ => inp.range(1, 1000) as u32,
        };
        let before = block.clone();
        match cms::incr(&mut block, &it, by) {
            Some(est) => {
                total += by as u64;
                *model.entry(it.clone()).or_default() += by as u64;
                assert_eq!(est, cms::query(&block, &it), "incr and query disagree");
            }
            None => {
                assert!(block == before, "a refused increment changed the sketch");
                // Every counter is at most the total, so this one must fit.
                assert!(total + by as u64 > u32::MAX as u64, "refused {by} with a total of {total}");
            }
        }
        let have = model.get(&it).copied().unwrap_or(0);
        assert!(cms::query(&block, &it) as u64 >= have, "underestimate");
        if width == 1 {
            assert_eq!(cms::query(&block, &it) as u64, total, "one column counts everything");
        }
        assert_eq!(cms::header(&block).count, total);
        cms::check(&block).unwrap_or_else(|e| panic!("check: {e}"));
    }
    for (it, &n) in &model {
        assert!(cms::query(&block, it) as u64 >= n, "underestimate");
    }
    let (w, d) = cms::dimensions([0.5, 0.01, 1e-4][universe as usize % 3], [0.5, 0.01, 1e-9][width as usize % 3]);
    assert!(w >= 1 && d >= 1);
}
