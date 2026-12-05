//! (`DILIH_SAMPLERS_FIXED`, on unless `0`) Static samplers given the same places in the
//! driver's table in every process.
//!
//! The NVIDIA driver keeps static samplers in a table of its own and compiles their places into
//! each pipeline: which place a sampler gets follows the order in which this process first made
//! it. So a pipeline with static samplers made in one process differs from the same pipeline made
//! in another, and the driver's own cache cannot serve it: with `DILIH_SAMPLERS_MADE=1` (the
//! launcher scripts' default) some 870-1,300 such pipelines were compiled at about a second each
//! in every run (run B5-emulated, 2026-12-01), and no warm-up could make them ahead.
//!
//! Here every static sampler a host root signature has used is written down (by its state alone:
//! `static-samplers.bin` beside the pipeline library, only ever added to), and before this process
//! makes its first root signature with static samplers, root signatures holding all of them, in
//! the order they were first written down (so that one met later never moves the others), are
//! made and kept: the table's places of every sampler written down are then the same in every
//! process, the warm-up's included. A sampler met for the first time takes its place after those
//! (and is written down for the next run).
//!
//! A pipeline whose static samplers all had their places from the start ([`all_placed`]) can then
//! be stored in and loaded from the pipeline library like any other (its places are those of
//! every process); one with a sampler met in this run stays as `DILIH_SAMPLERS_MADE` says.
//! Run S2 (2026-12-01) showed the driver's own cache still missing these pipelines across
//! processes, so whether the places really agree is checked by the picture: a library-loaded
//! colour-grading pass with wrong samplers comes out posterized.

use std::collections::HashSet;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

/// One sampler's state as written down: the description's bytes with its register, space and
/// visibility zeroed (they are not the sampler's state).
type Key = [u8; KEY_BYTES];
const KEY_BYTES: usize = std::mem::size_of::<D3D12_STATIC_SAMPLER_DESC>();
const FILE: &str = "static-samplers.bin";
/// Static samplers one root signature holds at most (D3D12: 2032).
const PER_ROOT: usize = 2032;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_SAMPLERS_FIXED").is_none_or(|v| v != "0"))
}

/// (`DILIH_SAMPLERS_FIRST=1`; off by default) The samplers written down get their places when
/// the host device is made ([`at_device`]), before anything else of the process has a static
/// sampler: Streamline (given the device right after, in a run with DLSS only), our own passes
/// (the composer's, the tiles'). Else at the first root signature with static samplers, as
/// before, and a static sampler made before that one moves every place in this process but not
/// in a warm-up's. From OP-lite's `VICTORY_SAMPLERS_KEEP` / VIctory-NVIDIA's
/// `VICTORY_SAMPLER_ORDER` (made "before Streamline has the device": made after it, a run there
/// drew a white material black with the pipelines its warm-up compiled). The library and the
/// warm-up's fingerprint then have keys of their own ([`library_key`], [`fingerprint_part`]):
/// pipelines stored under the old timing are never loaded under the new one.
pub(crate) fn first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on() && std::env::var("DILIH_SAMPLERS_FIRST").is_ok_and(|v| v.trim() == "1"))
}

/// The host device was made ([`first`]).
pub(crate) fn at_device(device: &ID3D12Device) {
    if !first() {
        return;
    }
    if super::library::folder().is_none() {
        tracing::warn!("DILIH_SAMPLERS_FIRST: no pipeline folder yet when the device was made; static samplers get their places at the first root signature");
        return;
    }
    register(device);
}

/// The pipeline library's key for translation `key` ([`first`] gives it another).
pub(crate) fn library_key(key: [u8; 32]) -> [u8; 32] {
    if !first() {
        return key;
    }
    let mut h = blake3::Hasher::new();
    h.update(&key);
    h.update(FIRST_MARK);
    *h.finalize().as_bytes()
}

/// What the warm-up's fingerprint adds ([`first`]; nothing without it).
pub(crate) fn fingerprint_part() -> &'static [u8] {
    if first() { FIRST_MARK } else { &[] }
}

const FIRST_MARK: &[u8] = b"static samplers given their places when the device is made";

fn key(s: &D3D12_STATIC_SAMPLER_DESC) -> Key {
    let mut s = *s;
    s.ShaderRegister = 0;
    s.RegisterSpace = 0;
    s.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    let mut out = [0u8; KEY_BYTES];
    // SAFETY: a plain C struct of KEY_BYTES bytes (no padding: 13 four-byte fields).
    unsafe { std::ptr::copy_nonoverlapping((&raw const s).cast::<u8>(), out.as_mut_ptr(), KEY_BYTES) };
    out
}

fn desc(k: &Key, register: u32) -> D3D12_STATIC_SAMPLER_DESC {
    let mut s = D3D12_STATIC_SAMPLER_DESC::default();
    // SAFETY: as in [`key`].
    unsafe { std::ptr::copy_nonoverlapping(k.as_ptr(), (&raw mut s).cast::<u8>(), KEY_BYTES) };
    s.ShaderRegister = register;
    s
}

