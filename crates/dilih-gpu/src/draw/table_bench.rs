//! What [`State::tables`] costs on SYNTHETIC draws: made-up tables over
//! memory of the test's own, on the real device. Its shape follows the counts
//! of a game run (AO65, per call: 5.6 entries of tables used in place, half a
//! table of the list's own gone through again, 0.9 new ones of 5 slots, one of
//! them a constant buffer), not the game's data or access pattern. It compares
//! two builds or two settings of switches with one another; its figures are
//! not the game's.
//!
//! By hand, with the switches of the launcher set in the environment:
//! `cargo test --release -p dilih-gpu --lib table_bench -- --ignored --nocapture --test-threads=1`

use super::*;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

/// Tables by draw: 3,200 draws of 100 a list.
const LISTS: usize = 32;
const DRAWS: usize = 100;
/// Slots of a draw's own table (a constant buffer, a buffer of the draw's
/// own, six shared textures), and of a table used in place.
const OWN: usize = 8;
const SHARED: usize = 6;
const THREADS: usize = 4;

/// Memory of the test's own that stays.
pub(super) fn memory(bytes: usize) -> u64 {
    // SAFETY: a plain allocation.
    let at = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    assert!(!at.is_null());
    at as u64
}

pub(super) fn used(kind: ResourceType, slot: u8, descriptor: usize) -> UsedResource {
    UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: descriptor as u32 * 8,
        lower_bound: 0,
        stride: 0,
        dwords: 8,
        user_data: 0,
        slot,
    }
}

