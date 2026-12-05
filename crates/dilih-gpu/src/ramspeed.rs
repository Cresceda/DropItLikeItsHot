//! (From Darner d91d8e4, `RAM_CHECK`; GPL-3.0; adapted.) Desktop memory running under the speed
//! its sticks are made for: XMP or EXPO left off in the BIOS. The game copies a lot of memory to
//! and from the card each frame, at the memory's speed (Darner's players: 2-3 fps from turning
//! XMP on; this PC ran its 6000 kit at 4800 until 2026-12-04).
//!
//! The memory sticks are read from the firmware's SMBIOS tables (type 17: memory type, form
//! factor, reported and configured speed, part number). The speed a kit is made for is taken
//! from its part number where the maker writes it, or from the speed the stick reports. Desktop
//! DDR4/DDR5 running 200 MT/s or more under it is said once in the log at the start, in the stats
//! panel (F3) and in the launcher (`dilih checks`). Laptops (SO-DIMM, soldered) and mixed kits are
//! left alone. `DILIH_RAM_CHECK=0`: never said.

use std::sync::OnceLock;

/// The firmware's SMBIOS tables, with their 8-byte header.
#[cfg(windows)]
fn smbios_tables() -> Option<Vec<u8>> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};
    // SAFETY: a size query, then a buffer of that size.
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if size < 8 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: as above.
    let got = unsafe { GetSystemFirmwareTable(RSMB, 0, data.as_mut_ptr(), size) };
    data.truncate(got.min(size) as usize);
    Some(data)
}

#[cfg(not(windows))]
fn smbios_tables() -> Option<Vec<u8>> {
    None
}
/// One filled memory slot (SMBIOS type 17).
#[derive(Clone, Debug, Default, PartialEq)]
struct Stick {
    /// Memory type (0x1A DDR4, 0x22 DDR5) and form factor (0x09 DIMM, 0x0D SO-DIMM).
    kind: u8,
    form: u8,
    /// The speed the stick reports and the one it runs at, in MT/s (0: not given).
    rated: u32,
    configured: u32,
    part: String,
}

const DDR4: u8 = 0x1A;
const DDR5: u8 = 0x22;
const DIMM: u8 = 0x09;

/// The filled memory slots in `tables` (after the 8-byte header).
fn sticks(tables: &[u8]) -> Vec<Stick> {
    let word = |s: &[u8], at: usize| s.get(at..at + 2).map_or(0, |b| u32::from(u16::from_le_bytes([b[0], b[1]])));
    let dword = |s: &[u8], at: usize| s.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 4 <= tables.len() {
        let (kind, length) = (tables[at], usize::from(tables[at + 1]));
        if length < 4 || at + length > tables.len() {
            break;
        }
        // The strings after the formatted part, each NUL-ended, the set ended by a second NUL.
        let mut end = at + length;
        while end + 1 < tables.len() && !(tables[end] == 0 && tables[end + 1] == 0) {
            end += 1;
        }
        let strings = &tables[at + length..end.min(tables.len())];
        let s = &tables[at..at + length];
        if kind == 17 {
            let size = word(s, 0x0C);
            if size != 0 && size != 0xFFFF && s.len() > 0x1A {
                // 0xFFFF: the speed is in the extended field (SMBIOS 3.3).
                let speed = |short: usize, long: usize| match word(s, short) {
                    0xFFFF => dword(s, long),
                    v => v,
                };
                let part = match s[0x1A] {
                    0 => String::new(),
                    n => strings
                        .split(|&b| b == 0)
                        .nth(usize::from(n) - 1)
                        .map(|b| String::from_utf8_lossy(b).trim().to_owned())
                        .unwrap_or_default(),
                };
                out.push(Stick {
                    kind: s[0x12],
                    form: s[0x0E],
                    rated: speed(0x15, 0x54),
                    configured: if s.len() >= 0x22 { speed(0x20, 0x58) } else { 0 },
                    part,
                });
            }
        }
        if kind == 127 {
            break;
        }
        at = end + 2;
    }
    out
}

