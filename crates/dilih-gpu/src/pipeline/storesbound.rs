//! (`DILIH_INDIRECT_BATCH=4`, `crate::draw::batches`) Whether everything a shader can store to
//! buffers goes through views a list is told of at every bind of it: then a batch of indirect
//! records stays open past it, and what it may have written is known by address.
//!
//! From OP-lite (crates/victory-gpu/src/pipeline.rs), ported there from ProjectLeonida/mandy
//! 120ffc2a, GPL-3.0-or-later.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use super::{Shader, Translated};

/// Whether a console program can store to buffer memory otherwise than through a buffer view:
/// of what `super::stores` counts as a store, anything but a buffer or typed-buffer store or
/// atomic the table knows (a scalar-memory, flat or global store, an instruction outside the
/// table, an indirect jump, code that does not decode).
pub(super) fn stores_past_views(program: &dilih_shader::NativeProgram) -> bool {
    use dilih_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf | Encoding::Mtbuf => name.is_none(),
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                name.is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
            }
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether everything a console program can store to buffers goes through views a list is told
/// of at every bind of it. Each buffer store or atomic has to go through
///
/// - a descriptor loaded from a fixed place in a table (no offset the program computes), at the
///   first descriptor of an entry of its used-resource list that is an unordered access view:
///   the entries `crate::draw::State::tables` goes through at every bind; a range of several
///   views names only its first, so a store past it does not count;
/// - or a descriptor built around a root view of unordered access, in a program whose user data
///   is not spilled.
///
/// A store through a view picked from the view heap, from a table at an offset the program
/// computes, per lane out of memory, or built around another address, a scalar, flat or global
/// store ([`stores_past_views`]), code that does not decode or that resource tracking does not
/// follow: no. A program that stores to no buffer: yes.
fn stores_in_bound_views(program: &dilih_shader::NativeProgram) -> bool {
    use dilih_shader::gfx10::Fields;
    use dilih_shader::native::{ResourceType, RootType};
    use dilih_shader::resource::{Role, Source};
    if !super::stores(program) {
        return true;
    }
    if stores_past_views(program) || dilih_shader::spill::is_spilled(program) {
        return false;
    }
    let Ok(p) = dilih_shader::spill::build(program) else {
        return false;
    };
    // (As `crate::picked`: the structure only where plain tracking needs it.)
    let plain = dilih_shader::resource::track(&p, &program.layout, program.stage, None);
    let res = plain.or_else(|_| {
        let st = dilih_shader::structure::structure(&p);
        dilih_shader::resource::track(&p, &program.layout, program.stage, st.as_ref().ok())
    });
    let Ok(res) = res else {
        return false;
    };
    let declared = |leaf: &Source| match leaf {
        Source::Loaded { load, first } => {
            let Some((_, a)) = res.scalar.iter().find(|(site, _)| site == load) else {
                return false;
            };
            let Some(rp) = program.layout.get(a.param) else {
                return false;
            };
            if rp.root != RootType::Table || a.dynamic.is_some() {
                return false;
            }
            // The descriptor (32 bytes each) and the first entry of the table that names it.
            let descriptor = (a.offset / 4 + u32::from(*first)) / 8;
            program
                .used
                .iter()
                .find(|u| u.root == RootType::Table && u.user_data == rp.user_data && u.table_offset_dwords / 8 == descriptor)
                .is_some_and(|u| u.kind == ResourceType::Uav)
        }
        Source::Built { address, .. } => program.layout.get(address.param).is_some_and(|rp| {
            rp.root == RootType::Descriptor
                && program
                    .used
                    .iter()
                    .find(|u| u.root == RootType::Descriptor && u.user_data == rp.user_data)
                    .is_some_and(|u| u.kind == ResourceType::Uav)
        }),
        _ => false,
    };
    // Every buffer store or atomic of the code, each with the descriptor tracking found for it
    // (one it did not find for does not count).
    p.blocks.iter().enumerate().all(|(b, block)| {
        block.insts.iter().enumerate().all(|(i, inst)| {
            let name = inst.name();
            let stores = matches!(inst.fields, Fields::Buffer { .. }) && (name.contains("store") || name.contains("atomic"));
            let mut found = res.descriptors.iter().filter(|d| d.site == (b, i) && d.role == Role::Resource).peekable();
            !stores || found.peek().is_some() && found.all(|d| d.source.leaves().into_iter().all(declared))
        })
    })
}

/// [`stores_in_bound_views`] of every program of a shader that can store to buffers; and the one
/// that does must be the program whose used-resource list the host binds by (`super::translate`:
/// the first of these stages). No for code that is not known.
fn bound_programs(all: &[dilih_shader::NativeProgram]) -> bool {
    use dilih_shader::HwStage;
    let first = all.iter().position(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs));
    !all.is_empty() && all.iter().enumerate().all(|(i, p)| !super::stores(p) || (Some(i) == first && stores_in_bound_views(p)))
}

/// What [`stores_bound`] knows of a shader ([`Translated::bound`]).
const BOUND_UNKNOWN: u8 = 0;
const BOUND_ASKED: u8 = 1;
const BOUND_YES: u8 = 2;
const BOUND_NO: u8 = 3;

/// Shaders looked at by [`stores_bound`] since the last frame-rate line: those whose stores all go
/// through views bound to them, and the others.
pub(crate) static BOUND_SAID: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether all that `shader` (translated as `t`) can store to buffers goes through views a list
/// is told of at every bind ([`bound_programs`]). The first time it is asked its programs are
/// looked at on a thread of its own (the recording threads do not wait for it); until that
/// answers, no.
pub(crate) fn stores_bound(shader: &Arc<Shader>, t: &Translated) -> bool {
    match t.bound.load(Relaxed) {
        BOUND_YES => true,
        BOUND_UNKNOWN => {
            if t.bound.compare_exchange(BOUND_UNKNOWN, BOUND_ASKED, Relaxed, Relaxed).is_ok() {
                ask_bound(shader.clone());
            }
            false
        }
        _ => false,
    }
}

