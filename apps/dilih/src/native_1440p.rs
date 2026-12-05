//! A 2560x1440 SDR display for the supported Series X retail image (the game,
//! 1.0.2.1): the title presents at 3840x2160 on Series X, its scene drawn at
//! 2560x1440 and scaled up by its own temporal pass. With 1440p asked for
//! (`DILIH_NATIVE_1440P=1`, or `DILIH_RENDER_1080P=1` for a 1920x1080
//! scene scaled to 1440p), the image's SDR display mode, the scanout
//! reservation, the temporal scene scale and the Settings viewport load are
//! patched before it is mapped: the title then makes a 1440p output, and no
//! 4K pass runs.
//!
//! On the Series S profile the output size is not the SDR mode's but the
//! title's settings' (its Series S preset: 1920x1080, with the legacy
//! interface flag and its 3840x2160 size). There the settings get a 2560x1440
//! output each time they are stored (a code cave after the settings copy, as
//! jaxe++ does it), the title's own output reservation is grown to fit and
//! its render-target pool and page budget take the Series X sizes; the SDR
//! mode and the Settings viewport load stay stock (`series_s`).
//!
//! Every field is checked against the stock bytes first: another build is
//! refused, not patched.

use anyhow::{Context, Result, ensure};
use dilih_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use dilih_hle::streamline::Mode;
use dilih_loader::PreparedImage;

/// Whether `bytes` are the stock ones whose BLAKE3 hash (hex) is `hash`.
/// The stock bytes of each place patched are kept as their hash only: no
/// bytes of the title are in this repository.
fn same(bytes: &[u8], hash: &str) -> bool {
    blake3::hash(bytes).to_hex().as_str() == hash
}

pub(super) const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
pub(super) const WIDTH: u32 = 2560;
pub(super) const HEIGHT: u32 = 1440;
const SDR_MODE: u32 = 0x0615_c100;
const STOCK_SDR_MODE: &str = "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf";
/// `mov ecx, 0x4000000`: the output buffers' reservation the title picks on
/// Series X (two 3840x2160 surfaces).
const SCANOUT_RESERVATION: u32 = 0x0247_ad4a;
const STOCK_SCANOUT_RESERVATION: [u8; 5] = [0xb9, 0, 0, 0, 4];
/// `mov eax, 0x5200000`, the instruction before: the reservation the title's
/// console check picks on Series S (`cmovne`). There it holds two 3840x2160
/// legacy interface surfaces and two output-sized buffers, 1920x1080 ones
/// at stock: 1440p buffers do not fit. Written on Series S only, so a
/// Series X image is the same as before byte for byte.
const SERIES_S_RESERVATION: u32 = 0x0247_ad45;
const STOCK_SERIES_S_RESERVATION: [u8; 5] = [0xb8, 0, 0, 0x20, 5];
const LEGACY_UI: (u32, u32) = (3840, 2160);
const TEMPORAL_SCALE: u32 = 0x028f_1e7e;
const UI_VIEWPORT_LOAD: u32 = 0x0580_48d4;

