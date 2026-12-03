//! What a submit recording holds and how it is written: plain little-endian
//! fields in order, events in chunks of a few MB, each chunk deflated
//! (`steps.bin`), and the table of copies beside them (`copies.bin`). Read
//! on the machine that wrote it; nothing is kept compatible between versions
//! beyond the magic.

/// The start of `steps.bin`.
pub(crate) const MAGIC: &[u8; 8] = b"DILIHSR1";
/// A chunk is cut once it holds this much (events never straddle two).
pub(crate) const CHUNK: usize = 4 << 20;
/// Title memory pages as the kernel's write watch counts them.
pub(crate) const PAGE: usize = 4096;

// Events.
/// Pages the write watch or a guard said were written: `u32 n`, then each
/// `u64 address, u8 kind` and, of kind [`P_BYTES`], the page.
pub(crate) const E_PAGES: u8 = 1;
/// What shaders wrote, put into title memory: `u64 address, u32 bytes`, the bytes.
pub(crate) const E_LANDED: u8 = 2;
/// A submission's steps: `u64 number, u32 parts, u32 each, u32 lists`, per
/// list `u32 steps` and the steps.
pub(crate) const E_SUBMIT: u8 = 3;
/// A present: `u64` microseconds since the recording began.
pub(crate) const E_PRESENT: u8 = 4;
/// A five-second line of the run: `f64 frames, u32 n, n u64` ([`Live`]).
pub(crate) const E_LIVE: u8 = 5;

/// A page with its bytes (they changed, or the page is new to the recording).
pub(crate) const P_BYTES: u8 = 0;
/// A page written with the bytes it held: the replay writes one byte back.
pub(crate) const P_TOUCH: u8 = 1;

// Steps (`crate::host`'s `Step`s, by kind).
pub(crate) const S_REFRESH: u8 = 1; // u64 copy id, u64 address, u64 bytes
pub(crate) const S_WRITE: u8 = 2; // u64 copy id, u64 address, u64 bytes
pub(crate) const S_COPY: u8 = 3; // u64 destination, u64 source, u64 bytes
pub(crate) const S_FILL: u8 = 4; // u64 source, u64 bytes
pub(crate) const S_RUN: u8 = 5;
pub(crate) const S_HOST: u8 = 6; // u64 from, u64 to
pub(crate) const S_TEXTURE: u8 = 7;
pub(crate) const S_PLANE: u8 = 8;
pub(crate) const S_PLACED: u8 = 9; // u64 bytes
pub(crate) const S_TAKEN: u8 = 10; // a copy or fill done on the card

// `copies.bin` records.
/// `u64 id, u64 start, u64 bytes, u8 flags`: a copy first seen, or its flags changed.
pub(crate) const C_COPY: u8 = 1;
/// `u64 start, u64 bytes`: title memory steps read or write outside copies.
pub(crate) const C_EXTRA: u8 = 2;

// Copy flags.
pub(crate) const F_CARD: u8 = 1;
pub(crate) const F_GUARDED: u8 = 2;
pub(crate) const F_UNWATCHED: u8 = 4;
pub(crate) const F_IN_PLACE: u8 = 8;
pub(crate) const F_TILED: u8 = 16;
pub(crate) const F_BAR: u8 = 32;

/// The values of an [`E_LIVE`] line, by index: totals over its frames.
pub(crate) mod live {
    /// `SPLIT[0]`, `[8]`, `[1]`, `[2]`, `[3]` of `crate::host`, nanoseconds.
    pub(crate) const ASK: usize = 0;
    pub(crate) const FIND: usize = 1;
    pub(crate) const UNDER: usize = 2;
    pub(crate) const STEPS: usize = 3;
    pub(crate) const SNAPSHOTS: usize = 4;
    /// `PREPARING` (copies: microseconds, bytes; textures: microseconds).
    pub(crate) const COPY_US: usize = 5;
    pub(crate) const COPY_BYTES: usize = 6;
    pub(crate) const TEXTURE_US: usize = 7;
    /// Preludes made between the lists' steps, nanoseconds.
    pub(crate) const PRELUDE_NS: usize = 8;
    /// Write-watch calls, the 4 KiB pages they answered, their nanoseconds.
    pub(crate) const ASKS: usize = 9;
    pub(crate) const ASKED_PAGES: usize = 10;
    pub(crate) const ASK_NS: usize = 11;
    /// Writes guards took.
    pub(crate) const FAULTS: usize = 12;
    /// The recorder's own time on the threads it hooks.
    pub(crate) const RECORDER_NS: usize = 13;
    /// Submissions recorded.
    pub(crate) const SUBMISSIONS: usize = 14;
    /// Of `RECORDER_NS`, the time inside write-watch answers (in the run's asking).
    pub(crate) const RECORDER_ASK_NS: usize = 15;
    pub(crate) const N: usize = 16;
}

