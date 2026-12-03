//! (`dilih warm --library`; off unless asked for) The warm-up writes the host
//! pipeline library a run reads.
//!
//! The warm-up made its pipelines for the driver alone: each of its processes
//! kept what it made in a library in memory and let it go when it ended. A
//! run after a change of the translator then began with "no host pipeline
//! library yet" although the warm-up had just made the pipelines it draws
//! with (run AO28, 2026-12-03: 3,867 made by the warm-up; the run made 1,556
//! of them again in its first 78 s, and drew its world at 0.2 frames a second
//! behind the rest).
//!
//! With `--library` the same pipelines are also put where a run looks:
//!
//! 1. Each process that makes pipelines ([`Role::Writer`]) makes them as
//!    before and reads nothing of the library. When it has made its share it
//!    writes what it holds as a piece of its own in the translation's folder
//!    ([`write_piece`]): through a staging file that takes the piece's name
//!    only when it is whole, under a name no other process has (the
//!    warm-up's tag and the process's number). A process that is killed
//!    leaves no piece, or a staging file nothing reads; the main file, the
//!    index and the other pieces are never written by it.
//! 2. One process after them ([`Role::Merger`]) reads the library as a run
//!    does (the main file, then every piece), makes the same pipelines once
//!    more, which now come out of the pieces, and stores those that came out
//!    of this warm-up's pieces in one new piece ([`merge`]); then it removes
//!    this warm-up's pieces, whose pipelines the new one holds. A pipeline the
//!    main file or another piece holds already is left where it is. If this
//!    process fails, the warm-up's pieces stay, and a run loads them as it
//!    loads any piece.
//!
//! Neither is a run to the library: the index is not written, nothing is
//! removed for its age or for the cap, and the other translations' folders
//! are left. The new piece is named as a run's piece, so the next start loads
//! it as one.
//!
//! Static samplers: with the cache folder set, these processes read the list
//! of samplers the runs wrote down, so each sampler has the place a run gives
//! it, and a pipeline stored here is the pipeline a run would have stored
//! (`crate::pipeline::samplers`).
//!
//! Not with `DILIH_PSO_SAVE_PLAY=1`, where a run reads no pieces.

use super::*;

/// What a process of the warm-up is to the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// It makes pipelines and writes them as a piece of its own.
    Writer,
    /// It puts the warm-up's pieces into one.
    Merger,
}

/// This process's role and its warm-up's tag ([`start`]).
static WARM: OnceLock<(Role, String)> = OnceLock::new();

/// In a warm-up piece's name, before the tag: what tells it from a run's.
const MARK: &str = "w";

/// Since the start: pipelines the merge took out of the warm-up's pieces.
static CARRIED: AtomicU64 = AtomicU64::new(0);

/// This process is `role` in the warm-up tagged `tag`, over the pipeline
/// cache folder `dir`: to be called before its first pipeline. False, and
/// nothing changed, where the library has no pieces
/// (`DILIH_PSO_SAVE_PLAY=1`), the tag cannot stand in a file's name, or a
/// role was given already.
pub(crate) fn start(dir: PathBuf, role: Role, tag: &str) -> bool {
    if save_in_play() || !tag_ok(tag) || WARM.set((role, tag.to_owned())).is_err() {
        return false;
    }
    use_pipeline_cache(dir);
    true
}

/// This process's role, if it is one of a warm-up's.
pub(super) fn role() -> Option<Role> {
    WARM.get().map(|warm| warm.0)
}

