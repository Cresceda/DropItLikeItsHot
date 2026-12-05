//! The low-VRAM / low-RAM profile (`DILIH_LOW_VRAM=auto|0|1|tight|min`, `auto`
//! by default), and what the layer does once the card is past its budget
//! ([`evict`], `DILIH_VRAM_EVICT`).
//!
//! Testers with 8 GB cards saw ray tracing fall to 2-3 fps: the card's
//! memory in use passed the budget the system gives the process, and the
//! driver then paged our memory (ray-tracing structures among it) to the
//! PC's memory, read over the bus. On the development PC (RTX, 16 GB) the
//! layer holds 12 GB three minutes into a run with ray tracing on, with
//! defaults made for that card: 4 GiB of empty texture blocks kept while
//! the card is under 85 %, a BLAS budget of 10 % of the budget up to
//! 1.5 GB, a 174 MB mirror of the title's graphics heap, a pipeline library
//! of up to 2 GB in the PC's memory.
//!
//! The profile is chosen once from the card's budget at the start
//! (`QueryVideoMemoryInfo`, local segment; the host's card if it is made,
//! else the card with the most memory of its own) and the PC's memory:
//!
//! | budget at the start      | tier   | cards                      |
//! |--------------------------|--------|----------------------------|
//! | 10,752 MB or more        | normal  | 12 GB and more            |
//! | 8,704 to 10,751 MB       | low     | 10 and 11 GB              |
//! | 6,656 to 8,703 MB        | tight   | 8 GB                      |
//! | under 6,656 MB           | minimal | 6 GB and less             |
//!
//! A PC with 16.5 GB of RAM or less is "low RAM" in any tier. What each tier
//! sets is [`caps_of`]; every cap is a `DILIH_*` switch of its own, and a
//! switch given wins over the profile. `DILIH_LOW_VRAM=0`: normal whatever
//! the card (the layer as before); `=1`: at least low; `=tight`: tight, and
//! `=min`: minimal (to try a profile on a bigger card).
//!
//! The minimal tier is for 6 GB cards: a budget of about 5,300 to 5,700 MB at
//! the start, by the share of its memory an 8 GB card shows (7,300 to 7,700).
//! Not run on one yet, and its figures are reckoned: with the development
//! card's render targets (2.2 to 3.1 GB, `crate::tiles`' notes) and the card
//! copies of title buffers the start command holds to 768 MB on such a card,
//! textures are left one to two gigabytes of it. Beyond the tight caps it
//! keeps two empty texture blocks, makes new ones only under 84 % of the
//! budget, lets a slot no draw has shown go after 480 frames instead of 900
//! while the card is over its line, and starts host copies of textures of
//! 2,048 texels or more one level further down. The textures that still do
//! not fit are parked whole in the PC's memory by the governor, as in every
//! tier: sharp, slower to sample. Ray tracing has no room on such a card: its
//! line says so, and with it asked for the warning does (below).
//!
//! Ray tracing is not turned off here: the switches that ask for it change
//! the shaders' translation, which the launcher and the script prepare
//! before the layer starts. Their default is off under 10 GB (the
//! launcher's recommendation; the script's `-RayTracing`/`-Dxr` must be
//! given), and both say why. With ray tracing on in the low or tight tier
//! the layer says so once, with the way back.
//!
//! On any card: what the layer does while the PC is short of commit
//! ([`guard`], `DILIH_COMMIT_ROOM_MB`), what of the page files' room to grow
//! counts as commit left ([`pagefile`], `DILIH_COMMIT_GROWABLE`), and the line
//! that says who holds the PC's memory and the card's together ([`owners`],
//! `DILIH_MEMORY_OWNERS`).

use std::sync::OnceLock;

pub(crate) mod census;
pub(crate) mod evict;
pub(crate) mod guard; // short of the PC's commit (DILIH_COMMIT_ROOM_MB)
pub(crate) mod owners; // the memory-by-owner line (DILIH_MEMORY_OWNERS)
pub(crate) mod pagefile; // what the page files can still grow by (DILIH_COMMIT_GROWABLE)

/// Once a second, from the host's sweep (the thread that submits; `video`:
/// `Host::video_memory`): the commit guard ([`guard`]), the spare ray-tracing
/// build memory no build took for a while (`crate::hwrt::trim_spares`, which
/// the guard asks for itself while it is on), and every 5 s the
/// memory-by-owner line ([`owners`]).
pub(crate) fn tick(video: Option<[u64; 4]>) {
    pagefile::tick();
    guard::tick();
    if !guard::on() {
        crate::hwrt::trim_spares(false);
    }
    owners::tick(video);
    // (`DILIH_MI_PURGE_MS`, `DILIH_MI_COMMIT_ON_DEMAND`) mimalloc's settings, when it serves.
    #[cfg(feature = "mimalloc")]
    crate::heap_switch::tune();
}

