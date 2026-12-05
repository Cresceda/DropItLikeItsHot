//! `DILIH_PACKED_STORE` on the card: a 32-bit word put together from bit
//! fields (or any word no float operation made) and stored to all four
//! channels of a typed image keeps its bits, NaN patterns included, through
//! a store and a load back.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::host::{Dispatch, Host, Root, View};
use super::size_tests::{STORE, TABLE, build_as};
use super::{HostShader, RootType};
use crate::native::ResourceType;

/// The words of a program of one thread: the texture at the table's first
/// entry in s[8:15]; `make` leaves the word in v4; it is stored to all four
/// channels at (0, 0), loaded back (first channel) and written to the raw
/// UAV's first dword.
fn program(make: &[u32]) -> Vec<u32> {
    let head = [
        0xF40C_0201u32, // s_load_dwordx8 s[8:15], s[2:3], 0
        0xFA00_0000,
        0x7E00_0280, // v_mov_b32 v0, 0
        0x7E02_0280, // v_mov_b32 v1, 0
    ];
    let tail = [
        0x7E0A_0304u32, // v_mov_b32 v5, v4
        0x7E0C_0304,    // v_mov_b32 v6, v4
        0x7E0E_0304,    // v_mov_b32 v7, v4
        0xF020_1F08,    // image_store v[4:7], v[0:1], s[8:15] dmask:0xf 2D
        0x0002_0400,
        0xF000_1108, // image_load v8, v[0:1], s[8:15] dmask:0x1 2D
        0x0002_0800,
        0x7E08_0508, // v_readfirstlane_b32 s4, v8
        0xBE85_0380, // s_mov_b32 s5, 0
    ];
    [TABLE, &head, make, &tail, STORE].concat()
}

/// v4 = `hi | lo`, put together by `v_or_b32` (a packed word).
fn packed(hi: u32, lo: u32) -> Vec<u32> {
    program(&[
        0x7E04_02FF, // v_mov_b32 v2, hi
        hi,
        0x7E06_02FF, // v_mov_b32 v3, lo
        lo,
        0x3808_0702, // v_or_b32 v4, v2, v3
    ])
}

/// v4 = `word`, a plain copy of a constant.
fn moved(word: u32) -> Vec<u32> {
    program(&[0x7E08_02FF, word]) // v_mov_b32 v4, word
}

/// Each UAV's words in heap order, on the hardware adapter and WARP.
fn run_all(shader: &HostShader, views: &[View]) -> Vec<(&'static str, Vec<Vec<u32>>)> {
    let samplers = [D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        MaxLOD: f32::MAX,
        ..Default::default()
    }];
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match Host::new(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        let (root, pso) = host
            .compute_pipeline(shader)
            .unwrap_or_else(|e| panic!("{label}: compute_pipeline failed: {e}"));
        let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        assert!(shader.user_data.iter().all(|u| u.root == RootType::Table));
        let words = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views,
                    samplers: &samplers,
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("{label}: dispatch failed: {e}"));
        out.push((label, words));
    }
    out
}

/// The texel stored (its dwords) and the word loaded back, per device, from a
/// 1x1 texture of `format` (`dwords` a texel).
fn round_trip(words: &[u32], format: DXGI_FORMAT, dwords: u32) -> Vec<(&'static str, Vec<u32>, u32)> {
    let shader = build_as(words, ResourceType::Uav, (8, 0)).expect("translates");
    let texel = [[0.0; 4]; 1];
    let views = [
        View::FormatTextureUav(1, 1, format, dwords),
        View::Texture(1, 1, &texel),
        View::RawUav(2),
    ];
    run_all(&shader, &views)
        .into_iter()
        .map(|(label, w)| (label, w[0].clone(), w[1][0]))
        .collect()
}

/// The formats tried: R32_UINT (packed light), R32G32_UINT, R32_FLOAT,
/// RGBA32F, RGBA16F, R11G11B10_FLOAT, RGBA8_UNORM.
const FORMATS: [(DXGI_FORMAT, u32, &str); 7] = [
    (DXGI_FORMAT_R32_UINT, 1, "R32_UINT"),
    (DXGI_FORMAT_R32G32_UINT, 2, "R32G32_UINT"),
    (DXGI_FORMAT_R32_FLOAT, 1, "R32_FLOAT"),
    (DXGI_FORMAT_R32G32B32A32_FLOAT, 4, "RGBA32F"),
    (DXGI_FORMAT_R16G16B16A16_FLOAT, 2, "RGBA16F"),
    (DXGI_FORMAT_R11G11B10_FLOAT, 1, "R11G11B10F"),
    (DXGI_FORMAT_R8G8B8A8_UNORM, 1, "RGBA8_UNORM"),
];

