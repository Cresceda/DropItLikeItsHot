//! (Memory plan lead 2, a probe by hand) Whether the driver gives its memory back when a
//! pipeline is let go: compute pipelines of ours, made, let go and made again, with the
//! process's commit and working set read between. Ignored by default; run it with
//! `cargo test -p dilih-gpu --release --lib pso_probe -- --ignored --nocapture --test-threads=1`.
//! It needs no title files. `DILIH_PSO_PROBE_N` pipelines (default 300), each a different
//! program (a constant of its own) of some hundred instructions. (At 2000 with a loop of 256
//! the compiles alone took over 15 minutes.)

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

/// The process's commit and working set, MB.
fn memory() -> (f64, f64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: plain data, all zeros valid.
    let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: a plain query of our own process.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.PagefileUsage as f64 / 1048576.0, c.WorkingSetSize as f64 / 1048576.0)
}

/// Program `k`: a loop the compiler unrolls, its constants `k`'s own.
fn source(k: u32) -> String {
    format!(
        r#"#define RS "UAV(u0)"
RWByteAddressBuffer o : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {{
    float4 a = float4(id.x, id.y, {k}.0, 1.0);
    [unroll] for (int i = 0; i < 48; i++) {{
        a = a.yzwx * float4(1.0001, 0.9999, 1.0 + {k}e-7, 0.5) + sin(a.wxyz * {k}.0 + i);
    }}
    o.Store(id.x * 4, asuint(a.x + a.y + a.z + a.w));
}}"#
    )
}

fn compile(k: u32) -> Vec<u8> {
    let text = source(k);
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: the source and names outlive the call.
    unsafe {
        D3DCompile(text.as_ptr().cast(), text.len(), s!("probe"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, None)
            .expect("the probe compiles");
        let code = code.unwrap();
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()).to_vec()
    }
}

#[test]
#[ignore = "a probe of the driver, by hand"]
fn pso_probe() {
    let Some(host) = crate::host::host() else {
        eprintln!("no host GPU");
        return;
    };
    let device = &host.device;
    let n: u32 = std::env::var("DILIH_PSO_PROBE_N").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    let codes: Vec<Vec<u8>> = (0..n).map(compile).collect();
    // SAFETY: the root signature is inside each program; all are alike.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &codes[0]) }.expect("root signature");
    let make = |code: &[u8]| -> ID3D12PipelineState {
        // SAFETY: valid bytecode that outlives the call, the root signature its own.
        unsafe {
            device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .expect("pipeline")
        }
    };
    let say = |what: &str, base: (f64, f64)| {
        let (c, w) = memory();
        println!("PSO PROBE {what}: commit {c:.0} MB ({:+.0}), working set {w:.0} MB ({:+.0})", c - base.0, w - base.1);
        (c, w)
    };
    let base = say("before", (0.0, 0.0));
    let began = std::time::Instant::now();
    let mut psos: Vec<ID3D12PipelineState> = codes.iter().map(|c| make(c.as_slice())).collect();
    let ms = began.elapsed().as_secs_f64() * 1000.0 / f64::from(n);
    let made = say(&format!("{n} made ({ms:.2} ms each)"), base);
    println!("PSO PROBE per pipeline: commit {:.1} KB, working set {:.1} KB", (made.0 - base.0) * 1024.0 / f64::from(n), (made.1 - base.1) * 1024.0 / f64::from(n));
    psos.truncate(psos.len() / 2);
    say("half let go", base);
    psos.clear();
    std::thread::sleep(std::time::Duration::from_secs(2));
    say("all let go (2 s later)", base);
    let began = std::time::Instant::now();
    psos = codes.iter().map(|c| make(c.as_slice())).collect();
    let ms = began.elapsed().as_secs_f64() * 1000.0 / f64::from(n);
    say(&format!("all made again ({ms:.2} ms each: the driver's cache)"), base);
    drop(psos);
    say("all let go again", base);
}
