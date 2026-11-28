//! (#127 DXR-2, first part) `VICTORY_DXR=1`: the instances of the title's
//! top-level builds, read from the upload memory its CPU wrote them to, as
//! the host's top level would take them, and the bottom levels they name
//! (what a host structure per bottom level would be kept for). Counted and
//! said every ten seconds with the title-memory line; nothing is built yet.

use std::collections::HashMap;

/// One instance description, laid out as a `D3D12_RAYTRACING_INSTANCE_DESC`
/// (64 bytes; the title's have the bottom level's address in the last 8).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Instance {
    pub(crate) transform: [f32; 12],
    /// 24 bits.
    pub(crate) id: u32,
    pub(crate) mask: u8,
    /// 24 bits.
    pub(crate) contribution: u32,
    pub(crate) flags: u8,
    pub(crate) bottom: u64,
}

/// What `memory.rs` takes for a structure's address: 256-byte aligned, in
/// title memory.
fn is_structure(address: u64) -> bool {
    address & 0xFF == 0 && (1 << 32..1 << 37).contains(&address)
}

/// The instances in `words`, 8 to a description; those that name no
/// structure are passed over.
// shortcut: the title does not say how many it wrote, so this reads to the
// block's end (upload memory comes zeroed); count from the build's inputs
// when DXR-2 builds the top level.
pub(crate) fn instances(words: &[u64]) -> Vec<Instance> {
    words
        .chunks_exact(8)
        .filter(|w| is_structure(w[7]))
        .map(|w| {
            let mut transform = [0.0; 12];
            for (i, t) in transform.iter_mut().enumerate() {
                *t = f32::from_bits((w[i / 2] >> (32 * (i % 2))) as u32);
            }
            let (a, b) = (w[6] as u32, (w[6] >> 32) as u32);
            Instance {
                transform,
                id: a & 0xFF_FFFF,
                mask: (a >> 24) as u8,
                contribution: b & 0xFF_FFFF,
                flags: (b >> 24) as u8,
                bottom: w[7],
            }
        })
        .collect()
}

/// The bottom levels seen (address -> frame last named), and what came since
/// the last line.
#[derive(Default)]
pub(crate) struct Mirror {
    bottoms: HashMap<u64, u64>,
    tops: u64,
    instances: u64,
    named: u64,
    new: u64,
}

impl Mirror {
    /// The instances in upload memory a dispatch named, in `frame`.
    pub(crate) fn note(&mut self, words: &[u64], frame: u64) {
        let found = instances(words);
        self.tops += 1;
        self.instances += found.len() as u64;
        let mut named = std::collections::HashSet::new();
        for i in &found {
            if named.insert(i.bottom) && self.bottoms.insert(i.bottom, frame).is_none() {
                self.new += 1;
            }
        }
        self.named += named.len() as u64;
    }

    /// The line, with what came since the last one over `frames` frames.
    pub(crate) fn report(&mut self, frames: f64, frame: u64) {
        let recent = self.bottoms.values().filter(|&&f| frame.wrapping_sub(f) < 600).count();
        tracing::info!(
            "dxr: per frame {:.1} reads of instance memory (once per list and page), {:.0} instances, {:.0} bottom levels named; {} bottom levels new since the last line, {} in all, {} named in the last 600 frames (VICTORY_DXR=1)",
            self.tops as f64 / frames,
            self.instances as f64 / frames,
            self.named as f64 / frames,
            self.new,
            self.bottoms.len(),
            recent
        );
        (self.tops, self.instances, self.named, self.new) = (0, 0, 0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: u32, mask: u8, flags: u8, bottom: u64) -> [u64; 8] {
        let one = 1f32.to_bits() as u64;
        let two = 2f32.to_bits() as u64;
        // Rows of a 3x4: identity with a translation of 2 in x.
        [one, two << 32, one << 32, 0, 0, one, u64::from(id | u32::from(mask) << 24) | u64::from(7 | u32::from(flags) << 24) << 32, bottom]
    }

    #[test]
    fn instances_are_read_as_d3d12_descriptions() {
        let mut words = record(0x12_3456, 0xAB, 4, 0x1_2345_6700).to_vec();
        words.extend([0; 8]);
        words.extend(record(1, 1, 0, 0x2_0000_0000));
        let found = instances(&words);
        assert_eq!(found.len(), 2);
        let i = found[0];
        assert_eq!(i.transform, [1.0, 0.0, 0.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        assert_eq!((i.id, i.mask, i.contribution, i.flags, i.bottom), (0x12_3456, 0xAB, 7, 4, 0x1_2345_6700));
        assert_eq!(found[1].bottom, 0x2_0000_0000);
    }

    #[test]
    fn records_naming_no_structure_are_passed_over() {
        let mut words = record(1, 1, 0, 0x1_0000_0010).to_vec(); // not 256-byte aligned
        words.extend(record(1, 1, 0, 1 << 40)); // past title memory
        words.extend(record(1, 1, 0, 0x1_0000_0000));
        words.extend([5; 3]); // a part record at the end
        assert_eq!(instances(&words).len(), 1);
    }

    #[test]
    fn bottom_levels_are_counted_once_each() {
        let mut m = Mirror::default();
        let mut words = record(0, 1, 0, 0x1_0000_0000).to_vec();
        words.extend(record(1, 1, 0, 0x1_0000_0000));
        words.extend(record(2, 1, 0, 0x1_0000_0100));
        m.note(&words, 10);
        m.note(&words[..8], 11);
        assert_eq!((m.tops, m.instances, m.named, m.new, m.bottoms.len()), (2, 4, 3, 2, 2));
        m.report(2.0, 11);
        assert_eq!((m.tops, m.new, m.bottoms.len()), (0, 0, 2));
    }
}
