//! HyperLogLog registers against one byte per register, recomputed from the
//! elements added.

use crate::core_hll as hll;
use crate::Input;

fn unpacked(regs: &[u8]) -> Box<[u8; hll::REGISTERS]> {
    let mut acc = Box::new([0u8; hll::REGISTERS]);
    hll::merge_into(&mut acc, regs);
    acc
}

pub fn run(data: &[u8]) {
    let mut inp = Input::new(data);
    let mut a = vec![0u8; hll::BYTES];
    let mut b = vec![0u8; hll::BYTES];
    let mut ma = Box::new([0u8; hll::REGISTERS]);
    let mut mb = Box::new([0u8; hll::REGISTERS]);
    for _ in 0..64 {
        if inp.is_empty() {
            break;
        }
        match inp.u8() % 4 {
            0 | 1 => {
                // Add an element to a or b.
                let to_a = inp.u8() & 1 == 0;
                let e = inp.bytes(32).to_vec();
                let (r, rank) = hll::index_rank(hll::hash(&e));
                assert!((1..=51).contains(&rank), "rank {rank}");
                let (regs, m) = if to_a { (&mut a, &mut ma) } else { (&mut b, &mut mb) };
                let changed = hll::add(regs, &e);
                assert_eq!(changed, rank > m[r], "add reported the wrong change");
                m[r] = m[r].max(rank);
            }
            2 => {
                // Merge b into a, packed (kv.pfmerge into an existing key).
                let acc = unpacked(&b);
                hll::merge_packed(&acc, &mut a);
                for r in 0..hll::REGISTERS {
                    ma[r] = ma[r].max(mb[r]);
                }
            }
            _ => {
                // Raw register writes keep their neighbours.
                let r = inp.range(0, hll::REGISTERS as u64 - 1) as usize;
                let v = inp.u8() % 52;
                hll::set(&mut b, r, v);
                mb[r] = v;
            }
        }
        for (regs, m) in [(&a, &ma), (&b, &mb)] {
            assert!(unpacked(regs)[..] == m[..], "registers differ from the model");
            hll::check(regs).unwrap_or_else(|e| panic!("check: {e}"));
        }
    }
    // The union is the register-wise maximum (kv.pfcount of several keys).
    let mut union = unpacked(&a);
    hll::merge_into(&mut union, &b);
    for r in 0..hll::REGISTERS {
        assert_eq!(union[r], ma[r].max(mb[r]));
    }
    let est = hll::estimate(&union);
    if union.iter().all(|&v| v == 0) {
        assert_eq!(est, 0, "an empty sketch estimates 0");
    }
}
