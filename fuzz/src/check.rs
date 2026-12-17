//! Every structure's `check()` (what `kv.verify()` runs) on arbitrary bytes:
//! it must report a corrupt block, never panic or read out of bounds.

use crate::{core_bitmap, core_bloom, core_cms, core_cuckoo, core_hll, core_topk, Input};

pub fn run(data: &[u8]) {
    let mut inp = Input::new(data);
    let which = inp.u8();
    let extra = inp.u16() as usize;
    let mut block = inp.rest().to_vec();
    // Headers read unaligned but need their bytes: pad short inputs.
    let pad = 64usize.saturating_sub(block.len());
    block.resize(block.len() + pad, 0);
    // Give the magic a chance: most mutations should get past it.
    if which & 0x80 != 0 {
        let magic = match which % 6 {
            0 => core_bloom::MAGIC,
            1 => core_cuckoo::MAGIC,
            2 => core_cms::MAGIC,
            3 => core_topk::MAGIC,
            _ => core_bitmap::MAGIC,
        };
        block[..4].copy_from_slice(&magic.to_le_bytes());
    }
    let _ = core_bloom::check(&block);
    let _ = core_cuckoo::check(&block);
    let _ = core_cms::check(&block);
    let _ = core_topk::check(&block);
    let _ = core_bitmap::check(&block, extra % (block.len() + 8));
    let mut regs = block.clone();
    regs.resize(core_hll::BYTES.max(block.len()), 0);
    let _ = core_hll::check(&regs);
    let _ = core_hll::check(&block);
}