const MB: u64 = 1 << 20;

/// Budgets at the start under which a card is in the low tier (10.5 GiB: 11 GB cards show
/// 10,000 to 10,600 MB by the shares 12 and 16 GB cards show, 89.6 and 93 %, and were on
/// both sides of the 10,240 this was; 12 GB cards show 11,000 and more)...
pub(crate) const LOW_BELOW_MB: u64 = 10_752;
/// ...in the tight tier...
pub(crate) const TIGHT_BELOW_MB: u64 = 8_704;
/// ...and in the minimal tier: 6.5 GiB, between what 6 GB cards should show
/// (about 5,300 to 5,700 MB) and what 8 GB cards show (7,300 to 7,700).
pub(crate) const MINIMAL_BELOW_MB: u64 = 6_656;
/// Physical memory at or under which the PC is "low RAM" (16 GB PCs show
/// 15.8-16.0 GB).
pub(crate) const LOW_RAM_MB: u64 = 16_896;

/// The profile's tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tier {
    Normal,
    Low,
    Tight,
    Minimal,
}

impl Tier {
    fn name(self) -> &'static str {
        match self {
            Tier::Normal => "normal",
            Tier::Low => "low",
            Tier::Tight => "tight",
            Tier::Minimal => "minimal",
        }
    }

    /// How hard the tier caps: 0 (normal) to 3 (minimal).
    pub(crate) fn level(self) -> u8 {
        match self {
            Tier::Normal => 0,
            Tier::Low => 1,
            Tier::Tight => 2,
            Tier::Minimal => 3,
        }
    }
}

/// `DILIH_LOW_VRAM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Unset or `auto`: by the card's budget.
    Auto,
    /// `0`: normal whatever the card.
    Off,
    /// `1`: by the budget, at least low.
    On,
    /// `tight`: tight whatever the card.
    Tight,
    /// `min`: minimal whatever the card.
    Minimal,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Off => "0",
            Mode::On => "1",
            Mode::Tight => "tight",
            Mode::Minimal => "min",
        }
    }
}

/// [`Mode`] of a `DILIH_LOW_VRAM` value; anything not understood is `auto`.
pub(crate) fn mode_of(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "no") => Mode::Off,
        Some("1" | "on" | "yes" | "low") => Mode::On,
        Some("2" | "tight") => Mode::Tight,
        Some("3" | "min" | "minimal") => Mode::Minimal,
        _ => Mode::Auto,
    }
}

/// The tier for a card whose budget at the start was `budget_mb` (`None`:
/// not known, normal unless asked).
pub(crate) fn tier_of(budget_mb: Option<u64>, mode: Mode) -> Tier {
    let by_budget = match budget_mb {
        Some(b) if b < MINIMAL_BELOW_MB => Tier::Minimal,
        Some(b) if b < TIGHT_BELOW_MB => Tier::Tight,
        Some(b) if b < LOW_BELOW_MB => Tier::Low,
        _ => Tier::Normal,
    };
    match mode {
        Mode::Off => Tier::Normal,
        Mode::Tight => Tier::Tight,
        Mode::Minimal => Tier::Minimal,
        Mode::On if by_budget == Tier::Normal => Tier::Low,
        Mode::On | Mode::Auto => by_budget,
    }
}

/// Whether a PC with `ram_mb` of physical memory is "low RAM" (`None`: not known, no).
pub(crate) fn low_ram_of(ram_mb: Option<u64>) -> bool {
    ram_mb.is_some_and(|mb| mb <= LOW_RAM_MB)
}