/// A structured buffer view of `len` bytes at `address`.
pub(super) fn buffer(address: u64, len: u32) -> View {
    let resource = [1, 0, 0, 0, len, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
    let mut desc = [0u32; 16];
    desc[..10].copy_from_slice(&[0, 1, 5768, 0, 0, 0, len / 16, 16, 0, 0]);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    View::Placed(false, resource, desc)
}

/// A title heap with `THREADS * LISTS * DRAWS` draws' tables, and `SHARED`
/// tables in place of every list.
struct Scene {
    heap: This,
    start: u64,
    vertex: TablePlan,
    pixel: TablePlan,
}

impl Scene {
    fn new() -> Option<Scene> {
        crate::host::host()?;
        let draws = THREADS * LISTS * DRAWS;
        let in_place = THREADS * LISTS * SHARED * 8;
        let (heap, start) = crate::descriptor::view_heap_in_test((draws * OWN + in_place) as u32);
        // 48 BC7 textures of 64x64 placed in memory.
        let shape = [3u32, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0];
        let texels = memory(48 << 16);
        let textures: Vec<View> = (0..48u64)
            .map(|i| {
                let texture = crate::resource::texture_at(texels + (i << 16), &shape).unwrap();
                View::Shader(texture as usize, Some([98, 4, 5768, 0, 0, 1, 0, 0, 0, 0]))
            })
            .collect();
        let constants = memory(draws * 256);
        let buffers = memory(draws * 256 + (1 << 20));
        let at = |i: usize| start + i as u64 * 32;
        for d in 0..draws {
            crate::descriptor::record(at(d * OWN), View::Constant(constants + d as u64 * 256 + 16, 192));
            crate::descriptor::record(at(d * OWN + 1), buffer(buffers + d as u64 * 256, 256));
            for k in 2..OWN {
                crate::descriptor::record(at(d * OWN + k), textures[(d / 4 * 5 + k) % 48].clone());
            }
        }
        for t in 0..in_place / 8 {
            for k in 0..8 {
                let view = if k < 5 { textures[(t + k) % 48].clone() } else { buffer(buffers + ((t % 64 * 8 + k) as u64) * 256, 256) };
                crate::descriptor::record(at(draws * OWN + t * 8 + k), view);
            }
        }
        let srv = ResourceType::Srv;
        let own = |slot: u8, from: usize, to: usize| {
            std::iter::once(used(ResourceType::Cbv, slot, 0)).chain((from..to).map(move |k| used(ResourceType::Srv, slot, k)))
        };
        let vertex: Vec<UsedResource> = own(1, 1, 4).chain((0..3).map(|k| used(srv, 0, 5 + k))).collect();
        let pixel: Vec<UsedResource> = own(1, 1, 6).chain((0..8).map(|k| used(srv, 0, k))).collect();
        Some(Scene { heap, start, vertex: TablePlan::new(&vertex, &[], Some(&[])), pixel: TablePlan::new(&pixel, &[], Some(&[])) })
    }

    /// Records thread `thread`'s lists: nanoseconds in `tables`, calls.
    fn record(&self, thread: usize) -> (u64, u64) {
        let (mut ns, mut calls) = (0, 0);
        for l in 0..LISTS {
            let list = crate::host::host().unwrap().new_list().unwrap();
            let mut state = State::default();
            state.set_heaps(&[self.heap]);
            let first = (thread * LISTS + l) * DRAWS;
            let began = std::time::Instant::now();
            for d in 0..DRAWS {
                let shared = THREADS * LISTS * DRAWS * OWN + ((thread * LISTS + l) * SHARED + d / 10 % SHARED) * 8;
                state.set_table(false, 0, self.start + shared as u64 * 32);
                state.set_table(false, 1, self.start + ((first + d) * OWN) as u64 * 32);
                for plan in [&self.vertex, &self.pixel] {
                    let made = state.tables(&list, plan, false);
                    assert!(made.iter().all(|m| m.1 != u32::MAX));
                    calls += 1;
                }
            }
            ns += began.elapsed().as_nanos() as u64;
            state.tables_done();
            list.close();
        }
        (ns, calls)
    }
}

#[test]
#[ignore = "a synthetic bench, by hand"]
fn synthetic_draws() {
    let Some(scene) = Scene::new() else { return };
    let scene = &scene;
    struct Shared<'a>(&'a Scene);
    // SAFETY: the plans and the heap are only read while the threads run.
    unsafe impl Sync for Shared<'_> {}
    let shared = &Shared(scene);
    // (The first round makes the host copies: not counted.)
    scene.record(0);
    for threads in [1, THREADS] {
        let mut rounds: Vec<f64> = (0..9)
            .map(|_| {
                let sums: Vec<(u64, u64)> = std::thread::scope(|s| {
                    let running: Vec<_> = (0..threads).map(|t| s.spawn(move || {
                        let shared = shared;
                        shared.0.record(t)
                    })).collect();
                    running.into_iter().map(|r| r.join().unwrap()).collect()
                });
                sums.iter().map(|s| s.0).sum::<u64>() as f64 / sums.iter().map(|s| s.1).sum::<u64>() as f64
            })
            .collect();
        rounds.sort_by(f64::total_cmp);
        println!(
            "SYNTHETIC tables, {threads} thread(s): median {:.0} ns a call, least {:.0}, most {:.0} (9 rounds)",
            rounds[4], rounds[0], rounds[8]
        );
    }
}