/// Whether `tag` can be a warm-up's: 1 to 32 hex digits, no capitals.
fn tag_ok(tag: &str) -> bool {
    (1..=32).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The name of a piece of the warm-up `tag`: written by its process `pid`,
/// which started at `stamp`, as that process's `n`th. It sorts among the
/// runs' pieces by when it was started.
fn warm_piece_name(stamp: u64, tag: &str, pid: u32, n: u64) -> String {
    format!("{PIECE_PREFIX}{stamp:012x}-{MARK}{tag}-{pid}-{n}{PIECE_SUFFIX}")
}

/// The tag of the warm-up that wrote the piece named `name`; `None`: a run's
/// piece, or no piece.
fn warm_tag(name: &str) -> Option<&str> {
    let mut parts = name.strip_prefix(PIECE_PREFIX)?.strip_suffix(PIECE_SUFFIX)?.split('-');
    let _stamp = parts.next()?;
    let tag = parts.next()?.strip_prefix(MARK)?;
    tag_ok(tag).then_some(tag)
}

/// The tag of the warm-up whose process left the staging file named `name`
/// (a piece it was writing when it was killed: `write_atomically`'s name).
fn staging_tag(name: &str) -> Option<&str> {
    let (piece, _) = name.split_once(".tmp-")?;
    warm_tag(piece)
}

/// The translation's folder in the cache folder, made if it is not there:
/// [`library_dir`] without what a run's start does there (no other
/// translation's folder is removed, nothing is counted).
fn key_dir() -> Option<PathBuf> {
    let dir = DIR.get()?;
    let at = if keyed() { dir.join(key_folder(&crate::shader_cache::translation())) } else { dir.clone() };
    std::fs::create_dir_all(&at).ok()?;
    Some(at)
}

/// The library of a process of the warm-up; `None`: this process is none
/// (a run, or another tool), and opens the library as it always did.
pub(super) fn open_for(device: &ID3D12Device1) -> Option<Option<Library>> {
    let (role, tag) = WARM.get()?;
    Some(match role {
        // As the warm-up's processes always had it: in memory, empty.
        Role::Writer => open(device, Blob::None),
        Role::Merger => key_dir().and_then(|dir| open_merger(device, &dir, tag)),
    })
}

/// The library the merge reads in `dir`: the main file and every piece not
/// yet in it, as a run's start reads them, without counting a run. The
/// pieces of the warm-up `tag` are read into memory, not mapped (their files
/// are removed when their pipelines are written anew, [`merge_in`]), and
/// marked: what is loaded from them is stored again.
fn open_merger(device: &ID3D12Device1, dir: &std::path::Path, tag: &str) -> Option<Library> {
    let covers = std::fs::read_to_string(dir.join(INDEX_FILE))
        .ok()
        .and_then(|text| Index::read(&text))
        .map(|index| index.covers)
        .unwrap_or_default();
    let mut library = open(device, Blob::of(dir))?;
    let (to_load, _) = sort_pieces(file_names(dir), &covers);
    for name in to_load {
        let path = dir.join(&name);
        if warm_tag(&name) != Some(tag) {
            // A run's piece, or another warm-up's: read as a run reads it,
            // and left as it is.
            if let Some(part) = open_piece(device, &path) {
                library.pieces.push(part);
            }
            continue;
        }
        match held_piece(device, &path) {
            Some(mut part) => {
                part.carry = true;
                library.pieces.push(part);
            }
            // One the host refuses holds nothing a run could load.
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    Some(library)
}

/// A piece's library made from its bytes in memory; `None` if the file is
/// not there, is empty, or the host refuses it.
fn held_piece(device: &ID3D12Device1, path: &std::path::Path) -> Option<Part> {
    let blob = Blob::Held(std::fs::read(path).ok().filter(|bytes| !bytes.is_empty())?);
    let library = make_library(device, blob.bytes()).ok()?;
    let file = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    Some(Part::new(library, blob, file))
}

/// The merge loaded `pso`, named `name`, from one of its warm-up's pieces:
/// it goes into the piece that takes their place ([`Library::load`]).
pub(super) fn carry(library: &Library, name: PCWSTR, pso: &ID3D12PipelineState) {
    if library.store(name, pso) {
        CARRIED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Pipelines the merge took out of the warm-up's pieces, since the start.
pub(crate) fn carried() -> u64 {
    CARRIED.load(Ordering::Relaxed)
}

/// What a writer's piece holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Written {
    /// Its file's name in the translation's folder.
    pub(crate) file: String,
    pub(crate) pipelines: u64,
    pub(crate) bytes: u64,
}

/// Writes the pipelines `library` took in since its last save into `dir`,
/// as a piece of process `pid` of the warm-up `tag`; `None` if there are
/// none. The piece has its name only when it is whole.
fn write_piece_in(dir: &std::path::Path, library: &Library, tag: &str, pid: u32) -> std::io::Result<Option<Written>> {
    let pipelines = library.added.load(Ordering::Relaxed);
    library.take_fresh();
    let waiting: Vec<(usize, ID3D12PipelineLibrary1)> =
        lock(&library.taken).iter().enumerate().filter(|(_, t)| !t.on_disk).map(|(at, t)| (at, t.library.clone())).collect();
    let mut written: Option<Written> = None;
    for (at, piece) in waiting {
        // SAFETY: a plain query; nothing is stored in a taken library.
        let size = unsafe { piece.GetSerializedSize() };
        let mut buffer = vec![0u8; size];
        // SAFETY: a buffer of the size the library asks for.
        unsafe { piece.Serialize(&mut buffer) }.map_err(|e| std::io::Error::other(e.to_string()))?;
        let file = warm_piece_name(run_stamp(), tag, pid, at as u64);
        write_atomically(&dir.join(&file), &buffer)?;
        if let Some(taken) = lock(&library.taken).get_mut(at) {
            taken.on_disk = true;
        }
        let all = written.get_or_insert(Written { file: String::new(), pipelines, bytes: 0 });
        all.bytes += size as u64;
        all.file = file;
    }
    Ok(written)
}

/// Writes the pipelines this process made as its piece of the library
/// ([`Role::Writer`]); `None`: it made none the library takes, or it is no
/// writer.
pub(crate) fn write_piece() -> std::io::Result<Option<Written>> {
    let Some((Role::Writer, tag)) = WARM.get().map(|(role, tag)| (*role, tag.as_str())) else { return Ok(None) };
    // (The library first: the folder's name wants the host open.)
    let Some(library) = library() else { return Ok(None) };
    let Some(dir) = key_dir() else { return Ok(None) };
    write_piece_in(&dir, library, tag, std::process::id())
}

/// What a merge gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Merged {
    /// The translation's folder.
    pub(crate) folder: PathBuf,
    /// Pipelines in the new piece, and its bytes.
    pub(crate) pipelines: u64,
    pub(crate) bytes: u64,
    /// The warm-up's pieces removed.
    pub(crate) pieces: usize,
}

/// Writes what the merge stored in `library` (the pipelines it loaded from
/// the pieces of the warm-up `tag`, and those it had to make) as one piece
/// of `dir`, named as a run's; then removes that warm-up's pieces, whose
/// pipelines the new piece holds, and the staging files its killed
/// processes left. An error, and nothing removed, if the new piece could
/// not be written.
fn merge_in(dir: &std::path::Path, library: &Library, tag: &str) -> std::io::Result<Merged> {
    let pipelines = library.added.load(Ordering::Relaxed);
    let bytes = write_pieces(dir, library);
    if lock(&library.taken).iter().any(|t| !t.on_disk) {
        return Err(std::io::Error::other("the merged piece was not written; the warm-up's pieces are left as they are"));
    }
    let mut pieces = 0;
    for part in library.pieces.iter().filter(|part| part.carry) {
        if std::fs::remove_file(dir.join(&part.file)).is_ok() {
            pieces += 1;
        }
    }
    for name in file_names(dir) {
        if staging_tag(&name) == Some(tag) {
            let _ = std::fs::remove_file(dir.join(&name));
        }
    }
    Ok(Merged { folder: dir.to_owned(), pipelines, bytes, pieces })
}

/// The merge's end ([`Role::Merger`]): one piece for the warm-up's
/// ([`merge_in`]); `None` if this process is no merger.
pub(crate) fn merge() -> std::io::Result<Option<Merged>> {
    let Some((Role::Merger, tag)) = WARM.get().map(|(role, tag)| (*role, tag.as_str())) else { return Ok(None) };
    let Some(library) = library() else { return Ok(None) };
    let Some(dir) = key_dir() else { return Ok(None) };
    let merged = merge_in(&dir, library, tag)?;
    if keyed() {
        // As a run's start leaves it: of the other translations' folders,
        // those opened last are kept ([`sweep`]).
        let _ = std::fs::write(dir.join(OPENED_FILE), run_stamp().to_string());
    }
    Ok(Some(merged))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::core::s;

    #[test]
    fn a_warm_ups_piece_is_told_from_a_runs_by_its_name() {
        let ours = warm_piece_name(0x01a2_3b04_f1f3, "1a2b3c", 4242, 0);
        assert_eq!(ours, "host-pipelines-01a23b04f1f3-w1a2b3c-4242-0.add");
        assert!(is_piece(&ours));
        assert_eq!(warm_tag(&ours), Some("1a2b3c"));
        // A run's piece, the main file, the index, a list.
        assert_eq!(warm_tag(&piece_name(0x01a2_3b04_f1f3, 3)), None);
        assert_eq!(warm_tag(LIBRARY_FILE), None);
        assert_eq!(warm_tag(INDEX_FILE), None);
        assert_eq!(warm_tag("early-pipelines.txt"), None);
        // Not a tag: empty, capitals, other letters.
        assert_eq!(warm_tag("host-pipelines-01a23b04f1f3-w-1-0.add"), None);
        assert_eq!(warm_tag("host-pipelines-01a23b04f1f3-wABC-1-0.add"), None);
        assert_eq!(warm_tag("host-pipelines-01a23b04f1f3-wxyz-1-0.add"), None);
        assert!(tag_ok("0") && tag_ok("deadbeef") && tag_ok(&"f".repeat(32)));
        assert!(!tag_ok("") && !tag_ok("DEAD") && !tag_ok("a-b") && !tag_ok(&"f".repeat(33)));
    }

    /// What a killed process leaves of a piece it was writing is no piece,
    /// and is known for its warm-up's.
    #[test]
    fn a_staging_file_is_no_piece_and_names_its_warm_up() {
        let piece = warm_piece_name(7, "abc", 99, 0);
        let staging = format!("{piece}.tmp-99-0");
        assert!(!is_piece(&staging));
        assert_eq!(warm_tag(&staging), None);
        assert_eq!(staging_tag(&staging), Some("abc"));
        // A run's staging file, a whole piece, another file.
        assert_eq!(staging_tag(&format!("{}.tmp-99-0", piece_name(7, 0))), None);
        assert_eq!(staging_tag(&piece), None);
        assert_eq!(staging_tag("host-pipelines.index.tmp-99-0"), None);
    }

    /// A warm-up's pieces sort among the runs' by when their process
    /// started: those written after a tidy are behind what it covers.
    #[test]
    fn warm_up_pieces_sort_by_their_start_among_the_runs() {
        let names = vec![
            warm_piece_name(30, "abc", 2, 0),
            piece_name(20, 1),
            warm_piece_name(30, "abc", 1, 0),
            piece_name(40, 0),
            piece_name(20, 0),
        ];
        let (to_load, covered) = sort_pieces(names, &piece_name(20, 1));
        assert_eq!(covered, [piece_name(20, 0), piece_name(20, 1)]);
        assert_eq!(to_load, [warm_piece_name(30, "abc", 1, 0), warm_piece_name(30, "abc", 2, 0), piece_name(40, 0)]);
    }

    // ---- With the host: pipelines of our own making -----------------------

    /// The host's device. Where there is none the tests below pass without
    /// having tested anything, and say so; with `DILIH_TEST_NEEDS_HOST=1`
    /// they fail instead, so that a pass is known to be one.
    fn device() -> Option<ID3D12Device1> {
        let device = crate::host::host().and_then(|h| h.device.cast::<ID3D12Device1>().ok());
        if device.is_none() {
            assert!(std::env::var_os("DILIH_TEST_NEEDS_HOST").is_none_or(|v| v != "1"), "no host device, and DILIH_TEST_NEEDS_HOST=1");
            eprintln!("no host GPU here: nothing tested");
        }
        device
    }

    fn bytes(code: &ID3DBlob) -> &[u8] {
        // SAFETY: the blob's own bytes, alive as long as it is.
        unsafe { std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()) }
    }

    fn description(root: &ID3D12RootSignature, code: &ID3DBlob) -> D3D12_COMPUTE_PIPELINE_STATE_DESC {
        let bytes = bytes(code);
        D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(root) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        }
    }

    /// A compute pipeline of our own that stores `value`: its code (the root
    /// signature is in it), the pipeline, and its name in a library.
    struct Made {
        code: ID3DBlob,
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        name: HSTRING,
    }

    impl Made {
        fn new(device: &ID3D12Device1, value: u32) -> Made {
            let source = format!(
                "#define RS \"UAV(u0)\"\nRWByteAddressBuffer b : register(u0);\n[RootSignature(RS)]\n[numthreads(1, 1, 1)]\nvoid main() {{ b.Store(0, {value}u); }}\n"
            );
            let mut code: Option<ID3DBlob> = None;
            // SAFETY: the source and the names live through the call.
            unsafe { D3DCompile(source.as_ptr().cast(), source.len(), s!("warm test"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, None) }
                .expect("compiled");
            let code = code.expect("code");
            // SAFETY: the blob's bytes hold the root signature; the description points at live data.
            let (root, pso) = unsafe {
                let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes(&code)).expect("root signature");
                let pso: ID3D12PipelineState = device.CreateComputePipelineState(&description(&root, &code)).expect("pipeline");
                (root, pso)
            };
            Made { code, root, pso, name: HSTRING::from(format!("warm test pipeline {value}")) }
        }

        fn name(&self) -> PCWSTR {
            PCWSTR(self.name.as_ptr())
        }

        /// Whether `library` gives the pipeline back under its name.
        fn loads_from(&self, library: &Library) -> bool {
            let desc = description(&self.root, &self.code);
            let load = |from: &ID3D12PipelineLibrary1, name: PCWSTR| -> windows::core::Result<ID3D12PipelineState> {
                // SAFETY: the description points at live data.
                unsafe { from.LoadComputePipeline(name, &desc) }
            };
            library.load(&load, self.name()).is_ok()
        }
    }

    /// A library in memory with `made` stored in it, as a process that made them has it.
    fn holding(device: &ID3D12Device1, made: &[&Made]) -> Library {
        let library = open(device, Blob::None).expect("a library");
        for m in made {
            assert!(library.store(m.name(), &m.pso));
        }
        library
    }

    /// The library as a run's start reads `dir` (the main file, then every
    /// piece; no index, no watch), and the pieces the host refused.
    fn run_reads(device: &ID3D12Device1, dir: &std::path::Path) -> (Library, Vec<String>) {
        let mut library = open(device, Blob::of(dir)).expect("a library");
        let (to_load, _) = sort_pieces(file_names(dir), "");
        let mut refused = Vec::new();
        for name in to_load {
            match open_piece(device, &dir.join(&name)) {
                Some(part) => library.pieces.push(part),
                None => refused.push(name),
            }
        }
        (library, refused)
    }

    /// The one piece of a run in `dir` (none of a warm-up's).
    fn runs_piece(dir: &std::path::Path) -> String {
        let mut runs: Vec<String> = file_names(dir).into_iter().filter(|n| is_piece(n) && warm_tag(n).is_none()).collect();
        assert_eq!(runs.len(), 1, "{runs:?}");
        runs.remove(0)
    }

    #[test]
    fn a_writers_piece_is_whole_and_a_run_loads_from_it() {
        let Some(device) = device() else {
            return; // no host GPU here
        };
        let dir = tempfile::tempdir().unwrap();
        let made: Vec<Made> = (0..3).map(|n| Made::new(&device, 100 + n)).collect();
        {
            let writer = holding(&device, &made.iter().collect::<Vec<_>>());
            let written = write_piece_in(dir.path(), &writer, "abc", 7).unwrap().expect("a piece");
            assert_eq!(written.pipelines, 3);
            assert_eq!(warm_tag(&written.file), Some("abc"));
            assert_eq!(std::fs::metadata(dir.path().join(&written.file)).unwrap().len(), written.bytes);
            // Nothing new since: nothing written, and no staging file is left.
            assert_eq!(write_piece_in(dir.path(), &writer, "abc", 7).unwrap(), None);
            assert_eq!(file_names(dir.path()), [written.file]);
        }
        let (run, refused) = run_reads(&device, dir.path());
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(run.pieces.len(), 1);
        for m in &made {
            assert!(m.loads_from(&run));
        }
        assert!(!Made::new(&device, 199).loads_from(&run), "one that was never stored");
    }

    #[test]
    fn the_merge_puts_a_warm_ups_pieces_into_one_and_leaves_the_others() {
        let Some(device) = device() else {
            return; // no host GPU here
        };
        let dir = tempfile::tempdir().unwrap();
        let made: Vec<Made> = (0..6).map(|n| Made::new(&device, 200 + n)).collect();
        let piece = |tag: &str, pid: u32, of: &[usize]| {
            let writer = holding(&device, &of.iter().map(|&n| &made[n]).collect::<Vec<_>>());
            write_piece_in(dir.path(), &writer, tag, pid).unwrap().expect("a piece").file
        };
        // Two processes of the warm-up "abc" (pipelines 0 1 and 2 3), one of
        // another warm-up (4), and a piece a run wrote (5).
        let ours = [piece("abc", 1, &[0, 1]), piece("abc", 2, &[2, 3])];
        let theirs = piece("def", 3, &[4]);
        assert!(write_pieces(dir.path(), &holding(&device, &[&made[5]])) > 0);
        let runs = runs_piece(dir.path());
        let before = std::fs::read(dir.path().join(&runs)).unwrap();

        let merger = open_merger(&device, dir.path(), "abc").expect("a library");
        assert_eq!(merger.pieces.len(), 4);
        assert_eq!(merger.pieces.iter().filter(|part| part.carry).count(), 2);
        // The merge makes every pipeline again: each comes out of a piece,
        // and those of its own warm-up's pieces are stored again.
        for m in &made {
            assert!(m.loads_from(&merger));
        }
        assert_eq!(merger.added.load(Ordering::Relaxed), 4);
        // One it has to make (no piece holds it) goes into the new piece too.
        let new = Made::new(&device, 299);
        assert!(!new.loads_from(&merger));
        assert!(merger.store(new.name(), &new.pso));
        let merged = merge_in(dir.path(), &merger, "abc").unwrap();
        assert_eq!((merged.pipelines, merged.pieces), (5, 2));
        assert!(merged.bytes > 0);
        drop(merger);

        let names = file_names(dir.path());
        assert!(ours.iter().all(|gone| !names.contains(gone)), "{names:?}");
        assert!(names.contains(&theirs) && names.contains(&runs), "{names:?}");
        assert_eq!(names.len(), 3, "the run's piece, the other warm-up's and the new one: {names:?}");
        assert_eq!(names.iter().filter(|n| warm_tag(n).is_none()).count(), 2, "the new piece is named as a run's: {names:?}");
        assert_eq!(std::fs::read(dir.path().join(&runs)).unwrap(), before, "a run's piece is never written");
        // A run's start reads the new piece as any piece, and finds them all.
        let (run, refused) = run_reads(&device, dir.path());
        assert!(refused.is_empty(), "{refused:?}");
        for m in made.iter().chain([&new]) {
            assert!(m.loads_from(&run));
        }
    }

    /// A process killed while it writes its piece leaves a staging file,
    /// which nothing reads; a piece the host refuses (damaged) is dropped by
    /// the merge; and neither costs the pipelines of the whole pieces.
    #[test]
    fn a_killed_writer_leaves_the_library_whole() {
        let Some(device) = device() else {
            return; // no host GPU here
        };
        let dir = tempfile::tempdir().unwrap();
        let made: Vec<Made> = (0..3).map(|n| Made::new(&device, 300 + n)).collect();
        let whole = write_piece_in(dir.path(), &holding(&device, &[&made[0], &made[1]]), "abc", 1).unwrap().expect("a piece").file;
        assert!(write_pieces(dir.path(), &holding(&device, &[&made[2]])) > 0);
        let runs = runs_piece(dir.path());
        let before = std::fs::read(dir.path().join(&runs)).unwrap();
        // What the killed process left: half a piece under its staging name.
        let bytes = std::fs::read(dir.path().join(&whole)).unwrap();
        let staging = format!("{}.tmp-2-0", warm_piece_name(run_stamp(), "abc", 2, 0));
        std::fs::write(dir.path().join(&staging), &bytes[..bytes.len() / 2]).unwrap();
        // And a damaged piece under a piece's name.
        let damaged = warm_piece_name(run_stamp(), "abc", 3, 0);
        std::fs::write(dir.path().join(&damaged), b"not a pipeline library".repeat(16)).unwrap();

        // A run that starts now reads the whole pieces, and the staging file not at all.
        {
            let (run, refused) = run_reads(&device, dir.path());
            assert_eq!(refused, std::slice::from_ref(&damaged));
            assert_eq!(run.pieces.len(), 2);
            for m in &made {
                assert!(m.loads_from(&run));
            }
        }
        // The merge drops the damaged piece and the staging file, and keeps
        // what the whole piece held.
        let merger = open_merger(&device, dir.path(), "abc").expect("a library");
        assert!(!dir.path().join(&damaged).exists());
        for m in &made {
            assert!(m.loads_from(&merger));
        }
        let merged = merge_in(dir.path(), &merger, "abc").unwrap();
        assert_eq!((merged.pipelines, merged.pieces), (2, 1));
        drop(merger);
        let names = file_names(dir.path());
        assert!(![&staging, &whole, &damaged].iter().any(|gone| names.contains(gone)), "{names:?}");
        assert_eq!(names.len(), 2, "the run's piece and the new one: {names:?}");
        assert_eq!(std::fs::read(dir.path().join(&runs)).unwrap(), before, "a run's piece is never written");
        let (run, refused) = run_reads(&device, dir.path());
        assert!(refused.is_empty(), "{refused:?}");
        for m in &made {
            assert!(m.loads_from(&run));
        }
    }

    /// With nothing of the warm-up's to merge, nothing is written or removed.
    #[test]
    fn a_merge_with_nothing_to_merge_writes_nothing() {
        let Some(device) = device() else {
            return; // no host GPU here
        };
        let dir = tempfile::tempdir().unwrap();
        let made = Made::new(&device, 400);
        assert!(write_pieces(dir.path(), &holding(&device, &[&made])) > 0);
        let names = file_names(dir.path());
        let merger = open_merger(&device, dir.path(), "abc").expect("a library");
        assert!(made.loads_from(&merger));
        let merged = merge_in(dir.path(), &merger, "abc").unwrap();
        assert_eq!((merged.pipelines, merged.bytes, merged.pieces), (0, 0, 0));
        drop(merger);
        assert_eq!(file_names(dir.path()), names);
    }
}