/// The settings collection's copy (`0x1D70750`), which every settings store
/// goes through: its last store of the video block and the `vzeroupper`
/// after it (11 bytes). The video settings start at collection `+0x450`: the
/// legacy interface flag is at `+0x638` (byte), its size at `+0x63C/+0x640`
/// and the output size at `+0x654/+0x658`.
const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: &str = "9d8829e6720f7624fd7004b8905ccfd6e1d9c6610ec186100f8350e091344038";
const SETTINGS_COPY_LEN: usize = 11;
/// The title's memory pools are sized per console from a table of two rows
/// (`0x6186250`, 0x50 bytes each: Series S, then Series X), copied at start
/// (`0x1E1CED0`). Pool 2 (`+0x18` in a row) holds the render targets: 1277
/// MiB on Series S, made for a 1080p output, and 2199 MiB on Series X. With
/// a 1440p output it ran out a few seconds into loading the world (the
/// title's allocation failure, `int3` at `0x2219650`, for a 2 MiB block).
const SERIES_S_RENDER_POOL: u32 = 0x0618_6268;
const SERIES_X_RENDER_POOL: u32 = 0x0618_62b8;
const STOCK_SERIES_S_RENDER_POOL: u64 = 0x4fd0_0000;
const STOCK_SERIES_X_RENDER_POOL: u64 = 0x8970_0000;
/// A second render-target budget, in 64 KiB pages (`0x1D488A0`: `mov eax,
/// 0x1290; mov esi, 0x2C60; cmovne rsi, rax` on the console check): 297 MiB
/// on Series S, 710 MiB on Series X. The title checks each frame's need
/// against it (`int3` at `0x2473E88`); a 1440p output needed 374 MiB on
/// Series S, about 4 s after the first present.
const SERIES_S_TARGET_PAGES: u32 = 0x01d4_88ac;
const STOCK_SERIES_S_TARGET_PAGES: [u8; 5] = [0xb8, 0x90, 0x12, 0, 0];
const SERIES_X_TARGET_PAGES: u32 = 0x01d4_88b1;
const STOCK_SERIES_X_TARGET_PAGES: [u8; 5] = [0xbe, 0x60, 0x2c, 0, 0];
/// Padding (`int3`) between two functions, inside the mapped code.
const SETTINGS_CAVE: u32 = 0x055f_f285;
const SETTINGS_CAVE_LEN: usize = 59;

/// Patches `image` for a 2560x1440 output; the scene is drawn at 2560x1440,
/// or at 1920x1080 with `render_1080p`. With `series_s` (the Series S
/// profile) the output size goes into the title's settings instead of the
/// SDR mode (see the module notes), and its own reservation is grown to two
/// legacy interface surfaces and two 1440p buffers. Returns the scene's size.
pub(super) fn prepare(image: &mut PreparedImage, render_1080p: bool, series_s: bool) -> Result<(u32, u32)> {
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "1440p output is only known for the retail build {RETAIL_BUILD}"
    );
    let scale = field::<4>(image, TEMPORAL_SCALE)?;
    ensure!(*scale == (2.0f32 / 3.0).to_le_bytes(), "unexpected Series X temporal scene scale");

    if series_s {
        series_s_output(image)?;
    } else {
        let mode = field::<16>(image, SDR_MODE)?;
        ensure!(same(&mode[..], STOCK_SDR_MODE), "unexpected Series X SDR mode");
        mode[..4].copy_from_slice(&WIDTH.to_le_bytes());
        mode[4..8].copy_from_slice(&HEIGHT.to_le_bytes());
        // Two 1440p scanout buffers.
        let size = reservation(&[(WIDTH, HEIGHT)])?;
        set_size(field::<5>(image, SCANOUT_RESERVATION)?, &STOCK_SCANOUT_RESERVATION, size, "Series X")?;
        // Settings lays out its preview panels with a viewport setter of its
        // own that loads the legacy UI size (3840x2160) even when a 1440p UI
        // surface was made: it reads the selected SDR mode instead.
        let viewport = field::<8>(image, UI_VIEWPORT_LOAD)?;
        ensure!(
            *viewport == [0xc5, 0xfb, 0x10, 0x0d, 0x10, 0xf0, 0x13, 0x05],
            "unexpected Settings viewport size load"
        );
        let displacement = (SDR_MODE as i32) - (UI_VIEWPORT_LOAD as i32 + 8);
        viewport[4..].copy_from_slice(&displacement.to_le_bytes());
    }

    let (render_width, render_height) = if render_1080p { (1920, 1080) } else { (WIDTH, HEIGHT) };
    *field::<4>(image, TEMPORAL_SCALE)? = (render_width as f32 / WIDTH as f32).to_le_bytes();
    Ok((render_width, render_height))
}