/// The speed (MT/s) a stick's part number says it is made for, where the maker writes it
/// there: G.Skill `F5-6000J3038F16G`, Corsair `CMK32GX4M2E3200C16`, TeamGroup
/// `FF3D516G6000HC38A`, Kingston Fury `KF560C36BBE-16` (gen, then hundreds), Crucial
/// Ballistix `BL2K8G36C16U4B` (hundreds before the CAS latency).
fn part_speed(part: &str) -> Option<u32> {
    let p = part.to_ascii_uppercase();
    let b = p.as_bytes();
    let plausible = |v: u32| (2400..=10000).contains(&v);
    let digits = |from: usize, n: usize| -> Option<u32> {
        let d = b.get(from..from + n)?;
        d.iter().all(u8::is_ascii_digit).then(|| d.iter().fold(0u32, |a, &c| a * 10 + u32::from(c - b'0')))
    };
    let hundreds = |v: u32| match v {
        26 => 2666,
        29 => 2933,
        34 => 3466,
        v => v * 100,
    };
    let mut best = None::<u32>;
    let mut take = |v: u32| {
        if plausible(v) {
            best = Some(best.map_or(v, |b| b.max(v)));
        }
    };
    // Four digits standing alone (not part of a longer number).
    for i in 0..b.len() {
        let alone = (i == 0 || !b[i - 1].is_ascii_digit()) && b.get(i + 4).is_none_or(|c| !c.is_ascii_digit());
        if alone
            && let Some(v) = digits(i, 4)
            && (v % 100 == 0 || matches!(v, 2666 | 2933 | 3466 | 4266))
        {
            take(v);
        }
    }
    // Kingston Fury: KF + gen (4 or 5) + two digits.
    if let Some(at) = p.find("KF")
        && matches!(b.get(at + 2), Some(b'4' | b'5'))
        && let Some(v) = digits(at + 3, 2)
        && b.get(at + 5).is_none_or(|c| !c.is_ascii_digit())
    {
        take(hundreds(v));
    }
    // Crucial Ballistix: two digits, then C and the latency (BL...G36C16...).
    if p.starts_with("BL") {
        for i in 1..b.len() {
            if b[i - 1] == b'G'
                && let Some(v) = digits(i, 2)
                && b.get(i + 2) == Some(&b'C')
                && digits(i + 3, 2).is_some()
            {
                take(hundreds(v));
            }
        }
    }
    best
}

/// Desktop DDR4/DDR5 memory running well under the speed its sticks are made for (XMP or
/// EXPO left off in the BIOS): (running, made for) in MT/s. The game copies a lot of memory
/// each frame, so this costs frame rate. Only desktop sticks (DIMM): a laptop's speed is
/// fixed. `DILIH_RAM_CHECK=0`: never said.
pub fn below_rating() -> Option<(u32, u32)> {
    static SLOW: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    *SLOW.get_or_init(|| {
        if std::env::var_os("DILIH_RAM_CHECK").is_some_and(|v| v == "0") {
            return None;
        }
        let found = slow_sticks(&sticks(smbios_tables()?.get(8..)?));
        if let Some((running, made_for)) = found {
            tracing::warn!("{}", advice(running, made_for));
        }
        found
    })
}

/// [`below_rating`] of the sticks found.
fn slow_sticks(sticks: &[Stick]) -> Option<(u32, u32)> {
    let desktop: Vec<&Stick> = sticks.iter().filter(|s| s.form == DIMM && matches!(s.kind, DDR4 | DDR5)).collect();
    if desktop.is_empty() || desktop.len() != sticks.len() {
        return None;
    }
    // The slowest stick's speed is the one they all run at.
    let running = desktop.iter().map(|s| s.configured).filter(|&v| v > 0).min()?;
    // What all of them are made for: the lowest any one of them says.
    let made_for = desktop
        .iter()
        .map(|s| part_speed(&s.part).unwrap_or(0).max(s.rated))
        .min()?;
    // 200 MT/s of slack: boards round (3466 for 3600), and small gaps are not worth a note.
    (made_for >= running + 200).then_some((running, made_for))
}