/// What the profile sets. Each field is the default of a switch; the switch
/// given wins (at the field's user, or in [`with_env`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Caps {
    pub(crate) tier: Tier,
    pub(crate) low_ram: bool,
    /// Empty 64 MB texture blocks kept while the card has room
    /// (`DILIH_TEXTURE_SPARE_BLOCKS`; `crate::pool`).
    pub(crate) texture_spares: usize,
    /// New texture blocks only under this share (percent) of the budget while
    /// a block has room (`DILIH_POOL_CAP` on by default when `Some`;
    /// `DILIH_POOL_RAW_PCT` sets the share).
    pub(crate) pool_raw_pct: Option<u64>,
    /// The governor's margin under the budget (`DILIH_VRAM_KEEP_FREE_MB`).
    pub(crate) keep_free_mb: u64,
    /// The most bytes of textures parked in the PC's memory (`DILIH_VRAM_PARK_MAX_MB`).
    pub(crate) park_max_mb: u64,
    /// The native-RT BLAS budget: this share (percent) of the card's budget,
    /// between the least and the most (`DILIH_BLAS_BUDGET_SHARE`,
    /// `DILIH_BLAS_BUDGET_LEAST_MB`, `DILIH_BLAS_BUDGET_MB`).
    pub(crate) blas_share: u64,
    pub(crate) blas_least_mb: u64,
    pub(crate) blas_most_mb: u64,
    /// Empty staging blocks kept (the PC's memory; `DILIH_STAGING_SPARE_BLOCKS`;
    /// `None`: as many as texture blocks).
    pub(crate) staging_spares: Option<usize>,
    /// Empty texture blocks kept by the card's room, not all at once below
    /// 85 % (`DILIH_SPARES_BY_HEADROOM`).
    pub(crate) spares_by_headroom: bool,
    /// The pipeline library's files on disk, loaded into the PC's memory, at
    /// most this many MB (`DILIH_PSO_LIBRARY_MB`).
    pub(crate) pso_library_mb: u64,
    /// The graphics heap's mirror in card memory, about 174 MB
    /// (`DILIH_TWIN_MIRROR`; without it the heap stays private write-watched
    /// memory, copied as any other).
    pub(crate) twin_mirror: bool,
    /// Ray-tracing structures (and the heap's mirror) at a high residency
    /// priority: past the budget the driver moves other memory out first
    /// (`DILIH_AS_RESIDENCY_HIGH`).
    pub(crate) as_priority_high: bool,
    /// The reaction past the budget ([`evict`], `DILIH_VRAM_EVICT`).
    pub(crate) evict: bool,
    /// Frames a title slot goes without a draw's table showing it before the
    /// governor may release it while the card is over its line
    /// (`DILIH_SLOT_RELEASE_FRAMES`, at least 240; `crate::governor`).
    pub(crate) slot_release_frames: u64,
    /// Top levels left out of host copies of placed textures of 2,048 texels
    /// or more on both sides, beyond the card's mip drop
    /// (`DILIH_TEXTURE_MIP_DROP_BIG`, 0 to 2; `crate::resource`).
    pub(crate) mip_drop_big: u32,
}

/// The profile's caps for `tier`, on a PC that is `low_ram` or not.
pub(crate) const fn caps_of(tier: Tier, low_ram: bool) -> Caps {
    let normal = Caps {
        tier,
        low_ram,
        texture_spares: 64,
        pool_raw_pct: None,
        keep_free_mb: 512,
        park_max_mb: 4096,
        blas_share: 10,
        blas_least_mb: 256,
        blas_most_mb: 1536,
        staging_spares: None,
        spares_by_headroom: false,
        pso_library_mb: 2048,
        twin_mirror: true,
        as_priority_high: false,
        evict: true,
        slot_release_frames: 900,
        mip_drop_big: 0,
    };
    let caps = match tier {
        Tier::Normal => normal,
        Tier::Low => Caps {
            texture_spares: 16,
            pool_raw_pct: Some(92),
            keep_free_mb: 768,
            blas_share: 8,
            blas_least_mb: 192,
            blas_most_mb: 768,
            staging_spares: Some(4),
            spares_by_headroom: true,
            as_priority_high: true,
            ..normal
        },
        Tier::Tight => Caps {
            texture_spares: 6,
            pool_raw_pct: Some(88),
            keep_free_mb: 1024,
            park_max_mb: 3072,
            blas_share: 6,
            blas_least_mb: 128,
            blas_most_mb: 448,
            staging_spares: Some(2),
            spares_by_headroom: true,
            pso_library_mb: 1024,
            twin_mirror: false,
            as_priority_high: true,
            ..normal
        },
        Tier::Minimal => Caps {
            texture_spares: 2,
            pool_raw_pct: Some(84),
            keep_free_mb: 1024,
            park_max_mb: 3072,
            blas_share: 5,
            blas_least_mb: 96,
            blas_most_mb: 256,
            staging_spares: Some(2),
            spares_by_headroom: true,
            pso_library_mb: 1024,
            twin_mirror: false,
            as_priority_high: true,
            slot_release_frames: 480,
            mip_drop_big: 1,
            ..normal
        },
    };
    if low_ram {
        Caps {
            park_max_mb: if caps.park_max_mb < 2048 { caps.park_max_mb } else { 2048 },
            staging_spares: Some(match caps.staging_spares {
                Some(n) if n < 2 => n,
                _ => 2,
            }),
            pso_library_mb: if caps.pso_library_mb < 1024 { caps.pso_library_mb } else { 1024 },
            ..caps
        }
    } else {
        caps
    }
}

