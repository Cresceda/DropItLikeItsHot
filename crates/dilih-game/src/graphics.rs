//! Facts about the title's graphics memory that the GPU side's opt-in modes
//! use: the shape of its 32-bit graphics heap (`DILIH_HEAP_TWIN`) and the code
//! sites that set its constant-buffer placement (`DILIH_CBV_ALIGN`).
//!
//! Both are for the Xbox Series master build. Nothing here is trusted
//! blindly: the heap is recognised only by an exact match of its allocation
//! type and size when the title reserves it, and every code site is compared
//! byte for byte before it is written, so another build is left alone.

/// How the title reserves its graphics heap: one 32-bit reservation of
/// `total` bytes with allocation type `kind` (64 KiB pages, given physical
/// pages later), split into five parts. The first two parts (`prefix` bytes:
/// 10 MiB and 1 MiB) keep the usual treatment; the last three (the transient
/// pool, the per-frame arenas and the constant heaps, 174 MiB) are what the
/// card reads and what gets mirrored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphicsHeap {
    pub total: usize,
    pub prefix: usize,
    pub kind: u32,
}

/// The Series master build's graphics heap (185 MiB, at 0x34310000 in every
/// run seen so far).
pub const GRAPHICS_HEAP: GraphicsHeap = GraphicsHeap { total: 0xb90_0000, prefix: 0xb0_0000, kind: 0x4_2000 };

/// A place in the title's image: at `rva`, the bytes `expect` become `write`
/// (same length).
#[derive(Debug, Clone, Copy)]
pub struct CodeSite {
    /// Our name for it, as logged.
    pub name: &'static str,
    pub rva: u32,
    pub expect: &'static [u8],
    pub write: &'static [u8],
}

/// `mov r8d, 10h`: the alignment argument the title passes to its transient
/// pool's allocator for a constant buffer (the console binds constants at 16
/// bytes).
const ALIGN_16: &[u8] = &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00];
/// `mov r8d, 100h`: the same call asking for 256 bytes, the PC's constant
/// buffer placement.
const ALIGN_256: &[u8] = &[0x41, 0xb8, 0x00, 0x01, 0x00, 0x00];

const fn pool_site(name: &'static str, rva: u32) -> CodeSite {
    CodeSite { name, rva, expect: ALIGN_16, write: ALIGN_256 }
}

/// Every place the Series master build puts a constant buffer in its
/// transient pool. Each is independent: one whose bytes differ is skipped and
/// the others still apply (a buffer left at 16 bytes is bound the old way).
/// Each buffer then takes up to 240 bytes more of the pool.
///
/// Not here on purpose: making the material constant heap hand out 256-byte
/// units too. That heap then holds 16 times fewer allocations, the title never
/// checks it for exhaustion, and once full it writes outside it.
pub const CBV_POOL_SITES: &[CodeSite] = &[
    pool_site("graphics constants, copied", 0x3_78dd),
    pool_site("graphics constants, filled by a callback", 0x248_d6ed),
    pool_site("graphics constants, copied (second form)", 0x4d9_f530),
    pool_site("compute constants, copied", 0x4_c11d),
    pool_site("compute constants, filled by a callback", 0x248_d79d),
    pool_site("compute constants, copied (second form)", 0x4ee_ccd0),
];

/// The Series master build's two "drawn this frame" flag stores, raised again at nearly every
/// use in memory the card reads, that `DILIH_WRITE_SITES=auto` makes look first
/// (`dilih_loader::write_sites`): the offset in the image and the instruction it must hold.
pub const DRAWN_FLAG_STORES: &[(u32, &[u8])] = &[
    // or byte [r9+9eh], 1
    (0x4e9_d2ae, &[0x41, 0x80, 0x89, 0x9e, 0x00, 0x00, 0x00, 0x01]),
    // or byte [r9+31h], 80h
    (0x4e9_d821, &[0x41, 0x80, 0x49, 0x31, 0x80]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_stores_are_or_byte_at_distinct_places() {
        for (rva, code) in DRAWN_FLAG_STORES {
            // A prefix for r9, `or` of a byte (0x80 /1), then its address and constant.
            assert_eq!((code[0], code[1], code[2] >> 3 & 7), (0x41, 0x80, 1), "{rva:#x}");
        }
        let [(a, x), (b, _)] = DRAWN_FLAG_STORES else { panic!("two places") };
        assert!(a + x.len() as u32 <= *b, "no two places overlap");
    }

    #[test]
    fn heap_shape_is_whole_pages_below_4_gib() {
        let h = GRAPHICS_HEAP;
        assert!(h.prefix < h.total && h.total <= u32::MAX as usize);
        assert!(h.total.is_multiple_of(64 << 10) && h.prefix.is_multiple_of(64 << 10));
        // The mirrored part is the 174 MiB the card reads.
        assert_eq!((h.total - h.prefix) >> 20, 174);
    }

    #[test]
    fn sites_are_same_length_swaps_at_distinct_places() {
        for s in CBV_POOL_SITES {
            assert_eq!(s.expect.len(), s.write.len(), "{}", s.name);
            assert_ne!(s.expect, s.write, "{}", s.name);
        }
        let mut rvas: Vec<u32> = CBV_POOL_SITES.iter().map(|s| s.rva).collect();
        rvas.sort_unstable();
        assert!(rvas.windows(2).all(|w| w[1] - w[0] >= ALIGN_16.len() as u32), "no two sites overlap");
        // The immediate is 16 before and 256 after, little-endian.
        assert_eq!(u32::from_le_bytes(ALIGN_16[2..].try_into().unwrap()), 16);
        assert_eq!(u32::from_le_bytes(ALIGN_256[2..].try_into().unwrap()), 256);
    }
}