/// Little-endian writing into a buffer.
pub(crate) trait Put {
    fn u8(&mut self, v: u8);
    fn u32(&mut self, v: u32);
    fn u64(&mut self, v: u64);
}

impl Put for Vec<u8> {
    fn u8(&mut self, v: u8) {
        self.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.extend_from_slice(&v.to_le_bytes());
    }
}

/// Reading what [`Put`] wrote; `None` at a cut end.
pub(crate) struct Get<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) at: usize,
}

impl<'a> Get<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Get { data, at: 0 }
    }
    pub(crate) fn done(&self) -> bool {
        self.at >= self.data.len()
    }
    pub(crate) fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let b = self.data.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(b)
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    pub(crate) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }
    pub(crate) fn usize(&mut self) -> Option<usize> {
        usize::try_from(self.u64()?).ok()
    }
}

/// One step as read back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Refresh(u64, usize, usize),
    Write(u64, usize, usize),
    Copy(usize, usize, usize),
    Fill(usize, usize),
    Run,
    Host(usize, usize),
    Texture,
    Plane,
    Placed(usize),
    Taken,
}

impl Step {
    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        match *self {
            Step::Refresh(id, at, n) | Step::Write(id, at, n) => {
                out.u8(if matches!(self, Step::Refresh(..)) { S_REFRESH } else { S_WRITE });
                out.u64(id);
                out.u64(at as u64);
                out.u64(n as u64);
            }
            Step::Copy(dst, src, n) => {
                out.u8(S_COPY);
                out.u64(dst as u64);
                out.u64(src as u64);
                out.u64(n as u64);
            }
            Step::Fill(src, n) => {
                out.u8(S_FILL);
                out.u64(src as u64);
                out.u64(n as u64);
            }
            Step::Run => out.u8(S_RUN),
            Step::Host(from, to) => {
                out.u8(S_HOST);
                out.u64(from as u64);
                out.u64(to as u64);
            }
            Step::Texture => out.u8(S_TEXTURE),
            Step::Plane => out.u8(S_PLANE),
            Step::Placed(n) => {
                out.u8(S_PLACED);
                out.u64(n as u64);
            }
            Step::Taken => out.u8(S_TAKEN),
        }
    }

    pub(crate) fn get(g: &mut Get<'_>) -> Option<Step> {
        Some(match g.u8()? {
            S_REFRESH => Step::Refresh(g.u64()?, g.usize()?, g.usize()?),
            S_WRITE => Step::Write(g.u64()?, g.usize()?, g.usize()?),
            S_COPY => Step::Copy(g.usize()?, g.usize()?, g.usize()?),
            S_FILL => Step::Fill(g.usize()?, g.usize()?),
            S_RUN => Step::Run,
            S_HOST => Step::Host(g.usize()?, g.usize()?),
            S_TEXTURE => Step::Texture,
            S_PLANE => Step::Plane,
            S_PLACED => Step::Placed(g.usize()?),
            S_TAKEN => Step::Taken,
            _ => return None,
        })
    }
}

/// A submission as read back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Submission {
    pub(crate) number: u64,
    pub(crate) parts: Vec<usize>,
    pub(crate) lists: Vec<Vec<Step>>,
}

impl Submission {
    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        out.u8(E_SUBMIT);
        out.u64(self.number);
        out.u32(self.parts.len() as u32);
        for &p in &self.parts {
            out.u32(p as u32);
        }
        out.u32(self.lists.len() as u32);
        for list in &self.lists {
            out.u32(list.len() as u32);
            for step in list {
                step.put(out);
            }
        }
    }

    fn get(g: &mut Get<'_>) -> Option<Submission> {
        let number = g.u64()?;
        let parts = (0..g.u32()?).map(|_| g.u32().map(|p| p as usize)).collect::<Option<Vec<_>>>()?;
        let lists = (0..g.u32()?)
            .map(|_| (0..g.u32()?).map(|_| Step::get(g)).collect::<Option<Vec<_>>>())
            .collect::<Option<Vec<_>>>()?;
        Some(Submission { number, parts, lists })
    }
}