/// `caps` with the profile's own switches given in `get` (the environment):
/// those of the fields no other code reads a switch for.
pub(crate) fn with_env(caps: Caps, get: impl Fn(&str) -> Option<String>) -> Caps {
    let number = |name: &str| get(name).and_then(|v| v.trim().parse::<u64>().ok());
    let flag = |name: &str, default: bool| get(name).map_or(default, |v| v.trim() != "0");
    Caps {
        texture_spares: number("DILIH_TEXTURE_SPARE_BLOCKS").map_or(caps.texture_spares, |n| n.clamp(2, 256) as usize),
        blas_share: number("DILIH_BLAS_BUDGET_SHARE").map_or(caps.blas_share, |n| n.clamp(1, 50)),
        blas_least_mb: number("DILIH_BLAS_BUDGET_LEAST_MB").map_or(caps.blas_least_mb, |n| n.max(32)),
        blas_most_mb: number("DILIH_BLAS_BUDGET_MB").map_or(caps.blas_most_mb, |n| n.max(64)),
        twin_mirror: flag("DILIH_TWIN_MIRROR", caps.twin_mirror),
        as_priority_high: flag("DILIH_AS_RESIDENCY_HIGH", caps.as_priority_high),
        evict: flag("DILIH_VRAM_EVICT", caps.evict),
        mip_drop_big: number("DILIH_TEXTURE_MIP_DROP_BIG").map_or(caps.mip_drop_big, |n| n.min(2) as u32),
        ..caps
    }
}

/// The profile chosen at the start.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Profile {
    /// The card's budget at the start, and the PC's physical memory (bytes; `None`: not known).
    pub(crate) budget: Option<u64>,
    pub(crate) ram: Option<u64>,
    pub(crate) mode: Mode,
    pub(crate) caps: Caps,
}

/// The profile, chosen once (and said once).
pub(crate) fn profile() -> &'static Profile {
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    PROFILE.get_or_init(|| {
        let budget = start_budget();
        let ram = physical_memory();
        let mode = mode_of(std::env::var("DILIH_LOW_VRAM").ok().as_deref());
        let tier = tier_of(budget.map(|b| b / MB), mode);
        let caps = with_env(caps_of(tier, low_ram_of(ram.map(|r| r / MB))), |name| std::env::var(name).ok());
        let profile = Profile { budget, ram, mode, caps };
        say(&profile);
        profile
    })
}

/// The profile's caps. In unit tests the normal ones, whatever the PC.
pub(crate) fn caps() -> &'static Caps {
    #[cfg(test)]
    {
        static NORMAL: Caps = caps_of(Tier::Normal, false);
        &NORMAL
    }
    #[cfg(not(test))]
    {
        &profile().caps
    }
}

/// The card's local budget now: the host's card if it is made already (never
/// made here), else the hardware card with the most memory of its own.
fn start_budget() -> Option<u64> {
    if let Some(host) = crate::host::made_host() {
        return host.video_memory().map(|[budget, ..]| budget);
    }
    use windows::Win32::Graphics::Dxgi::*;
    // SAFETY: plain DXGI queries on objects of our own.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let mut best: Option<(u64, IDXGIAdapter1)> = None;
        for index in 0..16 {
            let Ok(adapter) = factory.EnumAdapters1(index) else { break };
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let own = desc.DedicatedVideoMemory as u64;
            if best.as_ref().is_none_or(|(most, _)| own > *most) {
                best = Some((own, adapter));
            }
        }
        let (_, adapter) = best?;
        let adapter: IDXGIAdapter3 = windows::core::Interface::cast(&adapter).ok()?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()?;
        (info.Budget > 0).then_some(crate::hostcaps::budget(info.Budget))
    }
}

/// The PC's physical memory in bytes.
fn physical_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
}

/// Which ray tracing is asked for, if any (for the profile's line).
fn ray_tracing_asked() -> Option<&'static str> {
    if crate::hwrt::rt_native_switch() {
        Some("native ray tracing (DILIH_RT_NATIVE)")
    } else if crate::switch::on("DILIH_DXR") {
        Some("legacy DXR (DILIH_DXR)")
    } else if std::env::var_os("DILIH_BVH_BUILDER").is_some_and(|v| v == "1") {
        Some("the title's ray casting (DILIH_BVH_BUILDER)")
    } else {
        None
    }
}