/// Series S: its output follows the settings, not the SDR mode. Patching only
/// the SDR mode left a 1920x1080 output in the grown reservation: 13.375 MiB
/// over, past the title's check that at most 0x1FFFFF is left (`int3` at
/// `0x247AF2D`). So the reservation (two legacy surfaces, two 1440p buffers)
/// and the settings' output size are written together; the Series X
/// reservation (not picked on Series S) gets the same size, as jaxe++ has it.
/// The render-target pool and page budget take the Series X sizes, which
/// hold a 1440p output there. All eight places are checked before any is
/// written.
fn series_s_output(image: &mut PreparedImage) -> Result<()> {
    ensure!(
        *field::<5>(image, SERIES_S_TARGET_PAGES)? == STOCK_SERIES_S_TARGET_PAGES
            && *field::<5>(image, SERIES_X_TARGET_PAGES)? == STOCK_SERIES_X_TARGET_PAGES,
        "unexpected render-target page budgets"
    );
    ensure!(
        u64::from_le_bytes(*field::<8>(image, SERIES_S_RENDER_POOL)?) == STOCK_SERIES_S_RENDER_POOL
            && u64::from_le_bytes(*field::<8>(image, SERIES_X_RENDER_POOL)?) == STOCK_SERIES_X_RENDER_POOL,
        "unexpected render-target pool sizes"
    );
    ensure!(*field::<5>(image, SCANOUT_RESERVATION)? == STOCK_SCANOUT_RESERVATION, "unexpected Series X scanout reservation");
    ensure!(*field::<5>(image, SERIES_S_RESERVATION)? == STOCK_SERIES_S_RESERVATION, "unexpected Series S scanout reservation");
    ensure!(same(&field::<SETTINGS_COPY_LEN>(image, SETTINGS_COPY)?[..], STOCK_SETTINGS_COPY), "unexpected settings copy");
    ensure!(field::<SETTINGS_CAVE_LEN>(image, SETTINGS_CAVE)?.iter().all(|b| *b == 0xcc), "settings cave is not free padding");
    let size = reservation(&[LEGACY_UI, (WIDTH, HEIGHT)])?;
    set_size(field::<5>(image, SCANOUT_RESERVATION)?, &STOCK_SCANOUT_RESERVATION, size, "Series X")?;
    set_size(field::<5>(image, SERIES_S_RESERVATION)?, &STOCK_SERIES_S_RESERVATION, size, "Series S")?;
    let code = settings_cave_bytes()?;
    field::<SETTINGS_CAVE_LEN>(image, SETTINGS_CAVE)?[..code.len()].copy_from_slice(&code);
    *field::<SETTINGS_COPY_LEN>(image, SETTINGS_COPY)? = settings_copy_bytes()?;
    *field::<8>(image, SERIES_S_RENDER_POOL)? = STOCK_SERIES_X_RENDER_POOL.to_le_bytes();
    // Series X's page count as Series S's immediate, its opcode kept.
    field::<5>(image, SERIES_S_TARGET_PAGES)?[1..].copy_from_slice(&STOCK_SERIES_X_TARGET_PAGES[1..]);
    Ok(())
}

/// The cave: the copy's store it replaces (the same `vmovdqu`), then the
/// three settings as Series S's preset has them with a 2560x1440 output, and
/// the jump back after the patched site.
fn settings_cave_bytes() -> Result<Vec<u8>> {
    let pair = |w: u32, h: u32| (u64::from(h) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]); // vmovdqu [rsi+0x638], ymm0
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]); // mov byte [rsi+0x638], 1
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, legacy size
    cave.extend_from_slice(&pair(LEGACY_UI.0, LEGACY_UI.1));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]); // mov [rsi+0x63c], rax
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, output size
    cave.extend_from_slice(&pair(WIDTH, HEIGHT));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]); // mov [rsi+0x654], rax
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]); // vzeroupper
    let back = i64::from(SETTINGS_COPY) + SETTINGS_COPY_LEN as i64 - (i64::from(SETTINGS_CAVE) + cave.len() as i64 + 5);
    cave.push(0xe9); // jmp back
    cave.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    ensure!(cave.len() <= SETTINGS_CAVE_LEN, "settings cave code too long");
    Ok(cave)
}

/// `jmp cave` and NOPs over the copy's last store.
fn settings_copy_bytes() -> Result<[u8; SETTINGS_COPY_LEN]> {
    let mut site = [0x90; SETTINGS_COPY_LEN];
    site[0] = 0xe9;
    let to = i64::from(SETTINGS_CAVE) - (i64::from(SETTINGS_COPY) + 5);
    site[1..5].copy_from_slice(&i32::try_from(to)?.to_le_bytes());
    Ok(site)
}