fn ask_bound(shader: Arc<Shader>) {
    use std::sync::mpsc::{Sender, channel};
    static ASKS: OnceLock<Mutex<Sender<Arc<Shader>>>> = OnceLock::new();
    let asks = ASKS.get_or_init(|| {
        let (send, asks) = channel::<Arc<Shader>>();
        let _ = std::thread::Builder::new().name("dilih-bound".into()).spawn(move || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: this thread's own.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            for shader in asks {
                let yes = shader.programs().is_some_and(|all| bound_programs(&all));
                BOUND_SAID[usize::from(!yes)].fetch_add(1, Relaxed);
                if let Some(t) = shader.translated() {
                    t.bound.store(if yes { BOUND_YES } else { BOUND_NO }, Relaxed);
                }
            }
        });
        Mutex::new(send)
    });
    // (If the thread could not be made, the shader stays asked: no.)
    let _ = asks.lock().unwrap_or_else(|e| e.into_inner()).send(shader);
}

/// Which stores [`stores_in_bound_views`] takes as declared at a bind (from OP-lite's
/// `bound_tests`, after ProjectLeonida/mandy 120ffc2a).
#[cfg(test)]
mod tests {
    use dilih_shader::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};

    fn used(kind: ResourceType, root: RootType, at: u32) -> UsedResource {
        UsedResource { kind, root, table_offset_dwords: at, lower_bound: 0, stride: 4, dwords: 4, user_data: 4, slot: 1 }
    }

    /// A compute program: constants in s[0:3], the second parameter (`root`) from s4, `code` and
    /// an end.
    fn program(root: RootType, used: Vec<UsedResource>, code: &[u32]) -> NativeProgram {
        let param = |root, user_data, sgprs, slot| RootParam { root, table_offset_dwords: 0, sgprs, base_register: 0, user_data, slot };
        let words: Vec<u32> = code.iter().copied().chain([0xBF81_0000]).collect(); // s_endpgm
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 22,
            layout: vec![param(RootType::Constants, 0, 4, 0), param(root, 4, if root == RootType::Table { 1 } else { 2 }, 1)],
            used,
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    /// v[13:16] stored at 16 bytes a thread through the descriptor loaded from the table at byte
    /// `at` (with s0 added: `computed`).
    fn table_store(at: u32, computed: bool) -> Vec<u32> {
        let soffset = if computed { 0 } else { 0x7D << 25 };
        vec![
            0xBE85_0380, // s_mov_b32 s5, 0
            0xF408_0302,
            soffset | at, // s_load_dwordx4 s[12:15], s[4:5], at (+ s0)
            0x342A_0084, // v_lshlrev_b32 v21, 4, v0
            0xE078_1000,
            0x8003_0D15, // buffer_store_dwordx4 v[13:16], v21, s[12:15], 0 offen
        ]
    }

    /// The same through a descriptor built around the root view in s[4:5].
    const ROOT_STORE: [u32; 6] = [
        0xBE86_03C1, // s_mov_b32 s6, -1
        0xBE87_03FF,
        0x0002_7FAC, // s_mov_b32 s7, 0x27fac
        0x342A_0084, // v_lshlrev_b32 v21, 4, v0
        0xE078_1000,
        0x8001_0D15, // buffer_store_dwordx4 v[13:16], v21, s[4:7], 0 offen
    ];

    #[test]
    fn stores_through_bound_views_are_told_from_the_others() {
        use ResourceType::{Srv, Uav};
        use RootType::{Descriptor, Table};
        let yes = |p: NativeProgram| super::stores_in_bound_views(&p);
        // Descriptor 1 of the table, the first of an entry of unordered access: declared at every bind.
        assert!(yes(program(Table, vec![used(Srv, Table, 0), used(Uav, Table, 8)], &table_store(0x20, false))));
        // The same entry named as read only: the bind declares nothing for it.
        assert!(!yes(program(Table, vec![used(Srv, Table, 0), used(Srv, Table, 8)], &table_store(0x20, false))));
        // Descriptor 2, inside a range that names only its first (1): not gone through.
        assert!(!yes(program(Table, vec![used(Uav, Table, 8)], &table_store(0x40, false))));
        // At an offset the program computes: any of the table's.
        assert!(!yes(program(Table, vec![used(Uav, Table, 8)], &table_store(0x20, true))));
        // Through a root view of unordered access: declared to the end of its copy.
        assert!(yes(program(Descriptor, vec![used(Uav, Descriptor, 0)], &ROOT_STORE)));
        assert!(!yes(program(Descriptor, vec![used(Srv, Descriptor, 0)], &ROOT_STORE)));
        // A program that stores nothing.
        assert!(yes(program(Table, vec![used(Uav, Table, 8)], &[0x342A_0084])));
        // Code that does not decode.
        assert!(!yes(program(Table, vec![used(Uav, Table, 8)], &[0xFFFF_FFFF])));
        // Of a shader's programs, the one that stores must be the one the host binds by.
        let bound = program(Table, vec![used(Srv, Table, 0), used(Uav, Table, 8)], &table_store(0x20, false));
        assert!(super::bound_programs(std::slice::from_ref(&bound)));
        assert!(!super::bound_programs(&[]));
        let mut ps = bound.clone();
        ps.stage = HwStage::Ps;
        assert!(!super::bound_programs(&[bound.clone(), ps]), "a second storing program the host does not bind by");
    }
}
