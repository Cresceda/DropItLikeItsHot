//! `LARP_TINT_FIX=1` (off by default; larpcity/larp #553 by dot-mike): the
//! title's per-object lookup in the frame's instance map (`title+0x50EB750`,
//! the view finish job's fill of one item) gives up on a key the map does not
//! hold, instead of probing for it for ever.
//!
//! **The freeze.** The lookup hashes the object's key and probes the map's
//! groups of 16 control bytes (then 16 slots of 8 bytes): a tag match whose
//! slot holds the key ends it; no match steps to the next group
//! (`+0x50EB9D1`: `inc eax; jmp +0x50EB80F`) with no test for an empty slot
//! and no bound. A key the map lacks (an object still in a view's list after
//! its entry went, as when the house repairs task completes) keeps the render
//! worker turning; no frame begins again.
//!
//! **The fix.** The step jumps to `int3` padding at `+0x55E824D`, which tests
//! the current group for an empty slot and, if there is one, returns through
//! the function's own exit (`+0x50EB910`); otherwise it steps on as the stock
//! bytes did. The object then draws nothing for this view and frame, as the
//! title does for an item without its bin.
//!
//! **Empty, and only empty.** #553 took any control byte with its top bit set
//! as empty (`vpmovmskb` of the group). Swiss-style maps also mark a deleted
//! slot (0xFE) with the top bit; a probe must step over those, or a key held
//! in a later group is missed. This map is rebuilt every frame and its entries
//! are only inserted or cleared all at once (`heap_events/view_guard.rs`;
//! #553's own reading), so it should hold no deleted marks, but the test here
//! is exact either way at no cost in size: the group is loaded with `vpabsb`
//! (each byte's signed absolute value) instead of `vmovdqu`, and only 0x80
//! (-128, whose absolute value is itself) keeps its top bit: 0xFE and 0xFF
//! become 2 and 1, full slots (0x00-0x7F) stay below 0x80.
//!
//! Registers: `r11` and `xmm1` as #553 (the probe's scratch there); nothing
//! else is written. Both writes check the stock bytes first; any other build
//! is refused with a line. `LARP_VIEW_FINISH_GUARD=1` (cnf-extras) bounds the
//! same lookup another way (a probe of every group in a detour of the whole
//! function, on every call); the two may be on together.

/// The build these places are for.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The probe's step to the next group, its stock bytes (`inc eax; jmp LOOP`).
const STEP: usize = 0x050E_B9D1;
const STOCK_STEP: [u8; 7] = [0xFF, 0xC0, 0xE9, 0x37, 0xFE, 0xFF, 0xFF];
/// `int3` padding the test goes in.
const CAVE: usize = 0x055E_824D;
/// The function's exit, and the probe's loop head.
const EXIT: usize = 0x050E_B910;
const LOOP: usize = 0x050E_B80F;

/// `rel32` of a jump that ends at `from_end` and lands on `to`.
fn rel(from_end: usize, to: usize) -> [u8; 4] {
    ((to as i64 - from_end as i64) as i32).to_le_bytes()
}

/// The cave's code: the current group's empty slots (control byte 0x80 alone)
/// end the lookup through [`EXIT`]; none, and it steps to the next group.
fn cave_code() -> Vec<u8> {
    let mut cave = vec![
        0x4C, 0x8D, 0x1C, 0xC0, // lea r11, [rax + rax*8]
        0x49, 0xC1, 0xE3, 0x04, // shl r11, 4: the group's offset (0x90 bytes a group)
        0xC4, 0xA2, 0x79, 0x1C, 0x0C, 0x1A, // vpabsb xmm1, [rdx + r11]: top bit left on 0x80 alone
        0xC5, 0x79, 0xD7, 0xD9, // vpmovmskb r11d, xmm1: one bit per empty slot
        0x45, 0x85, 0xDB, // test r11d, r11d
        0x0F, 0x85, // jne EXIT
    ];
    cave.extend(rel(CAVE + cave.len() + 4, EXIT));
    cave.extend([0xFF, 0xC0, 0xE9]); // inc eax; jmp LOOP
    cave.extend(rel(CAVE + cave.len() + 4, LOOP));
    cave
}

/// The step's new bytes: a jump into the cave, two `nop`s after it.
fn step_code() -> Vec<u8> {
    let mut step = vec![0xE9];
    step.extend(rel(STEP + 5, CAVE));
    step.extend([0x90, 0x90]);
    step
}