/// The parts: a view found in the list's views and copied, one made there,
/// a constant buffer's.
#[test]
#[ignore = "a synthetic bench, by hand"]
fn synthetic_slots() {
    let Some(scene) = Scene::new() else { return };
    let heap = crate::descriptor::heap(scene.heap);
    let host = heap.host().unwrap();
    let first = host.dynamic(1024).unwrap();
    let words = |i: usize| crate::descriptor::record_at(scene.start + i as u64 * 32).unwrap();
    let hold = crate::descriptor::host::list_hold();
    let mut batch = crate::descriptor::host::CopyBatch::default();
    batch.now = true;
    let mut recording = 1 << 40;
    let mut rounds = [const { Vec::new() }; 3];
    for _ in 0..40 {
        recording += 1;
        // 1,000 buffer views new to the list, then 100 textures' 20 times.
        let mut make = |from: &mut dyn Iterator<Item = usize>, n: usize| {
            let at: Vec<[u32; 3]> = from.map(words).collect();
            let began = std::time::Instant::now();
            for (k, &w) in at.iter().cycle().take(n).enumerate() {
                let index = first + (k as u32 & 1023);
                let made = if hold { host.make_listed_batched(recording, w, index, &mut batch) } else { host.make_listed(recording, w, index) };
                assert!(made.is_some());
            }
            batch.keep.clear();
            began.elapsed().as_nanos() as f64 / n as f64
        };
        rounds[0].push(make(&mut (0..1000).map(|d| d * OWN + 1), 1000));
        make(&mut (0..100).map(|d| d * OWN + 2), 100);
        rounds[1].push(make(&mut (0..100).map(|d| d * OWN + 2), 2000));
        let began = std::time::Instant::now();
        for d in 0..1000 {
            let made = if hold { host.make_listed_batched(recording, words(d * OWN), first, &mut batch) } else { host.make_listed(recording, words(d * OWN), first) };
            assert!(made.is_none());
        }
        rounds[2].push(began.elapsed().as_nanos() as f64 / 1000.0);
    }
    for (what, r) in ["a buffer view new to the list", "a texture view the list has", "a constant buffer asked for in the list's views"].iter().zip(&mut rounds) {
        r.sort_by(f64::total_cmp);
        println!("SYNTHETIC slots, {what}: median {:.0} ns, least {:.0}", r[20], r[0]);
    }
    host.release(first, 1024);
}

/// The list-translation switches (`crate::listcpu`) on SYNTHETIC draws: each
/// alone and all together against none, rounds alternating, 1 and 4 threads.
/// `cargo test --release -p dilih-gpu --lib list_cpu_switches -- --ignored --nocapture --test-threads=1`
#[test]
#[ignore = "a synthetic bench, by hand"]
fn list_cpu_switches() {
    const SWITCHES: [&str; 5] = ["DILIH_KEEP_LEAN", "DILIH_PLACED_CACHE", "DILIH_VIEW_CACHE", "DILIH_HOSTED_LEAN", "DILIH_FOUND_LOOSE"];
    let Some(scene) = Scene::new() else { return };
    let scene = &scene;
    struct Shared<'a>(&'a Scene);
    // SAFETY: the plans and the heap are only read while the threads run.
    unsafe impl Sync for Shared<'_> {}
    let shared = &Shared(scene);
    let set = |on: &[&str]| {
        for name in SWITCHES {
            crate::live::set_for_test(name, Some(if on.contains(&name) { "1" } else { "0" }));
        }
    };
    let run = |threads: usize| -> f64 {
        let sums: Vec<(u64, u64)> = std::thread::scope(|s| {
            let running: Vec<_> = (0..threads).map(|t| s.spawn(move || {
                let shared = shared;
                shared.0.record(t)
            })).collect();
            running.into_iter().map(|r| r.join().unwrap()).collect()
        });
        sums.iter().map(|s| s.0).sum::<u64>() as f64 / sums.iter().map(|s| s.1).sum::<u64>() as f64
    };
    let mut settings: Vec<(String, Vec<&str>)> = vec![("none".into(), vec![])];
    settings.extend(SWITCHES.iter().map(|&n| (n.trim_start_matches("DILIH_").to_string(), vec![n])));
    settings.push(("all five".into(), SWITCHES.to_vec()));
    // (The first rounds make the host copies and fill the threads' tables: not counted.)
    set(&SWITCHES);
    scene.record(0);
    run(THREADS);
    for threads in [1, THREADS] {
        let mut ns: Vec<Vec<f64>> = vec![Vec::new(); settings.len()];
        for round in 0..9 {
            let order: Vec<usize> = if round % 2 == 0 { (0..settings.len()).collect() } else { (0..settings.len()).rev().collect() };
            for k in order {
                set(&settings[k].1);
                ns[k].push(run(threads));
            }
        }
        for ((name, _), r) in settings.iter().zip(&mut ns) {
            r.sort_by(f64::total_cmp);
            println!("SYNTHETIC list cpu, {threads} thread(s), {name}: median {:.0} ns a call, least {:.0}, most {:.0} (9 rounds)", r[4], r[0], r[8]);
        }
    }
    set(&[]);
}