/// The profile's line, and with ray tracing on a small card the warning.
fn say(p: &Profile) {
    let c = &p.caps;
    let mb = |v: Option<u64>| v.map_or_else(|| "?".to_owned(), |b| (b / MB).to_string());
    let given = |name: &str| if std::env::var_os(name).is_some() { " (given)" } else { "" };
    tracing::info!(
        "low-VRAM profile {} (DILIH_LOW_VRAM={}): card budget at the start {} MB, the PC's memory {} MB{}; \
         empty texture blocks kept {} (DILIH_TEXTURE_SPARE_BLOCKS), new texture blocks under {} (DILIH_POOL_CAP, DILIH_POOL_RAW_PCT{}), \
         {} MB of the budget kept free (DILIH_VRAM_KEEP_FREE_MB{}), textures parked in the PC's memory at most {} MB (DILIH_VRAM_PARK_MAX_MB{}), \
         BLAS budget {} % of the card's budget between {} and {} MB (DILIH_BLAS_BUDGET_SHARE, _LEAST_MB, _MB), \
         empty staging blocks {} (DILIH_STAGING_SPARE_BLOCKS{}), blocks kept by headroom {} (DILIH_SPARES_BY_HEADROOM{}), \
         pipeline library at most {} MB (DILIH_PSO_LIBRARY_MB{}), graphics heap mirror {} (DILIH_TWIN_MIRROR), \
         ray-tracing structures at high residency {} (DILIH_AS_RESIDENCY_HIGH), past the budget the layer trims and evicts {} (DILIH_VRAM_EVICT), \
         slots no draw shows released after {} frames over the line (DILIH_SLOT_RELEASE_FRAMES{}), textures of 2,048 texels or more {} more levels down (DILIH_TEXTURE_MIP_DROP_BIG)",
        c.tier.name(),
        p.mode.name(),
        mb(p.budget),
        mb(p.ram),
        if c.low_ram { ", low RAM" } else { "" },
        c.texture_spares,
        c.pool_raw_pct.map_or_else(|| "the script's share (off unless given)".to_owned(), |p| format!("{p} % of the budget")),
        given("DILIH_POOL_RAW_PCT"),
        c.keep_free_mb,
        given("DILIH_VRAM_KEEP_FREE_MB"),
        c.park_max_mb,
        given("DILIH_VRAM_PARK_MAX_MB"),
        c.blas_share,
        c.blas_least_mb,
        c.blas_most_mb,
        c.staging_spares.map_or_else(|| "as texture blocks".to_owned(), |n| n.to_string()),
        given("DILIH_STAGING_SPARE_BLOCKS"),
        if c.spares_by_headroom { "on" } else { "off" },
        given("DILIH_SPARES_BY_HEADROOM"),
        c.pso_library_mb,
        given("DILIH_PSO_LIBRARY_MB"),
        if c.twin_mirror { "on" } else { "off" },
        if c.as_priority_high { "on" } else { "off" },
        if c.evict { "on" } else { "off" },
        c.slot_release_frames,
        given("DILIH_SLOT_RELEASE_FRAMES"),
        c.mip_drop_big,
    );
    if let Some(text) = ray_tracing_line(c.tier, ray_tracing_asked(), &mb(p.budget)) {
        if ray_tracing_asked().is_some() {
            tracing::warn!("{text}");
        } else {
            tracing::info!("{text}");
        }
    }
}

/// What the profile says of ray tracing on a card of `tier` (budget `budget_mb`, as text)
/// with `asked` asked for (`None`: off): nothing on a normal card or with ray tracing off
/// above the minimal tier; on a minimal card that ray tracing is off as it should be, or,
/// asked for, that the card has no room for it; in the low and tight tiers the warning
/// with the way back.
pub(crate) fn ray_tracing_line(tier: Tier, asked: Option<&str>, budget_mb: &str) -> Option<String> {
    match (tier, asked) {
        (Tier::Normal, _) | (Tier::Low | Tier::Tight, None) => None,
        (Tier::Minimal, None) => Some(format!(
            "ray tracing is off, as it should be on this card (a budget of {budget_mb} MB, minimal tier: 6 GB cards and less): the launcher's \
             default is RTX Off under 10 GB and the script asks for ray tracing only with -RayTracing / -Dxr / -Raycast. Its structures \
             and the title's textures do not both fit such a card"
        )),
        (Tier::Minimal, Some(rt)) => Some(format!(
            "{rt} is on with a card budget of {budget_mb} MB (minimal tier: 6 GB cards and less): this card has no room for ray tracing. \
             Its structures are held to 256 MB and still take what the textures need; past the budget the driver pages the card's \
             memory to the PC's and the game falls to a few fps. Choose RTX Off in the launcher (the script without -RayTracing / \
             -Dxr / -Raycast): it is the default on this card"
        )),
        (tier, Some(rt)) => Some(format!(
            "{rt} is on with a card budget of {budget_mb} MB ({} tier): past the budget the driver pages the card's memory to the PC's and \
             ray tracing can fall to a few fps. The low-VRAM profile caps its structures; if it still falls, RTX Off in the launcher \
             (the script without -RayTracing / -Dxr / -Raycast) is the default for cards under 10 GB",
            tier.name()
        )),
    }
}