struct Book {
    known: HashSet<Key>,
    /// Not yet written.
    new: Vec<Key>,
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);
/// The samplers given their places at the start of this process.
static PLACED: std::sync::LazyLock<Mutex<HashSet<Key>>> = std::sync::LazyLock::new(Mutex::default);

/// Whether every one of `samplers` had its place from the start of this process (so a pipeline
/// with them may be stored in and loaded from the library); false with the switch off.
pub(crate) fn all_placed(samplers: &[D3D12_STATIC_SAMPLER_DESC]) -> bool {
    if !on() || HELD.get().is_none() {
        return false;
    }
    let placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
    !placed.is_empty() && samplers.iter().all(|s| placed.contains(&key(s)))
}
/// The root signatures holding the samplers written down, kept for the process.
static HELD: OnceLock<Vec<ID3D12RootSignature>> = OnceLock::new();
/// Samplers given their places at the start, and met first in this run.
static COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn read() -> Vec<Key> {
    let Some(dir) = super::library::folder() else { return Vec::new() };
    let bytes = std::fs::read(dir.join(FILE)).unwrap_or_default();
    bytes.chunks_exact(KEY_BYTES).map(|c| c.try_into().expect("chunk of KEY_BYTES")).collect()
}

/// Before this process's first root signature with static samplers (`device` its device): the
/// samplers written down, in one sorted order, made first and held.
pub(crate) fn register(device: &ID3D12Device) {
    if !on() {
        return;
    }
    HELD.get_or_init(|| {
        // In the order first written down (a sampler met later never moves the others).
        let mut seen = HashSet::new();
        let keys: Vec<Key> = read().into_iter().filter(|k| seen.insert(*k)).collect();
        *PLACED.lock().unwrap_or_else(|e| e.into_inner()) = keys.iter().copied().collect();
        *BOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Book { known: keys.iter().copied().collect(), new: Vec::new() });
        let mut held = Vec::new();
        for chunk in keys.chunks(PER_ROOT) {
            let samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = chunk.iter().enumerate().map(|(n, k)| desc(k, n as u32)).collect();
            match make(device, &samplers) {
                Ok(r) => held.push(r),
                Err(e) => tracing::warn!(error = %e, "static samplers not given their places (DILIH_SAMPLERS_FIXED)"),
            }
        }
        COUNTS[0].store(keys.len() as u64, std::sync::atomic::Ordering::Relaxed);
        tracing::info!(samplers = keys.len(), roots = held.len(), "static samplers given their places first (DILIH_SAMPLERS_FIXED)");
        held
    });
}

/// The static samplers of a host root signature: those not written down yet are, for the next
/// run.
pub(crate) fn note(samplers: &[D3D12_STATIC_SAMPLER_DESC]) {
    if !on() || samplers.is_empty() {
        return;
    }
    let mut g = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(book) = g.as_mut() else { return };
    for s in samplers {
        let k = key(s);
        if book.known.insert(k) {
            book.new.push(k);
            COUNTS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    if book.new.is_empty() {
        return;
    }
    let Some(dir) = super::library::folder() else { return };
    let bytes: Vec<u8> = book.new.drain(..).flatten().collect();
    let written = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(FILE)).and_then(|mut f| f.write_all(&bytes));
    if let Err(e) = written {
        tracing::warn!(error = %e, "static samplers not written down (DILIH_SAMPLERS_FIXED)");
    } else {
        tracing::info!(new = bytes.len() / KEY_BYTES, so_far = COUNTS[1].load(std::sync::atomic::Ordering::Relaxed), "static samplers met first in this run, written down for the next (DILIH_SAMPLERS_FIXED)");
    }
}

fn make(device: &ID3D12Device, samplers: &[D3D12_STATIC_SAMPLER_DESC]) -> windows::core::Result<ID3D12RootSignature> {
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: 0,
                pParameters: std::ptr::null(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    // SAFETY: the description points at a live array; the blob is read before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_the_state_alone() {
        let a = D3D12_STATIC_SAMPLER_DESC { Filter: D3D12_FILTER(0x15), MaxLOD: 13.0, ShaderRegister: 3, RegisterSpace: 7, ..Default::default() };
        let b = D3D12_STATIC_SAMPLER_DESC { ShaderRegister: 9, RegisterSpace: 1, ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL, ..a };
        assert_eq!(key(&a), key(&b));
        let c = D3D12_STATIC_SAMPLER_DESC { MaxLOD: 12.0, ..a };
        assert_ne!(key(&a), key(&c));
        // Back from a key: the state, at the register asked for.
        let d = desc(&key(&a), 5);
        assert_eq!((d.Filter, d.MaxLOD, d.ShaderRegister, d.RegisterSpace), (a.Filter, a.MaxLOD, 5, 0));
    }
}