/// Places the fix in the image at `base` with `LARP_TINT_FIX=1`, for the
/// known build only. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    if !larp_core::switch::on("LARP_TINT_FIX") {
        return;
    }
    if blake3_hex != KNOWN_BLAKE3 {
        tracing::warn!("LARP_TINT_FIX: not for this build, not placed");
        return;
    }
    let cave = cave_code();
    let padding = vec![0xCC; cave.len()];
    // SAFETY: the known build, before any title code runs; each write checks
    // the exact stock bytes first, and the cave is written before the jump
    // into it.
    let placed = unsafe {
        larp_loader::patch(base + CAVE, &padding, &cave)
            .and_then(|()| larp_loader::patch(base + STEP, &STOCK_STEP, &step_code()))
    };
    match placed {
        Ok(()) => tracing::info!("hook: the instance map lookup returns on a key it does not hold (LARP_TINT_FIX)"),
        Err(e) => tracing::warn!("hook: LARP_TINT_FIX not placed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the cave's `vpabsb` leaves of a control byte's top bit.
    fn empty_bit(c: u8) -> bool {
        (c as i8).wrapping_abs() as u8 & 0x80 != 0
    }

    /// The patched probe over `groups` (16 control bytes and 16 keys each), as
    /// the title runs it with the fix: a tag match holding `key` finds it; a
    /// group with an empty slot and no match ends it (`None`); else the next
    /// group. `limit` stands for the title's loop never ending.
    fn probe(groups: &[([u8; 16], [u32; 16])], tag: u8, key: u32, first: usize, limit: usize) -> Result<Option<(usize, usize)>, ()> {
        for g in (first..).take(limit) {
            let (ctrl, keys) = &groups[g % groups.len()];
            if let Some(i) = (0..16).find(|&i| ctrl[i] == tag && keys[i] == key) {
                return Ok(Some((g % groups.len(), i)));
            }
            if ctrl.iter().any(|&c| empty_bit(c)) {
                return Ok(None);
            }
        }
        Err(())
    }

    #[test]
    fn only_0x80_reads_as_empty() {
        for c in 0..=255u8 {
            assert_eq!(empty_bit(c), c == 0x80, "{c:#x}");
        }
    }

    #[test]
    fn a_held_key_past_a_deleted_mark_is_found_and_a_missing_one_ends() {
        let full = |tag: u8, key: u32| ([tag; 16], [key; 16]);
        let mut deleted = full(0x11, 1);
        deleted.0[3] = 0xFE; // a deleted mark in the first group
        let mut target = full(0x22, 7);
        target.1[5] = 42;
        target.0[5] = 0x33;
        let mut with_empty = full(0x11, 1);
        with_empty.0[9] = 0x80;
        let groups = [deleted, target, with_empty];
        // Held: found in the second group, past the deleted mark (#553's test
        // of the top bit would have ended in the first group).
        assert_eq!(probe(&groups, 0x33, 42, 0, 64), Ok(Some((1, 5))));
        // Missing: ends at the third group's empty slot.
        assert_eq!(probe(&groups, 0x33, 43, 0, 64), Ok(None));
        // A map with no empty slot at all still loops as the title does.
        assert_eq!(probe(&groups[..2], 0x33, 43, 0, 64), Err(()));
    }

    #[test]
    fn the_jumps_land_where_they_should() {
        let cave = cave_code();
        assert_eq!(cave.len(), 34, "fits the padding #553 measured");
        let at = |i: usize| i32::from_le_bytes(cave[i..i + 4].try_into().unwrap()) as i64;
        // jne rel32 at 23..27, jmp rel32 at 30..34.
        assert_eq!(CAVE as i64 + 27 + at(23), EXIT as i64);
        assert_eq!(CAVE as i64 + 34 + at(30), LOOP as i64);
        let step = step_code();
        assert_eq!(step.len(), STOCK_STEP.len());
        let to = i32::from_le_bytes(step[1..5].try_into().unwrap()) as i64;
        assert_eq!(STEP as i64 + 5 + to, CAVE as i64);
        // The stock step's own jump goes to LOOP.
        let stock = i32::from_le_bytes(STOCK_STEP[3..7].try_into().unwrap()) as i64;
        assert_eq!(STEP as i64 + 7 + stock, LOOP as i64);
    }
}
