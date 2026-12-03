//! A zip file of stored (not compressed) entries, for the report bundle:
//! what every unzip tool and Windows itself open, in a few lines and with no
//! library. Entries and the whole file stay under 4 GiB (no zip64).

use std::io::{self, Write};

/// The CRC-32 table (polynomial 0xEDB88320), made at compile time.
const TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

pub(crate) fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &b| TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8))
}

/// A time as zip stores it (MS-DOS): (time, date).
pub(crate) fn dos_time(year: u16, month: u16, day: u16, hour: u16, minute: u16, second: u16) -> (u16, u16) {
    let date = (year.saturating_sub(1980).min(127) << 9) | (month << 5) | day;
    let time = (hour << 11) | (minute << 5) | (second / 2);
    (time, date)
}

struct Entry {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

pub(crate) struct Zip<W: Write> {
    out: W,
    written: u64,
    when: (u16, u16),
    entries: Vec<Entry>,
}

fn too_big() -> io::Error {
    io::Error::other("the zip would pass 4 GiB")
}

impl<W: Write> Zip<W> {
    /// A zip written to `out`, every entry dated `when` ([`dos_time`]).
    pub(crate) fn new(out: W, when: (u16, u16)) -> Zip<W> {
        Zip { out, written: 0, when, entries: Vec::new() }
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// Adds the file `name` (forward slashes for folders) holding `data`.
    pub(crate) fn add(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        let offset = u32::try_from(self.written).map_err(|_| too_big())?;
        let size = u32::try_from(data.len()).map_err(|_| too_big())?;
        let crc = crc32(data);
        let mut head = Vec::with_capacity(30 + name.len());
        head.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        head.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        head.extend_from_slice(&0x0800u16.to_le_bytes()); // the name is UTF-8
        head.extend_from_slice(&0u16.to_le_bytes()); // stored
        head.extend_from_slice(&self.when.0.to_le_bytes());
        head.extend_from_slice(&self.when.1.to_le_bytes());
        head.extend_from_slice(&crc.to_le_bytes());
        head.extend_from_slice(&size.to_le_bytes());
        head.extend_from_slice(&size.to_le_bytes());
        head.extend_from_slice(&(name.len() as u16).to_le_bytes());
        head.extend_from_slice(&0u16.to_le_bytes());
        head.extend_from_slice(name.as_bytes());
        self.put(&head)?;
        self.put(data)?;
        self.entries.push(Entry { name: name.to_owned(), crc, size, offset });
        Ok(())
    }

    /// Writes the directory at the end; the zip is whole after this.
    pub(crate) fn finish(mut self) -> io::Result<W> {
        let start = u32::try_from(self.written).map_err(|_| too_big())?;
        let mut dir = Vec::new();
        for e in &self.entries {
            dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            dir.extend_from_slice(&20u16.to_le_bytes()); // made by 2.0
            dir.extend_from_slice(&20u16.to_le_bytes());
            dir.extend_from_slice(&0x0800u16.to_le_bytes());
            dir.extend_from_slice(&0u16.to_le_bytes());
            dir.extend_from_slice(&self.when.0.to_le_bytes());
            dir.extend_from_slice(&self.when.1.to_le_bytes());
            dir.extend_from_slice(&e.crc.to_le_bytes());
            dir.extend_from_slice(&e.size.to_le_bytes());
            dir.extend_from_slice(&e.size.to_le_bytes());
            dir.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            dir.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attributes
            dir.extend_from_slice(&0u32.to_le_bytes()); // external attributes
            dir.extend_from_slice(&e.offset.to_le_bytes());
            dir.extend_from_slice(e.name.as_bytes());
        }
        let count = self.entries.len() as u16;
        let size = dir.len() as u32;
        dir.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        dir.extend_from_slice(&[0; 4]); // this disk, the directory's disk
        dir.extend_from_slice(&count.to_le_bytes());
        dir.extend_from_slice(&count.to_le_bytes());
        dir.extend_from_slice(&size.to_le_bytes());
        dir.extend_from_slice(&start.to_le_bytes());
        dir.extend_from_slice(&0u16.to_le_bytes());
        self.put(&dir)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([b[at], b[at + 1]])
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn crc32_is_the_standard_one() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn dos_times_pack_as_zip_wants() {
        assert_eq!(dos_time(1980, 1, 1, 0, 0, 0), (0, 0x21));
        assert_eq!(dos_time(2026, 12, 2, 13, 45, 31), ((13 << 11) | (45 << 5) | 15, (46 << 9) | (12 << 5) | 2));
    }

    /// The zip read back through its end record and directory, as an unzip
    /// tool reads it.
    #[test]
    fn a_zip_reads_back() {
        let mut z = Zip::new(Vec::new(), dos_time(2026, 12, 2, 10, 0, 0));
        z.add("log.txt", b"hello").unwrap();
        z.add("dir/launcher.ini", b"").unwrap();
        let b = z.finish().unwrap();
        let end = b.len() - 22;
        assert_eq!(u32_at(&b, end), 0x0605_4b50);
        assert_eq!(u16_at(&b, end + 10), 2);
        let (size, mut at) = (u32_at(&b, end + 12) as usize, u32_at(&b, end + 16) as usize);
        assert_eq!(at + size, end);
        let mut found = Vec::new();
        while at < end {
            assert_eq!(u32_at(&b, at), 0x0201_4b50);
            let (crc, len, name_len) = (u32_at(&b, at + 16), u32_at(&b, at + 24) as usize, u16_at(&b, at + 28) as usize);
            let local = u32_at(&b, at + 42) as usize;
            let name = std::str::from_utf8(&b[at + 46..at + 46 + name_len]).unwrap().to_owned();
            assert_eq!(u32_at(&b, local), 0x0403_4b50);
            assert_eq!(u16_at(&b, local + 26) as usize, name_len);
            let data = &b[local + 30 + name_len..local + 30 + name_len + len];
            assert_eq!(crc32(data), crc);
            found.push((name, data.to_vec()));
            at += 46 + name_len;
        }
        assert_eq!(found, [("log.txt".to_owned(), b"hello".to_vec()), ("dir/launcher.ini".to_owned(), Vec::new())]);
    }
}