/// Raises `object` (a ray-tracing structure or the heap's mirror) to a high
/// residency priority where the profile asks for it ([`Caps::as_priority_high`]).
pub(crate) fn raise(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, object: &impl windows::core::Interface) {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;
    if !caps().as_priority_high {
        return;
    }
    let (Ok(device), Ok(pageable)) = (device.cast::<ID3D12Device1>(), object.cast::<ID3D12Pageable>()) else {
        return;
    };
    // SAFETY: a live object of the device's; one priority for one object.
    let _ = unsafe { device.SetResidencyPriority(1, &Some(pageable), &D3D12_RESIDENCY_PRIORITY_HIGH) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The profile of this PC is chosen once, from its own budget and switches.
    #[test]
    fn the_profile_is_chosen_once_from_the_budget() {
        let p = profile();
        assert!(std::ptr::eq(p, profile()));
        assert_eq!(p.caps.tier, tier_of(p.budget.map(|b| b / MB), p.mode));
        assert_eq!(p.caps.low_ram, low_ram_of(p.ram.map(|r| r / MB)));
    }

    #[test]
    fn the_tier_follows_the_budget_at_the_start() {
        // RTX 5080 16 GB: 15,209 MB (the development PC's log).
        assert_eq!(tier_of(Some(15_209), Mode::Auto), Tier::Normal);
        // RTX 5070 12 GB: 11,008 MB.
        assert_eq!(tier_of(Some(11_008), Mode::Auto), Tier::Normal);
        // RTX 3080 10 GB: about 9,500 MB.
        assert_eq!(tier_of(Some(9_500), Mode::Auto), Tier::Low);
        // GTX 1080 Ti / RTX 2080 Ti 11 GB: about 10,000 to 10,600 MB (DILIH_PRETEND_GPU=pascal: 10,496).
        assert_eq!(tier_of(Some(10_090), Mode::Auto), Tier::Low);
        assert_eq!(tier_of(Some(10_496), Mode::Auto), Tier::Low);
        assert_eq!(tier_of(Some(10_600), Mode::Auto), Tier::Low);
        // 8 GB cards: 7,300-7,700 MB.
        assert_eq!(tier_of(Some(7_620), Mode::Auto), Tier::Tight);
        assert_eq!(tier_of(Some(7_300), Mode::Auto), Tier::Tight);
        // 6 GB cards: about 5,300-5,700 MB; 4 GB cards: about 3,500.
        assert_eq!(tier_of(Some(5_600), Mode::Auto), Tier::Minimal);
        assert_eq!(tier_of(Some(5_300), Mode::Auto), Tier::Minimal);
        assert_eq!(tier_of(Some(3_500), Mode::Auto), Tier::Minimal);
        // Edges.
        assert_eq!(tier_of(Some(LOW_BELOW_MB), Mode::Auto), Tier::Normal);
        assert_eq!(tier_of(Some(LOW_BELOW_MB - 1), Mode::Auto), Tier::Low);
        assert_eq!(tier_of(Some(TIGHT_BELOW_MB), Mode::Auto), Tier::Low);
        assert_eq!(tier_of(Some(TIGHT_BELOW_MB - 1), Mode::Auto), Tier::Tight);
        assert_eq!(tier_of(Some(MINIMAL_BELOW_MB), Mode::Auto), Tier::Tight);
        assert_eq!(tier_of(Some(MINIMAL_BELOW_MB - 1), Mode::Auto), Tier::Minimal);
        // Not known: normal.
        assert_eq!(tier_of(None, Mode::Auto), Tier::Normal);
    }

    #[test]
    fn the_switch_forces_or_lifts_the_profile() {
        assert_eq!(tier_of(Some(7_620), Mode::Off), Tier::Normal);
        assert_eq!(tier_of(Some(15_209), Mode::On), Tier::Low);
        assert_eq!(tier_of(Some(7_620), Mode::On), Tier::Tight, "1 is at least low");
        assert_eq!(tier_of(None, Mode::On), Tier::Low);
        assert_eq!(tier_of(Some(15_209), Mode::Tight), Tier::Tight);
        assert_eq!(tier_of(Some(5_600), Mode::Tight), Tier::Tight, "tight is tight on a smaller card too");
        assert_eq!(tier_of(Some(15_209), Mode::Minimal), Tier::Minimal);
        assert_eq!(tier_of(None, Mode::Minimal), Tier::Minimal);
        assert_eq!(tier_of(Some(5_600), Mode::Off), Tier::Normal);
        assert_eq!(tier_of(Some(5_600), Mode::On), Tier::Minimal, "1 is at least low");
        assert_eq!(mode_of(Some("min")), Mode::Minimal);
        assert_eq!(mode_of(Some(" Minimal ")), Mode::Minimal);
        assert_eq!(mode_of(Some("3")), Mode::Minimal);
        assert_eq!(mode_of(None), Mode::Auto);
        assert_eq!(mode_of(Some("auto")), Mode::Auto);
        assert_eq!(mode_of(Some(" 0 ")), Mode::Off);
        assert_eq!(mode_of(Some("1")), Mode::On);
        assert_eq!(mode_of(Some("Tight")), Mode::Tight);
        assert_eq!(mode_of(Some("what")), Mode::Auto);
    }

    #[test]
    fn low_ram_is_sixteen_gigabytes_or_less() {
        assert!(low_ram_of(Some(16_270)));
        assert!(low_ram_of(Some(8_000)));
        assert!(!low_ram_of(Some(32_400)), "the development PC: 31.6 GB");
        assert!(!low_ram_of(Some(24_000)));
        assert!(!low_ram_of(None));
    }

    #[test]
    fn the_normal_caps_are_the_layer_as_before() {
        let c = caps_of(Tier::Normal, false);
        assert_eq!(c.texture_spares, 64, "pool::SPARE_KEPT");
        assert_eq!(c.pool_raw_pct, None);
        assert_eq!(c.keep_free_mb, 512);
        assert_eq!(c.park_max_mb, 4096);
        assert_eq!((c.blas_share, c.blas_least_mb, c.blas_most_mb), (10, 256, 1536), "hwrt's BLAS budget");
        assert_eq!(c.staging_spares, None);
        assert!(!c.spares_by_headroom);
        assert_eq!(c.pso_library_mb, 2048);
        assert!(c.twin_mirror);
        assert!(!c.as_priority_high);
        assert!(c.evict);
        assert_eq!(c.slot_release_frames, 900, "governor::release_frames");
        assert_eq!(c.mip_drop_big, 0);
    }

    #[test]
    fn smaller_tiers_cap_harder() {
        let [n, l, t] = [Tier::Normal, Tier::Low, Tier::Tight].map(|tier| caps_of(tier, false));
        assert!(n.texture_spares > l.texture_spares && l.texture_spares > t.texture_spares);
        assert!(n.keep_free_mb < l.keep_free_mb && l.keep_free_mb < t.keep_free_mb);
        assert!(n.blas_most_mb > l.blas_most_mb && l.blas_most_mb > t.blas_most_mb);
        assert!(n.blas_share > l.blas_share && l.blas_share > t.blas_share);
        assert!(l.pool_raw_pct > t.pool_raw_pct && t.pool_raw_pct.is_some());
        assert!(l.twin_mirror && !t.twin_mirror);
        assert!(l.as_priority_high && t.as_priority_high);
        assert_eq!(t.staging_spares, Some(2));
        // An 8 GB card's BLAS budget: 6 % of 7,620 MB, 457 MB, capped at 448.
        assert_eq!((7_620 / 100 * t.blas_share).clamp(t.blas_least_mb, t.blas_most_mb), 448);
    }

    /// The minimal tier (6 GB cards) caps no looser than tight anywhere, and harder where the
    /// card's memory is at stake: empty texture blocks, the share new blocks stop at, the
    /// BLAS budget, how long an unshown slot is kept, big textures' top levels.
    #[test]
    fn the_minimal_tier_caps_harder_than_tight() {
        let [t, m] = [Tier::Tight, Tier::Minimal].map(|tier| caps_of(tier, false));
        assert_eq!(m.tier, Tier::Minimal);
        assert_eq!((t.texture_spares, m.texture_spares), (6, 2));
        assert_eq!((t.pool_raw_pct, m.pool_raw_pct), (Some(88), Some(84)));
        assert!(m.keep_free_mb >= t.keep_free_mb && m.keep_free_mb == 1024);
        assert!(m.park_max_mb <= t.park_max_mb);
        assert!(m.blas_share < t.blas_share && m.blas_least_mb < t.blas_least_mb && m.blas_most_mb < t.blas_most_mb);
        // A 6 GB card's BLAS budget, if ray tracing is asked for all the same: 5 % of
        // 5,600 MB, 280 MB, capped at 256.
        assert_eq!((5_600 / 100 * m.blas_share).clamp(m.blas_least_mb, m.blas_most_mb), 256);
        assert_eq!(m.staging_spares, Some(2));
        assert!(m.spares_by_headroom && !m.twin_mirror && m.as_priority_high && m.evict);
        assert!(m.pso_library_mb <= t.pso_library_mb);
        assert_eq!((t.slot_release_frames, m.slot_release_frames), (900, 480));
        assert_eq!((t.mip_drop_big, m.mip_drop_big), (0, 1));
        // The tiers in order, each no looser than the one before.
        let all = [Tier::Normal, Tier::Low, Tier::Tight, Tier::Minimal];
        assert_eq!(all.map(Tier::level), [0, 1, 2, 3]);
        for pair in all.windows(2) {
            let (a, b) = (caps_of(pair[0], false), caps_of(pair[1], false));
            assert!(b.texture_spares < a.texture_spares, "{pair:?}");
            assert!(b.keep_free_mb >= a.keep_free_mb, "{pair:?}");
            assert!(b.blas_most_mb < a.blas_most_mb && b.blas_share < a.blas_share, "{pair:?}");
            assert!(b.slot_release_frames <= a.slot_release_frames && b.mip_drop_big >= a.mip_drop_big, "{pair:?}");
        }
        // Low RAM caps the PC's side of it as in every tier.
        let low_ram = caps_of(Tier::Minimal, true);
        assert!(low_ram.park_max_mb <= 2048 && low_ram.pso_library_mb <= 1024);
        assert_eq!(low_ram.texture_spares, m.texture_spares);
    }

    /// Ray tracing on a 6 GB card: off is said to be right, on is said to have no room; the
    /// tiers above keep their warning, and a normal card says nothing.
    #[test]
    fn the_minimal_tier_says_ray_tracing_is_off_and_warns_when_it_is_not() {
        let off = ray_tracing_line(Tier::Minimal, None, "5600").unwrap();
        assert!(off.contains("ray tracing is off, as it should be"), "{off}");
        assert!(off.contains("5600 MB") && off.contains("minimal tier"), "{off}");
        let on = ray_tracing_line(Tier::Minimal, Some("native ray tracing (DILIH_RT_NATIVE)"), "5600").unwrap();
        assert!(on.starts_with("native ray tracing (DILIH_RT_NATIVE) is on"), "{on}");
        assert!(on.contains("no room for ray tracing") && on.contains("RTX Off"), "{on}");
        let tight = ray_tracing_line(Tier::Tight, Some("legacy DXR (DILIH_DXR)"), "7620").unwrap();
        assert!(tight.contains("(tight tier)") && tight.contains("under 10 GB"), "{tight}");
        assert!(ray_tracing_line(Tier::Low, Some("x"), "9500").unwrap().contains("(low tier)"));
        assert_eq!(ray_tracing_line(Tier::Tight, None, "7620"), None);
        assert_eq!(ray_tracing_line(Tier::Low, None, "9500"), None);
        assert_eq!(ray_tracing_line(Tier::Normal, None, "15209"), None);
        assert_eq!(ray_tracing_line(Tier::Normal, Some("x"), "15209"), None);
    }

    #[test]
    fn low_ram_caps_the_pcs_side_in_every_tier() {
        for tier in [Tier::Normal, Tier::Low, Tier::Tight, Tier::Minimal] {
            let c = caps_of(tier, true);
            assert!(c.low_ram);
            assert!(c.park_max_mb <= 2048);
            assert_eq!(c.staging_spares, Some(2));
            assert!(c.pso_library_mb <= 1024);
            // The card's side stays the tier's.
            assert_eq!(c.texture_spares, caps_of(tier, false).texture_spares);
            assert_eq!(c.blas_most_mb, caps_of(tier, false).blas_most_mb);
        }
    }

    #[test]
    fn a_switch_given_wins_over_the_profile() {
        let tight = caps_of(Tier::Tight, false);
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
        };
        assert_eq!(with_env(tight, env(&[])), tight);
        let c = with_env(
            tight,
            env(&[
                ("DILIH_TEXTURE_SPARE_BLOCKS", "32"),
                ("DILIH_BLAS_BUDGET_SHARE", "12"),
                ("DILIH_BLAS_BUDGET_MB", "1024"),
                ("DILIH_BLAS_BUDGET_LEAST_MB", "8"),
                ("DILIH_TWIN_MIRROR", "1"),
                ("DILIH_AS_RESIDENCY_HIGH", "0"),
                ("DILIH_VRAM_EVICT", "0"),
            ]),
        );
        assert_eq!(c.texture_spares, 32);
        assert_eq!((c.blas_share, c.blas_least_mb, c.blas_most_mb), (12, 32, 1024));
        assert!(c.twin_mirror && !c.as_priority_high && !c.evict);
        // Out of range: held to the bounds; not a number: the profile's.
        let c = with_env(tight, env(&[("DILIH_TEXTURE_SPARE_BLOCKS", "0"), ("DILIH_BLAS_BUDGET_SHARE", "x")]));
        assert_eq!(c.texture_spares, 2);
        assert_eq!(c.blas_share, tight.blas_share);
        // Big textures' further levels: given, it wins either way (0 lifts the minimal tier's).
        let minimal = caps_of(Tier::Minimal, false);
        assert_eq!(with_env(minimal, env(&[("DILIH_TEXTURE_MIP_DROP_BIG", "0")])).mip_drop_big, 0);
        assert_eq!(with_env(tight, env(&[("DILIH_TEXTURE_MIP_DROP_BIG", "1")])).mip_drop_big, 1);
        assert_eq!(with_env(tight, env(&[("DILIH_TEXTURE_MIP_DROP_BIG", "9")])).mip_drop_big, 2, "at most 2");
    }
}