/// What today's float store and the packed store give, printed (run with
/// `--nocapture`): the measurement behind the switch's default.
#[test]
#[ignore]
fn what_the_card_keeps_of_stored_words() {
    for (format, dwords, label) in FORMATS {
        for word in [0x7FA5_5A5Au32, 0xFFFF_FFFF, 0x7F80_0000, 0x3F00_0000, 0x4040_0000, 5] {
            for on in [false, true] {
                super::TEST_PACKED_STORE.set(Some(on));
                let p = round_trip(&packed(word & 0xFFFF_0000, word & 0xFFFF), format, dwords);
                super::TEST_PACKED_STORE.set(None);
                eprintln!("{label} {word:#010x} packed_store={on}: {p:x?}");
            }
        }
    }
}

/// v4 = 0.5 * 2.0, made by a float operation.
fn float_made() -> Vec<u32> {
    program(&[
        0x7E04_02FF, // v_mov_b32 v2, 0.5
        0x3F00_0000,
        0x7E06_02FF, // v_mov_b32 v3, 2.0
        0x4000_0000,
        0x1008_0702, // v_mul_f32 v4, v2, v3
    ])
}

/// v4 = hi + lo, integer arithmetic and no bit fields.
fn added(hi: u32, lo: u32) -> Vec<u32> {
    program(&[
        0x7E04_02FF, // v_mov_b32 v2, hi
        hi,
        0x7E06_02FF, // v_mov_b32 v3, lo
        lo,
        0x4A08_0702, // v_add_nc_u32 v4, v2, v3
    ])
}

/// Whether the translation with the switch on differs from the one with it off.
fn changes(words: &[u32]) -> bool {
    let [off, on] = [false, true].map(|on| {
        super::TEST_PACKED_STORE.set(Some(on));
        let dxil = build_as(words, ResourceType::Uav, (8, 0)).expect("translates").dxil;
        super::TEST_PACKED_STORE.set(None);
        dxil
    });
    off != on
}

/// Which stores the switch takes: words put together from bit fields and constants
/// whose bits read as a NaN; not float-made words, nor integer sums alone, nor
/// constants a float store keeps.
#[test]
fn the_switch_takes_packed_words_only() {
    assert!(changes(&packed(0x7FA5_0000, 0x5A5A)));
    assert!(changes(&packed(0x1234_0000, 0x5678)), "the word's value is not known");
    assert!(changes(&moved(0xFFFF_FFFF)));
    assert!(!changes(&moved(0x3F80_0000)));
    assert!(!changes(&float_made()));
    assert!(!changes(&added(0x7FA5_0000, 0x5A5A)));
}

/// The card test: a packed word whose bits read as a NaN (an R9G9B9E5 light word
/// of exponent 15, blue at the top of its range) stored to an R32_UINT texture and
/// loaded back keeps every bit, on the hardware adapter and WARP. Without the switch
/// the float store's result is printed (0 on NVIDIA).
#[test]
fn a_packed_nan_word_survives_a_store_and_a_load() {
    let rgb9e5 = |r: u32, g: u32, b: u32, e: u32| r | g << 9 | b << 18 | e << 27;
    for word in [rgb9e5(0x1F0, 0x1F8, 0x1FF, 15), 0x7FA5_5A5A, 0xFFFF_FFFF] {
        let program = packed(word & 0xFFFF_0000, word & 0xFFFF);
        super::TEST_PACKED_STORE.set(Some(false));
        for (label, texel, loaded) in round_trip(&program, DXGI_FORMAT_R32_UINT, 1) {
            eprintln!("without the switch, {label}: {word:#010x} stored as {:#010x}, loaded as {loaded:#010x}", texel[0]);
        }
        super::TEST_PACKED_STORE.set(Some(true));
        let got = round_trip(&program, DXGI_FORMAT_R32_UINT, 1);
        super::TEST_PACKED_STORE.set(None);
        for (label, texel, loaded) in got {
            eprintln!("with the switch, {label}: {word:#010x} stored as {:#010x}, loaded as {loaded:#010x}", texel[0]);
            assert_eq!(texel[0], word, "{label}: stored");
            assert_eq!(loaded, word, "{label}: loaded back");
        }
    }
}