/// One event as read back; pages and bytes borrow the chunk.
#[derive(Debug, PartialEq)]
pub(crate) enum Event<'a> {
    /// (address, the page's bytes, or `None`: written with what it held).
    Pages(Vec<(usize, Option<&'a [u8]>)>),
    Landed(usize, &'a [u8]),
    Submit(Submission),
    Present(u64),
    Live(f64, Vec<u64>),
}

impl<'a> Event<'a> {
    /// The next event of a chunk; `None` at its end, `Some(Err)` if it is cut or unknown.
    pub(crate) fn next(g: &mut Get<'a>) -> Option<Result<Event<'a>, ()>> {
        if g.done() {
            return None;
        }
        let event = || -> Option<Event<'a>> {
            Some(match g.u8()? {
                E_PAGES => {
                    let n = g.u32()? as usize;
                    let mut pages = Vec::with_capacity(n);
                    for _ in 0..n {
                        let at = g.usize()?;
                        let bytes = match g.u8()? {
                            P_BYTES => Some(g.bytes(PAGE)?),
                            P_TOUCH => None,
                            _ => return None,
                        };
                        pages.push((at, bytes));
                    }
                    Event::Pages(pages)
                }
                E_LANDED => {
                    let at = g.usize()?;
                    let n = g.u32()? as usize;
                    Event::Landed(at, g.bytes(n)?)
                }
                E_SUBMIT => Event::Submit(Submission::get(g)?),
                E_PRESENT => Event::Present(g.u64()?),
                E_LIVE => {
                    let frames = f64::from_bits(g.u64()?);
                    let n = g.u32()? as usize;
                    Event::Live(frames, (0..n).map(|_| g.u64()).collect::<Option<Vec<_>>>()?)
                }
                _ => return None,
            })
        }();
        Some(event.ok_or(()))
    }
}

/// Writes a [`E_LIVE`] event.
pub(crate) fn put_live(out: &mut Vec<u8>, frames: f64, values: &[u64]) {
    out.u8(E_LIVE);
    out.u64(frames.to_bits());
    out.u32(values.len() as u32);
    for &v in values {
        out.u64(v);
    }
}

/// A chunk as written to `steps.bin`: raw length, deflated length, the deflated bytes.
pub(crate) fn pack(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; zlib_rs::compress_bound(raw.len()) + 8];
    let (packed, rc) = zlib_rs::compress_slice(&mut out[8..], raw, zlib_rs::DeflateConfig::new(1));
    debug_assert_eq!(rc, zlib_rs::ReturnCode::Ok);
    let n = packed.len();
    out[..4].copy_from_slice(&(raw.len() as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(n as u32).to_le_bytes());
    out.truncate(8 + n);
    out
}

/// Reads chunks of `steps.bin` one after the other.
pub(crate) struct Chunks<R> {
    file: R,
    packed: Vec<u8>,
}

impl<R: std::io::Read> Chunks<R> {
    /// After the magic; an error if it is not there.
    pub(crate) fn new(mut file: R) -> std::io::Result<Self> {
        let mut magic = [0u8; 8];
        file.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a submit recording (steps.bin)"));
        }
        Ok(Chunks { file, packed: Vec::new() })
    }

    /// The next chunk's events, inflated into `raw`; `Ok(false)` at the end
    /// (also at a chunk cut short: the recording ended while it was written).
    pub(crate) fn next(&mut self, raw: &mut Vec<u8>) -> std::io::Result<bool> {
        let mut head = [0u8; 8];
        match self.file.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
        let n = u32::from_le_bytes(head[..4].try_into().unwrap_or_default()) as usize;
        let packed = u32::from_le_bytes(head[4..].try_into().unwrap_or_default()) as usize;
        self.packed.resize(packed, 0);
        match self.file.read_exact(&mut self.packed) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
        raw.resize(n, 0);
        let (out, rc) = zlib_rs::decompress_slice(raw, &self.packed, zlib_rs::InflateConfig::default());
        if rc != zlib_rs::ReturnCode::Ok || out.len() != n {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "a chunk of steps.bin does not inflate"));
        }
        Ok(true)
    }
}

/// A copy of the table in `copies.bin`: where it is, and its flags when first
/// seen and last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CopyInfo {
    pub(crate) start: usize,
    pub(crate) len: usize,
    pub(crate) first: u8,
    pub(crate) last: u8,
}

/// `copies.bin` read: the copies by id, and the extra ranges.
#[derive(Default)]
pub(crate) struct Table {
    pub(crate) copies: std::collections::HashMap<u64, CopyInfo>,
    pub(crate) extras: Vec<(usize, usize)>,
}

impl Table {
    /// Every whole record of `data` (a cut last one is left out).
    pub(crate) fn read(data: &[u8]) -> Table {
        let mut t = Table::default();
        let mut g = Get::new(data);
        loop {
            let ok = (|| -> Option<()> {
                match g.u8()? {
                    C_COPY => {
                        let (id, start, len, flags) = (g.u64()?, g.usize()?, g.usize()?, g.u8()?);
                        t.copies
                            .entry(id)
                            .and_modify(|c| c.last = flags)
                            .or_insert(CopyInfo { start, len, first: flags, last: flags });
                    }
                    C_EXTRA => t.extras.push((g.usize()?, g.usize()?)),
                    _ => return None,
                }
                Some(())
            })();
            if ok.is_none() {
                break;
            }
        }
        t
    }
}

pub(crate) fn put_copy(out: &mut Vec<u8>, id: u64, start: usize, len: usize, flags: u8) {
    out.u8(C_COPY);
    out.u64(id);
    out.u64(start as u64);
    out.u64(len as u64);
    out.u8(flags);
}

pub(crate) fn put_extra(out: &mut Vec<u8>, start: usize, len: usize) {
    out.u8(C_EXTRA);
    out.u64(start as u64);
    out.u64(len as u64);
}