/// Bytes of one 64 KiB-aligned, tiled RGBA8 surface of `width` x `height`.
fn surface_bytes(width: u32, height: u32) -> Result<u64> {
    let texture = Texture::new(&TextureDesc {
        dimension: Dimension::Tex2d,
        width,
        height,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        swizzle: Swizzle::SW_64KB_D_X,
    })
    .map_err(|error| anyhow::anyhow!("{width}x{height} scanout layout: {error:?}"))?;
    Ok(texture.size.next_multiple_of(64 * 1024))
}

/// A reservation of two surfaces of each size in `sizes`, rounded to 2 MiB
/// as the title's allocation check is.
fn reservation(sizes: &[(u32, u32)]) -> Result<u32> {
    let mut bytes = 0u64;
    for &(width, height) in sizes {
        bytes += surface_bytes(width, height)? * 2;
    }
    Ok(u32::try_from(bytes.next_multiple_of(2 << 20))?)
}

/// Writes `size` as the immediate of a five-byte `mov reg, imm32` that must
/// still be `stock`; nothing is written otherwise.
fn set_size(instruction: &mut [u8; 5], stock: &[u8; 5], size: u32, profile: &str) -> Result<()> {
    ensure!(*instruction == *stock, "unexpected {profile} scanout reservation");
    instruction[1..].copy_from_slice(&size.to_le_bytes());
    Ok(())
}

/// The title's renderer selection: `mov eax, 6; cmovne eax, ecx` (the
/// title's own temporal pass, or on Series S with the upscaler there the
/// FidelityFX path, 7).
const RENDERER_SELECTION: u32 = 0x007e_9421;
const STOCK_RENDERER_SELECTION: &str = "f0633abf37df17124108b1e37be64645bd4b2412b0524c2f89334f22bd948464";
/// The FidelityFX path's render size: the console check's result (Series S)
/// is noted as the FidelityFX quality mode and picks the scaled branch
/// (`movzx eax, al; mov [r14+0x90], eax; test al, al; jne`), whose scale
/// multiplies the output size.
const UPSCALER_SIZING: u32 = 0x028e_f69a;
const STOCK_UPSCALER_SIZING: &str = "2ae2ac102d12ca003cb218413ef018e4dba68fc2003654a30c1743e13a820ffd";
/// The native branch's load of 1.0, and the scaled branch's of the scale.
const NATIVE_LOAD: u32 = 0x028e_f6a8;
const STOCK_NATIVE_LOAD: &str = "2579c24601d173b086a8136edf54ffd82720e6bf186f9139274bb09a45ddadf5";
const SCALED_LOAD: u32 = 0x028e_f6b2;
const STOCK_SCALED_LOAD: &str = "e218882c95d2e16163a409d55b3451519414eb87c4d6220785dc09852d4e14f4";
/// The scale the scaled branch loads (shared with other code: not written).
const UPSCALER_SCALE: u32 = 0x0615_d95c;