/// What is said of memory running at `running` MT/s whose sticks are made for `made_for`.
pub fn advice(running: u32, made_for: u32) -> String {
    format!(
        "RAM runs at {running} MT/s, its sticks are made for {made_for} MT/s: turn on XMP (Intel) or EXPO (AMD) in the PC's BIOS, \
         if the board has it (the game copies a lot of memory each frame; DILIH_RAM_CHECK=0: not said)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_numbers_say_their_speed() {
        assert_eq!(part_speed("F5-6000J3038F16G"), Some(6000));
        assert_eq!(part_speed("F4-3600C16-16GTZNC"), Some(3600));
        assert_eq!(part_speed("CMK32GX4M2E3200C16"), Some(3200));
        assert_eq!(part_speed("CMH32GX5M2B6000C30"), Some(6000));
        assert_eq!(part_speed("FF3D516G6000HC38ABK"), Some(6000));
        assert_eq!(part_speed("KF560C36BBE-16"), Some(6000));
        assert_eq!(part_speed("KF432C16BB/8"), Some(3200));
        assert_eq!(part_speed("KF426C16BB/8"), Some(2666));
        assert_eq!(part_speed("BL2K8G36C16U4B"), Some(3600));
        // No speed in it: Samsung, SK hynix, Micron OEM sticks, Kingston ValueRAM.
        assert_eq!(part_speed("M378A2K43EB1-CWE"), None);
        assert_eq!(part_speed("HMCG88AGBUA081N"), None);
        assert_eq!(part_speed("MTC8C1084S1UC48BA1"), None);
        assert_eq!(part_speed("KVR32N22S8/8"), None);
        assert_eq!(part_speed(""), None);
    }

    fn stick(kind: u8, form: u8, rated: u32, configured: u32, part: &str) -> Stick {
        Stick { kind, form, rated, configured, part: part.to_owned() }
    }

    #[test]
    fn slow_desktop_memory_is_found() {
        // XMP off: a 6000 kit at its 4800 JEDEC speed.
        let off = [stick(DDR5, DIMM, 4800, 4800, "F5-6000J3038F16G"), stick(DDR5, DIMM, 4800, 4800, "F5-6000J3038F16G")];
        assert_eq!(slow_sticks(&off), Some((4800, 6000)));
        // XMP on.
        let on = [stick(DDR5, DIMM, 4800, 6000, "F5-6000J3038F16G"), stick(DDR5, DIMM, 4800, 6000, "F5-6000J3038F16G")];
        assert_eq!(slow_sticks(&on), None);
        // A board rounding 3600 to 3466 is not worth a note.
        assert_eq!(slow_sticks(&[stick(DDR4, DIMM, 2133, 3466, "F4-3600C16-16GTZNC")]), None);
        // OEM sticks with nothing in the name, at their own speed.
        assert_eq!(slow_sticks(&[stick(DDR4, DIMM, 3200, 3200, "M378A2K43EB1-CWE")]), None);
        // Firmware that reports the rated speed itself.
        assert_eq!(slow_sticks(&[stick(DDR4, DIMM, 3200, 2133, "")]), Some((2133, 3200)));
        // Mixed kits: the slowest stick's rating counts.
        let mixed = [stick(DDR4, DIMM, 2133, 2133, "F4-3600C16-16GTZNC"), stick(DDR4, DIMM, 2133, 2133, "M378A2K43EB1-CWE")];
        assert_eq!(slow_sticks(&mixed), None);
        // Laptops (SO-DIMM, soldered LPDDR) are left alone.
        assert_eq!(slow_sticks(&[stick(DDR5, 0x0D, 4800, 4800, "KF560S40IB-16")]), None);
        assert_eq!(slow_sticks(&[stick(0x23, 0x0B, 6400, 6400, "")]), None);
        assert_eq!(slow_sticks(&[]), None);
    }

    #[test]
    fn sticks_of_a_table() {
        let mut t = Vec::new();
        for (size, part) in [(16384u16, 2u8), (0, 0), (16384, 2)] {
            let mut s = vec![0u8; 0x5C];
            s[0] = 17;
            s[1] = 0x5C;
            s[0x0C..0x0E].copy_from_slice(&size.to_le_bytes());
            s[0x0E] = DIMM;
            s[0x12] = DDR5;
            s[0x15..0x17].copy_from_slice(&4800u16.to_le_bytes());
            s[0x1A] = part;
            // configured speed in the extended field
            s[0x20..0x22].copy_from_slice(&0xFFFFu16.to_le_bytes());
            s[0x58..0x5C].copy_from_slice(&4800u32.to_le_bytes());
            t.extend(s);
            t.extend(b"DIMM_A1\0F5-6000J3038F16G\0\0");
        }
        t.extend([127, 4, 0, 0, 0, 0]);
        let found = sticks(&t);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0], stick(DDR5, DIMM, 4800, 4800, "F5-6000J3038F16G"));
        assert_eq!(slow_sticks(&found), Some((4800, 6000)));
    }

    #[test]
    fn the_advice_names_both_speeds_and_the_switch() {
        let said = advice(4800, 6000);
        assert!(said.contains("4800 MT/s") && said.contains("6000 MT/s") && said.contains("EXPO") && said.contains("DILIH_RAM_CHECK=0"), "{said}");
    }
}