/// Two packed words to an R32G32_UINT texture: both channels keep their bits.
#[test]
fn packed_words_of_two_channels_keep_their_bits() {
    let words = [
        0xF40C_0201u32, // s_load_dwordx8 s[8:15], s[2:3], 0
        0xFA00_0000,
        0x7E00_0280, // v_mov_b32 v0, 0
        0x7E02_0280, // v_mov_b32 v1, 0
        0x7E04_02FF, // v_mov_b32 v2, 0x7FA50000
        0x7FA5_0000,
        0x7E06_02FF, // v_mov_b32 v3, 0x5A5A
        0x0000_5A5A,
        0x3808_0702, // v_or_b32 v4, v2, v3
        0x7E0A_02C1, // v_mov_b32 v5, -1
        0x7E0C_0280, // v_mov_b32 v6, 0
        0x7E0E_0280, // v_mov_b32 v7, 0
        0xF020_1F08, // image_store v[4:7], v[0:1], s[8:15] dmask:0xf 2D
        0x0002_0400,
        0xBE84_0380, // s_mov_b32 s4, 0
        0xBE85_0380, // s_mov_b32 s5, 0
    ];
    let program = [TABLE, &words, STORE].concat();
    super::TEST_PACKED_STORE.set(Some(true));
    let got = round_trip(&program, DXGI_FORMAT_R32G32_UINT, 2);
    super::TEST_PACKED_STORE.set(None);
    for (label, texel, _) in got {
        assert_eq!(texel, [0x7FA5_5A5A, 0xFFFF_FFFF], "{label}");
    }
}

/// A typed buffer store of a packed word to an R32_UINT buffer keeps its bits.
#[test]
fn a_typed_buffer_store_of_a_packed_word_keeps_its_bits() {
    let words = [
        0x7E00_0280u32, // v_mov_b32 v0, 0
        0x7E04_02FF,    // v_mov_b32 v2, 0x7FA50000
        0x7FA5_0000,
        0x7E06_02FF, // v_mov_b32 v3, 0x5A5A
        0x0000_5A5A,
        0x3808_0702, // v_or_b32 v4, v2, v3
        0x7E0A_0304, // v_mov_b32 v5, v4
        0x7E0C_0304, // v_mov_b32 v6, v4
        0x7E0E_0304, // v_mov_b32 v7, v4
        0xE01C_2000, // buffer_store_format_xyzw v[4:7], v0, s[20:23], 0 idxen
        0x8005_0400,
        0xBF81_0000, // s_endpgm
    ];
    let program = [TABLE, &words].concat();
    let (texel, data) = ([[0.0; 4]; 1], [0u32; 4]);
    let views = [
        View::Texture(1, 1, &texel),
        View::Texture(1, 1, &texel),
        View::TypedUav {
            data: &data,
            format: DXGI_FORMAT_R32_UINT,
            elem_bytes: 4,
        },
    ];
    for on in [false, true] {
        super::TEST_PACKED_STORE.set(Some(on));
        let shader = build_as(&program, ResourceType::Srv, (4, 0)).expect("translates");
        super::TEST_PACKED_STORE.set(None);
        for (label, got) in run_all(&shader, &views) {
            eprintln!("typed buffer, packed_store={on}, {label}: {:#010x}", got[0][0]);
            if on {
                assert_eq!(got[0][0], 0x7FA5_5A5A, "{label}");
            }
        }
    }
}

/// `DILIH_PACKED_BOOK=<known-shaders.bin>`: the book's programs whose translation the switch
/// changes, by name (offline exploration; nothing of the title's is kept in the tree).
#[test]
#[ignore]
fn programs_the_switch_changes() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let Some(path) = std::env::var_os("DILIH_PACKED_BOOK") else {
        return;
    };
    let book = crate::hwrt::tests::book(std::path::Path::new(&path));
    let next = AtomicUsize::new(0);
    let (same, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let changed = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                while let Some((stage, hash, container)) = book.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let out = [false, true].map(|on| {
                        super::TEST_PACKED_STORE.set(Some(on));
                        super::translate(container).map(|h| h.dxil)
                    });
                    super::TEST_PACKED_STORE.set(None);
                    match (&out[0], &out[1]) {
                        (Ok(off), Ok(on)) if off == on => {
                            same.fetch_add(1, Ordering::Relaxed);
                        }
                        (Ok(_), Ok(_)) => {
                            let name = super::levers::program_name(container).unwrap_or("?");
                            let h: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
                            changed.lock().unwrap().push(format!("{h} stage {stage} {name}"));
                        }
                        _ => {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
    let mut changed = changed.into_inner().unwrap();
    changed.sort();
    for line in &changed {
        eprintln!("changed: {line}");
    }
    eprintln!(
        "{} containers: {} changed, {} the same, {} not translated",
        book.len(),
        changed.len(),
        same.load(Ordering::Relaxed),
        failed.load(Ordering::Relaxed)
    );
}