/// Makes the title render through its FidelityFX upscaler path (renderer 7,
/// as Series S does) with the scene at `mode`'s scale of the output, so that
/// DLSS can take its upscale dispatches over (`dilih_hle::modules::fidelityfx`).
/// On Series X the stock title uses its own temporal pass instead and never
/// loads its upscaler. The FidelityFX quality mode the title notes is
/// `mode`'s; the temporal scene scale (the title's own pass, and
/// `prepare`'s 1440p patch) is set to the same scale, as the stock Series X
/// image pairs them (2/3 each). Every patched instruction is checked against
/// the stock bytes first; nothing is written if one differs.
pub(super) fn prepare_upscaler(image: &mut PreparedImage, mode: Mode) -> Result<()> {
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "the upscaler path is only known for the retail build {RETAIL_BUILD}"
    );
    ensure!(same(&field::<8>(image, RENDERER_SELECTION)?[..], STOCK_RENDERER_SELECTION), "unexpected renderer selection");
    ensure!(same(&field::<14>(image, UPSCALER_SIZING)?[..], STOCK_UPSCALER_SIZING), "unexpected upscaler render size selection");
    ensure!(same(&field::<10>(image, NATIVE_LOAD)?[..], STOCK_NATIVE_LOAD), "unexpected upscaler native scale load");
    ensure!(same(&field::<8>(image, SCALED_LOAD)?[..], STOCK_SCALED_LOAD), "unexpected upscaler scaled load");
    ensure!(*field::<4>(image, UPSCALER_SCALE)? == (2.0f32 / 3.0).to_le_bytes(), "unexpected upscaler scale");
    let temporal = f32::from_le_bytes(*field::<4>(image, TEMPORAL_SCALE)?);
    ensure!(
        temporal == 2.0 / 3.0 || temporal == 1.0,
        "unexpected temporal scene scale {temporal} (stock 2/3, or 1 with the 1440p output)"
    );
    // Renderer 7 every time it is asked (the console check has run).
    *field::<8>(image, RENDERER_SELECTION)? = [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90];
    // `mov eax, mode; mov [r14+0x90], eax; jmp scaled`.
    *field::<14>(image, UPSCALER_SIZING)? = [0xb8, mode.ffx_mode(), 0, 0, 0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0xeb, 0x0a];
    if mode != Mode::Quality {
        // The jump leaves the native branch unreached: its load's operand
        // becomes a literal of ours, which the scaled branch loads.
        let literal = NATIVE_LOAD + 4;
        *field::<4>(image, literal)? = mode.scale().to_le_bytes();
        let displacement = literal as i32 - (SCALED_LOAD as i32 + 8);
        *field::<4>(image, SCALED_LOAD + 4)? = displacement.to_le_bytes();
    }
    *field::<4>(image, TEMPORAL_SCALE)? = mode.scale().to_le_bytes();
    Ok(())
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    let offset = image.info.rva_to_file_offset(rva).context("display profile field missing")? as usize;
    image
        .bytes
        .get_mut(offset..offset + N)
        .context("incomplete display profile field")?
        .try_into()
        .context("invalid display profile field length")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The surface model gives back both stock reservations: Series X's two
    /// 3840x2160 surfaces, and Series S's two legacy interface surfaces and
    /// two 1920x1080 buffers. Series S at 1440p takes 94 MiB.
    #[test]
    fn reservations_match_the_stock_sizes() {
        let stock = |bytes: [u8; 5]| u32::from_le_bytes(bytes[1..].try_into().unwrap());
        assert_eq!(reservation(&[LEGACY_UI]).unwrap(), stock(STOCK_SCANOUT_RESERVATION));
        assert_eq!(reservation(&[LEGACY_UI, (1920, 1080)]).unwrap(), stock(STOCK_SERIES_S_RESERVATION));
        assert_eq!(reservation(&[LEGACY_UI, (WIDTH, HEIGHT)]).unwrap(), 94 << 20);
        assert_eq!(reservation(&[(WIDTH, HEIGHT)]).unwrap(), 30 << 20);
    }

    /// The size goes into the stock instruction's immediate, its opcode kept;
    /// an instruction that is not the stock one is refused and left alone.
    #[test]
    fn sets_a_size_only_over_the_stock_instruction() {
        let mut instruction = STOCK_SERIES_S_RESERVATION;
        set_size(&mut instruction, &STOCK_SERIES_S_RESERVATION, 94 << 20, "Series S").unwrap();
        assert_eq!(instruction, [0xb8, 0, 0, 0xe0, 5]);
        // Patched once: no longer stock.
        assert!(set_size(&mut instruction, &STOCK_SERIES_S_RESERVATION, 94 << 20, "Series S").is_err());
        assert_eq!(instruction, [0xb8, 0, 0, 0xe0, 5]);
        // The other profile's instruction is not this one's.
        let mut other = STOCK_SCANOUT_RESERVATION;
        assert!(set_size(&mut other, &STOCK_SERIES_S_RESERVATION, 94 << 20, "Series S").is_err());
        assert_eq!(other, STOCK_SCANOUT_RESERVATION);
        let mut x = STOCK_SCANOUT_RESERVATION;
        set_size(&mut x, &STOCK_SCANOUT_RESERVATION, 30 << 20, "Series X").unwrap();
        assert_eq!(x, [0xb9, 0, 0, 0xe0, 1]);
    }

    /// The cave replays the replaced store, writes a 2560x1440 output at
    /// settings `+0x654`, fits the padding and jumps back right after the
    /// patched site; the site jumps to the cave.
    #[test]
    fn the_settings_cave_writes_a_1440p_output_and_returns() {
        let code = settings_cave_bytes().unwrap();
        assert!(code.len() <= SETTINGS_CAVE_LEN);
        assert_eq!(code[..8], [0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]);
        let output = code.windows(10).position(|w| w[..2] == [0x48, 0xb8] && w[2..6] == WIDTH.to_le_bytes()).unwrap();
        assert_eq!(code[output + 6..output + 10], HEIGHT.to_le_bytes());
        assert_eq!(code[output + 10..output + 17], [0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]);
        let back = i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap());
        assert_eq!((SETTINGS_CAVE + code.len() as u32).wrapping_add_signed(back), SETTINGS_COPY + SETTINGS_COPY_LEN as u32);
        let site = settings_copy_bytes().unwrap();
        let to = i32::from_le_bytes(site[1..5].try_into().unwrap());
        assert_eq!((site[0], (SETTINGS_COPY + 5).wrapping_add_signed(to)), (0xe9, SETTINGS_CAVE));
        assert!(site[5..].iter().all(|b| *b == 0x90));
    }

    /// With the retail executable (as below): Series X leaves the Series S
    /// reservation and the settings copy stock; Series S grows both
    /// reservations to 94 MiB, sends the settings copy through the cave,
    /// gives its render-target pool and page budget the Series X sizes and
    /// leaves the SDR mode and the Settings viewport load stock.
    #[test]
    fn series_s_takes_its_1440p_output_from_the_settings() {
        let Some(path) = std::env::var_os("DILIH_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let mut series_x = dilih_loader::prepare(&bytes).unwrap();
        prepare(&mut series_x, false, false).unwrap();
        assert_eq!(*field::<5>(&mut series_x, SERIES_S_RESERVATION).unwrap(), STOCK_SERIES_S_RESERVATION);
        assert!(same(&field::<SETTINGS_COPY_LEN>(&mut series_x, SETTINGS_COPY).unwrap()[..], STOCK_SETTINGS_COPY));
        let stock = dilih_loader::prepare(&bytes).unwrap();
        let mut series_s = dilih_loader::prepare(&bytes).unwrap();
        prepare(&mut series_s, false, true).unwrap();
        assert_eq!(*field::<5>(&mut series_s, SERIES_S_RESERVATION).unwrap(), [0xb8, 0, 0, 0xe0, 5]);
        assert_eq!(*field::<5>(&mut series_s, SCANOUT_RESERVATION).unwrap(), [0xb9, 0, 0, 0xe0, 5]);
        assert!(same(&field::<16>(&mut series_s, SDR_MODE).unwrap()[..], STOCK_SDR_MODE));
        assert_eq!(*field::<8>(&mut series_s, UI_VIEWPORT_LOAD).unwrap(), [0xc5, 0xfb, 0x10, 0x0d, 0x10, 0xf0, 0x13, 0x05]);
        assert_eq!(*field::<SETTINGS_COPY_LEN>(&mut series_s, SETTINGS_COPY).unwrap(), settings_copy_bytes().unwrap());
        let code = settings_cave_bytes().unwrap();
        assert_eq!(field::<SETTINGS_CAVE_LEN>(&mut series_s, SETTINGS_CAVE).unwrap()[..code.len()], code[..]);
        assert_eq!(*field::<8>(&mut series_s, SERIES_S_RENDER_POOL).unwrap(), STOCK_SERIES_X_RENDER_POOL.to_le_bytes());
        assert_eq!(*field::<8>(&mut series_x, SERIES_S_RENDER_POOL).unwrap(), STOCK_SERIES_S_RENDER_POOL.to_le_bytes());
        assert_eq!(*field::<5>(&mut series_s, SERIES_S_TARGET_PAGES).unwrap(), [0xb8, 0x60, 0x2c, 0, 0]);
        assert_eq!(*field::<5>(&mut series_x, SERIES_S_TARGET_PAGES).unwrap(), STOCK_SERIES_S_TARGET_PAGES);
        // Nothing else differs from the stock image but the temporal scale.
        let changed = series_s.bytes.iter().zip(&stock.bytes).filter(|(a, b)| a != b).count();
        assert!(changed <= 5 + 5 + SETTINGS_COPY_LEN + code.len() + 8 + 2 + 4, "{changed} bytes changed");
        // Patched once, refused.
        assert!(prepare(&mut series_s, false, true).is_err());
    }

    /// With the retail executable named by `DILIH_DISPLAY_PROFILE_TEST_IMAGE`
    /// (not part of the repository): the four fields hold what a 1440p
    /// output needs, for both scene sizes; without it, nothing is checked.
    #[test]
    fn patches_the_retail_image_for_1440p() {
        let Some(path) = std::env::var_os("DILIH_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for (render_1080p, scene) in [(false, (2560, 1440)), (true, (1920, 1080))] {
            let mut image = dilih_loader::prepare(&bytes).unwrap();
            assert_eq!(prepare(&mut image, render_1080p, false).unwrap(), scene);
            let mode = *field::<16>(&mut image, SDR_MODE).unwrap();
            assert_eq!(mode[..4], WIDTH.to_le_bytes());
            assert_eq!(mode[4..8], HEIGHT.to_le_bytes());
            let scale = f32::from_le_bytes(*field::<4>(&mut image, TEMPORAL_SCALE).unwrap());
            assert_eq!((WIDTH as f32 * scale) as u32, scene.0);
            let load = *field::<8>(&mut image, UI_VIEWPORT_LOAD).unwrap();
            let disp = i32::from_le_bytes(load[4..].try_into().unwrap());
            assert_eq!(UI_VIEWPORT_LOAD.wrapping_add(8).wrapping_add_signed(disp), SDR_MODE);
            // Patched once, the image is no longer the stock one: refused.
            assert!(prepare(&mut image, render_1080p, false).is_err());
        }
    }

    /// With the retail executable (as above): the upscaler path at each
    /// scale, alone (4K output) and after the 1440p patch; the scaled
    /// branch then loads the mode's scale and the noted mode is its
    /// FidelityFX mode.
    #[test]
    fn patches_the_upscaler_path() {
        let Some(path) = std::env::var_os("DILIH_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for native in [false, true] {
            for mode in [Mode::Dlaa, Mode::Quality, Mode::Balanced, Mode::Performance, Mode::UltraPerformance] {
                let mut image = dilih_loader::prepare(&bytes).unwrap();
                if native {
                    prepare(&mut image, false, false).unwrap();
                }
                prepare_upscaler(&mut image, mode).unwrap();
                assert_eq!(*field::<8>(&mut image, RENDERER_SELECTION).unwrap(), [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90]);
                let sizing = *field::<14>(&mut image, UPSCALER_SIZING).unwrap();
                assert_eq!(sizing[1], mode.ffx_mode());
                assert_eq!(sizing[12..], [0xeb, 0x0a]);
                // The jump lands on the scaled load.
                assert_eq!(UPSCALER_SIZING + 14 + 0x0a, SCALED_LOAD);
                let disp = i32::from_le_bytes(*field::<4>(&mut image, SCALED_LOAD + 4).unwrap());
                let loaded = (SCALED_LOAD + 8).wrapping_add_signed(disp);
                assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, loaded).unwrap()), mode.scale());
                assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, TEMPORAL_SCALE).unwrap()), mode.scale());
                // The shared constant stays as it was.
                assert_eq!(*field::<4>(&mut image, UPSCALER_SCALE).unwrap(), (2.0f32 / 3.0).to_le_bytes());
                // Patched once, refused.
                assert!(prepare_upscaler(&mut image, mode).is_err());
            }
        }
    }
}
