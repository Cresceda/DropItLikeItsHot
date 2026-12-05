//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content and by the translator
//! (the BLAKE3 of its sources) and its settings, so a changed translator
//! never serves an old translation. Entries go through
//! `dilih-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use dilih_pipeline::{Cache, Converter};
use dilih_shader::emit::{HostShader, StaticSampler, UserData};
use dilih_shader::resource::RootIndexedView;
use dilih_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "no shader cache"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies a translation beside its container: the translator
/// (the BLAKE3 of its sources, `build.rs`), the settings it runs with, and
/// what it was told of the host. Not our executable: a rebuild of anything
/// else used to translate every shader again.
fn build() -> [u8; 32] {
    // The view heap's null slot differs by host GPU: a translation cached
    // without the clamp must not be served (`host_settings` below).
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        let limit = dilih_shader::emit::loop_limit();
        if limit != dilih_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "DILIH_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        // (Programs with loop limits of their own are keyed apart, `host_shader`.)
        let named = dilih_shader::emit::program_loop_limits();
        if !named.is_empty() {
            tracing::info!(programs = ?named, "DILIH_SHADER_LOOP_LIMIT_OF: these programs' loops stop sooner");
        }
        // (portB) One bump for the whole port (paired form, halves, NaN guard, d16 bits,
        // early depth...): the entry gained `half_views`, so no old entry may be read.
        let mut bytes = b"dilih shader cache key B 1\0".to_vec();
        bytes.extend_from_slice(env!("DILIH_TRANSLATOR").as_bytes());
        // Every `DILIH_*` switch the translator reads, by its own list
        // (`dilih_shader::emit::switch_fingerprint`): a switch that changes the
        // output keys its translations apart without being named below.
        bytes.extend_from_slice(&dilih_shader::emit::switch_fingerprint());
        bytes.extend_from_slice(&limit.to_le_bytes());
        // Which group barriers wait is part of the translation too.
        bytes.push(dilih_shader::emit::group_sync());
        // So are the switches that pick the form of a wave64 program:
        // without them here a run with `DILIH_WAVE_WIDE=0` was
        // served the translations an earlier run of the same
        // executable had cached with the switch unset.
        for name in [
            "DILIH_WAVE_WIDE",
            "DILIH_WAVE_DEEP_SKIPS",
            "DILIH_WAVE_OWN_BITS",
            "DILIH_WAVE_LOCAL",
            "DILIH_F16_NEAREST",
            "DILIH_HELPER_OWN",
            "DILIH_FIRSTLANE_OWN",
            "DILIH_FIRST_HALF",
            "DILIH_STRICT_JOINS",
            "DILIH_MESH_OUTPUT_STRICT",
            "DILIH_BVH_FENCES",
            "DILIH_BVH_BOUNDS",
        ] {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(b'=');
            if let Some(value) = std::env::var_os(name) {
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.push(0);
        }
        // And which clean-up passes ran over the translated code.
        bytes.extend_from_slice(&dilih_shader::emit::shader_opt().to_le_bytes());
        // Native RT (`DILIH_RT_NATIVE=1`, or its aliases `DILIH_RT_V2` / `DILIH_HW_RT`):
        // traversal loops lifted to `RayQuery`, and the unlifted ones always missing.
        // Only when on, so every other run keeps its keys. (The marker's text is the
        // switch's first name; it stays so for every alias.)
        if dilih_shader::emit::hw_rt() {
            bytes.extend_from_slice(b"DILIH_HW_RT=1\0");
            // `DILIH_HW_RT_LIFT=0` (diagnostic): no loop lifted. Only when set.
            if !dilih_shader::emit::hw_rt_lift() {
                bytes.extend_from_slice(b"DILIH_HW_RT_LIFT=0\0");
            }
            // (`DILIH_HW_RT_POSITION_FETCH`, whose value the fingerprint has) Whether it held on this card.
            if dilih_shader::emit::hw_rt_position_fetch() {
                bytes.extend_from_slice(b"position fetch\0");
            }
        }
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in dilih_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    *hash.finalize().as_bytes()
}

/// What tells one set of translations from another ([`build`]).
pub(crate) fn translation() -> [u8; 32] {
    build()
}

/// [`translation`] in hex, the host opened first as a run opens it (what it can do is part of
/// it): for `dilih shaders`' list of the title files it finished under these translations.
pub fn translation_hex() -> String {
    let _ = crate::host::host();
    blake3::Hash::from(build()).to_hex().to_string()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`dilih shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn precompile(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    let misses = MISSES.load(Ordering::Relaxed);
    host_shader(container)?;
    // (Counts other threads' misses too: the caller only adds them up.)
    Ok(MISSES.load(Ordering::Relaxed) == misses)
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    host_shader_as(container, false)
}

/// (`DILIH_SAMPLE_MASK`) [`host_shader`] of a pixel program translated for draws under the
/// console's sample mask (`dilih_shader::emit::with_pixel_mask`), cached under a key of its own.
pub(crate) fn host_shader_masked(container: &[u8]) -> Result<HostShader, String> {
    host_shader_as(container, true)
}

fn host_shader_as(container: &[u8], masked: bool) -> Result<HostShader, String> {
    let translate = |c: &[u8]| {
        let plain = || dilih_shader::emit::translate(c).map_err(|e| e.to_string());
        let run = || if masked { dilih_shader::emit::with_pixel_mask(plain) } else { plain() };
        // (`DILIH_EXACT64=<hash>,...`, `DILIH_SHADER_LOOP_LIMIT_OF`) the program named as the
        // log names it
        let out = if dilih_shader::emit::programs_named_by_hash() {
            let hash = blake3::hash(c).to_hex();
            dilih_shader::emit::with_program(&hash[..16], run)
        } else {
            run()
        };
        // (`DILIH_BARRIER_LOOPS`) a program given an exact form for a barrier in a loop: said
        // where it is translated (a cached translation says nothing)
        if let Some(route) = dilih_shader::emit::barrier_loops::take_route() {
            barrier_route_line(c, route);
        }
        out
    };
    let Some(cache) = CACHE.get() else { return translate(container) };
    // A program with a loop limit of its own (`DILIH_SHADER_LOOP_LIMIT_OF`) has a key of its
    // own, the build's with the limit; every other program keeps the build's, whatever the
    // switch names.
    let mut key = match own_loop_limit(container) {
        Some(limit) => {
            let mut named = blake3::Hasher::new();
            named.update(&build());
            named.update(b"DILIH_SHADER_LOOP_LIMIT_OF=");
            named.update(&limit.to_le_bytes());
            *named.finalize().as_bytes()
        }
        None => build(),
    };
    // (`DILIH_SAMPLE_MASK`) the masked translation beside the plain one, never in its place
    if masked {
        key = *blake3::Hasher::new().update(&key).update(b"DILIH_SAMPLE_MASK pixel mask 1").finalize().as_bytes();
    }
    cached(cache, &key, container, translate)
}

/// The log line of a program `DILIH_BARRIER_LOOPS` routed, with the totals so far.
fn barrier_route_line(container: &[u8], route: dilih_shader::emit::barrier_loops::Route) {
    let hash = blake3::hash(container).to_hex();
    let name = crate::pipeline::program_name(container).unwrap_or_default();
    tracing::info!(
        hash = &hash[..16],
        program = %name,
        "barrier loops (DILIH_BARRIER_LOOPS): {name} {}: {}, {}; {}",
        &hash[..16],
        route.why.text(),
        route.form.text(),
        dilih_shader::emit::barrier_loops::line().unwrap_or_default()
    );
}

/// The loop limit `DILIH_SHADER_LOOP_LIMIT_OF` gives the program in `container`, if any
/// (hashed only when the switch names programs).
fn own_loop_limit(container: &[u8]) -> Option<u32> {
    if dilih_shader::emit::program_loop_limits().is_empty() {
        return None;
    }
    dilih_shader::emit::program_loop_limit(&blake3::hash(container).to_hex()[..16])
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        // The build fingerprint in the input does the versioning.
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        Ok(encode(&shader))
    }
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], container].concat();
    let converter = Translate {
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        if let Some(shader) = std::fs::read(&path).ok().and_then(|b| decode(&b)) {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    // The table places the shader moves halves through.
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    // The table descriptors the code reads; u32::MAX: not known.
    match &s.table_reads {
        None => word(&mut out, u32::MAX),
        Some(reads) => {
            word(&mut out, reads.len() as u32);
            for &(slot, k) in reads {
                word(&mut out, u32::from(slot));
                word(&mut out, k);
            }
        }
    }
    // The ray queries' record after the rest, none for a program without any (so the entries
    // of every other one are as before).
    let q = &s.ray_queries;
    if *q != dilih_shader::emit::RayQueries::default() {
        word(&mut out, q.tlas_srvs.len() as u32);
        for &(tlas, table, dword) in &q.tlas_srvs {
            word(&mut out, u32::from(tlas));
            word(&mut out, u32::from(table));
            word(&mut out, dword);
        }
        word(&mut out, u32::from(q.found[0]) | u32::from(q.found[1]) << 16);
        word(&mut out, u32::from(q.lifted[0]) | u32::from(q.lifted[1]) << 16);
        let why = q.why.as_deref().unwrap_or("");
        word(&mut out, why.len() as u32);
        out.extend(why.as_bytes());
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = r.word()?;
    let table_reads = if n == u32::MAX {
        None
    } else {
        let mut reads = Vec::with_capacity((n as usize).min(1024));
        for _ in 0..n {
            reads.push((u8::try_from(r.word()?).ok()?, r.word()?));
        }
        Some(reads)
    };
    let mut ray_queries = dilih_shader::emit::RayQueries::default();
    if !r.0.is_empty() {
        let n = r.word()?.min(64);
        for _ in 0..n {
            ray_queries.tlas_srvs.push((u8::try_from(r.word()?).ok()?, u8::try_from(r.word()?).ok()?, r.word()?));
        }
        let (found, lifted) = (r.word()?, r.word()?);
        ray_queries.found = [found as u16, (found >> 16) as u16];
        ray_queries.lifted = [lifted as u16, (lifted >> 16) as u16];
        let why = r.list()?;
        if !why.is_empty() {
            ray_queries.why = Some(String::from_utf8(why).ok()?);
        }
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        ray_queries,
        half_views,
        table_reads,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            ray_queries: Default::default(),
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
            half_views: vec![(0, 8), (4, 0)],
            table_reads: Some(vec![(1, 0), (1, 3), (2, u32::MAX)]),
        }
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(cached(&cache, &[8; 32], container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH1 broken").unwrap();
        }
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Failures are not stored.
        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail).is_err());
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader());
        assert_eq!(decode(&bytes), Some(shader()));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
    }
}
