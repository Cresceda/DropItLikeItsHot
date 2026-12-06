// The entries of `by_hash::NO_LENS_FLARE` (`LARP_NO_LENS_FLARE=1`): data only, read by the code
// there; not part of the translator's identity (`crate::sources`): each program's cache key takes
// what applies to it (`crate::emit::rules_for`), and only with the switch on.
//
// The title's lens flares, drawn into targets of their own that later passes add to the picture:
// - `PS_CalculateGhosts` (source 83c1062a): the ghosts and halos of bright light, two loops over
//   elements whose counts are the two dwords at 0x4a8 of its constants (each element a colour, a
//   position and a scale; ghosts sample the downsampled bright image along the line through the
//   centre, weighted by a starburst texture). The entry loads the counts as 0
//   (`s_mov_b64 s[48:49], 0` for the `s_buffer_load_dwordx2`): both loops are skipped and the
//   program writes black, alpha 1, as the title's own path with no elements does.
// - `PS_GlareBlurPass_0..7` and `PS_MaskedGlareBlurPass_0..7` (source 784d6491): the star streaks
//   of bright points (the masked passes only where `VS_FlareMask*`/`PS_FlareMask` marked them),
//   one pass per element, each streaking along the directions set in the element's direction
//   mask (the dword 0x51c + 0x20 * element). The entry loads that mask as 0
//   (`s_mov_b32 s, 0` for the `s_buffer_load_dword`): the title's path with no directions, black
//   with alpha 0.
// The draws stay (their targets are written, so later passes read zeros, not stale data). Left as
// they are: bloom, the flare mask passes themselves, lens distortion and the final composite.
{
/// `s_mov_b64 s[48:49], 0`.
const ZERO_COUNTS: &[u32] = &[0xBEB0_0480];
&[
    // PS_CalculateGhosts, 9b75e0fbdd13c3aa: s_buffer_load_dwordx2 s[48:49], s[36:39], 0x0004a8 at 0x5c: s_mov_b64 s[48:49], 0.
    Code { len: 2240, fnv: 0xe6fb_edaa_003e_388e, from: 0x5c, to: 0x64, every_host: true, words: ZERO_COUNTS },
    // PS_GlareBlurPass_0, 691ab0d539b9f51e: s_buffer_load_dword s11, s[20:23], 0x00051c at 0x30: s_mov_b32 s11, 0.
    Code { len: 896, fnv: 0x7483_4d0a_6b84_e6c6, from: 0x30, to: 0x38, every_host: true, words: &[0xBE8B_0380] },
    // PS_GlareBlurPass_1, 1fce7acf22f4114c: s_buffer_load_dword s11, s[20:23], 0x00053c at 0x30: s_mov_b32 s11, 0.
    Code { len: 896, fnv: 0x711c_c87d_6316_14d2, from: 0x30, to: 0x38, every_host: true, words: &[0xBE8B_0380] },
    // PS_GlareBlurPass_2, 09232bae5a0a5570: s_buffer_load_dword s11, s[20:23], 0x00055c at 0x30: s_mov_b32 s11, 0.
    Code { len: 896, fnv: 0xef41_fd1f_c505_749e, from: 0x30, to: 0x38, every_host: true, words: &[0xBE8B_0380] },
    // PS_GlareBlurPass_3, 33752667e35cad09: s_buffer_load_dword s11, s[20:23], 0x00057c at 0x30: s_mov_b32 s11, 0.
    Code { len: 896, fnv: 0x8893_7403_ce58_2d8e, from: 0x30, to: 0x38, every_host: true, words: &[0xBE8B_0380] },
    // PS_GlareBlurPass_4, 357225cb9dbd788c: s_buffer_load_dword s11, s[20:23], 0x00059c at 0x30: s_mov_b32 s11, 0.
    Code { len: 896, fnv: 0x3f1b_44f2_aa43_b022, from: 0x30, to: 0x38, every_host: true, words: &[0xBE8B_0380] },
    // PS_GlareBlurPass_5, 839fde69821ee364: s_buffer_load_dword s11, s[20:23], 0x0005bc at 0x30: s_mov_b32 s11, 0.
    Code { len: 896, fnv: 0xaf70_22b0_6426_697b, from: 0x30, to: 0x38, every_host: true, words: &[0xBE8B_0380] },
    // PS_GlareBlurPass_6, 736a6cca2e05cb59: s_buffer_load_dword s11, s[20:23], 0x0005dc at 0x30: s_mov_b32 s11, 0.
    Code { len: 896, fnv: 0x7130_d6ce_edac_d3a1, from: 0x30, to: 0x38, every_host: true, words: &[0xBE8B_0380] },
    // PS_GlareBlurPass_7, 5760126ef26add10: s_buffer_load_dword s11, s[20:23], 0x0005fc at 0x30: s_mov_b32 s11, 0.
    Code { len: 896, fnv: 0x3634_da11_c778_e01e, from: 0x30, to: 0x38, every_host: true, words: &[0xBE8B_0380] },
    // PS_MaskedGlareBlurPass_0, d141233c6ef29641: s_buffer_load_dword s20, s[16:19], 0x00051c at 0x60: s_mov_b32 s20, 0.
    Code { len: 896, fnv: 0x8398_c91c_9349_17d5, from: 0x60, to: 0x68, every_host: true, words: &[0xBE94_0380] },
    // PS_MaskedGlareBlurPass_1, 006794232f2fade3: s_buffer_load_dword s20, s[16:19], 0x00053c at 0x60: s_mov_b32 s20, 0.
    Code { len: 896, fnv: 0x98e6_9fa1_8b13_3ea2, from: 0x60, to: 0x68, every_host: true, words: &[0xBE94_0380] },
    // PS_MaskedGlareBlurPass_2, f31b34d5d5e2350b: s_buffer_load_dword s20, s[16:19], 0x00055c at 0x60: s_mov_b32 s20, 0.
    Code { len: 896, fnv: 0x4abd_5ef0_343e_e518, from: 0x60, to: 0x68, every_host: true, words: &[0xBE94_0380] },
    // PS_MaskedGlareBlurPass_3, 22526786097531d7: s_buffer_load_dword s20, s[16:19], 0x00057c at 0x60: s_mov_b32 s20, 0.
    Code { len: 896, fnv: 0xb668_552a_8828_cb98, from: 0x60, to: 0x68, every_host: true, words: &[0xBE94_0380] },
    // PS_MaskedGlareBlurPass_4, 8829e7675ec570c8: s_buffer_load_dword s20, s[16:19], 0x00059c at 0x60: s_mov_b32 s20, 0.
    Code { len: 896, fnv: 0xd0ad_bbee_4cd4_9f2b, from: 0x60, to: 0x68, every_host: true, words: &[0xBE94_0380] },
    // PS_MaskedGlareBlurPass_5, 0cfb15a83018861d: s_buffer_load_dword s20, s[16:19], 0x0005bc at 0x60: s_mov_b32 s20, 0.
    Code { len: 896, fnv: 0x4ba4_0fbe_470b_d249, from: 0x60, to: 0x68, every_host: true, words: &[0xBE94_0380] },
    // PS_MaskedGlareBlurPass_6, 36764dfea1cdca71: s_buffer_load_dword s20, s[16:19], 0x0005dc at 0x60: s_mov_b32 s20, 0.
    Code { len: 896, fnv: 0xc5bc_dff0_fa9e_bfc7, from: 0x60, to: 0x68, every_host: true, words: &[0xBE94_0380] },
    // PS_MaskedGlareBlurPass_7, c2d6b48c105719e2: s_buffer_load_dword s20, s[16:19], 0x0005fc at 0x60: s_mov_b32 s20, 0.
    Code { len: 896, fnv: 0x2ee3_98cb_c222_2ccc, from: 0x60, to: 0x68, every_host: true, words: &[0xBE94_0380] },
]
}
