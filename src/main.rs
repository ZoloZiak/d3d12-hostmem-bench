//! d3d12-hostmem-bench
//!
//! A CPU owns a block of memory ("title memory": allocated with VirtualAlloc, written by
//! CPU code every frame). A D3D12 GPU has to read it. This program measures, per frame,
//! what each way of getting those bytes to the GPU costs:
//!
//! - `full_copy`  : memcpy the whole block into a CPU-cached system-memory buffer every frame
//! - `mirror_ram` : write watching finds the dirty pages; only those are copied into a
//!   system-memory mirror (custom heap, write-back, L0). The GPU reads the mirror.
//! - `vram_copy`  : dirty pages are copied into an upload buffer and then by the GPU into a
//!   DEFAULT (device-local) buffer. The GPU reads VRAM.
//! - `rebar`      : dirty pages are copied by the CPU straight into a GPU_UPLOAD
//!   (resizable BAR, CPU-visible VRAM) buffer. The GPU reads VRAM.
//! - `inplace`    : the block itself is opened as a D3D12 heap with
//!   `ID3D12Device3::OpenExistingHeapFromAddress`. No copy at all; the GPU reads
//!   the CPU's pages where they are.
//!
//! The GPU side runs two compute passes per frame over the buffer it was given:
//! a streaming read of every byte (`seq`) and dependent random reads that follow a
//! pointer chain through 64-byte nodes (`chase`), which is how shaders that walk
//! descriptor records or linked structures behave.
//!

mod bench;
mod cli;
mod d3d;
mod gpu;
mod mem;
mod probe;
mod report;
mod sysinfo;
mod target;
mod util;

use std::ffi::c_void;
use std::fmt::Write as _;
use std::io::Write as _;

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIAdapter1, IDXGIFactory4, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
};

use crate::bench::{frame, summarize, verify, Case, Row, Samples};
use crate::cli::{parse_args, Strat};
use crate::gpu::Gpu;
use crate::mem::{TitleMem, BLOCK, NODE};
use crate::probe::probe;
use crate::sysinfo::{machine_lines, pcie_link, Link};
use crate::target::make_target;
use crate::util::{median, Rng, MIB};

type R<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct AdapterInfo {
    index: u32,
    adapter: IDXGIAdapter1,
    name: String,
    software: bool,
    vram_mib: f64,
    vendor_id: u32,
    device_id: u32,
}

fn adapters() -> R<Vec<AdapterInfo>> {
    let f: IDXGIFactory4 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))? };
    let mut v = Vec::new();
    let mut i = 0;
    while let Ok(adapter) = unsafe { f.EnumAdapters1(i) } {
        let d = unsafe { adapter.GetDesc1()? };
        let name = String::from_utf16_lossy(&d.Description)
            .trim_end_matches('\0')
            .to_string();
        let software = d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
        v.push(AdapterInfo {
            index: i,
            adapter,
            name,
            software,
            vram_mib: d.DedicatedVideoMemory as f64 / MIB,
            vendor_id: d.VendorId,
            device_id: d.DeviceId,
        });
        i += 1;
    }
    Ok(v)
}

fn main() {
    match real_main() {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

/// Runs the benchmark; returns the process exit code (0, or 3 if any case failed verification).
fn real_main() -> R<i32> {
    let (cfg, list_only) = parse_args();
    let ads = adapters()?;
    for a in &ads {
        println!(
            "adapter {}: {}{} ({:.0} MiB dedicated)",
            a.index,
            a.name,
            if a.software { " [software]" } else { "" },
            a.vram_mib
        );
    }
    if list_only {
        return Ok(0);
    }
    let AdapterInfo {
        index: idx,
        adapter,
        name,
        vram_mib: vram,
        vendor_id,
        device_id,
        ..
    } = match cfg.adapter {
        Some(n) => ads.into_iter().find(|a| a.index == n).ok_or("no such adapter")?,
        None if cfg.warp => ads
            .into_iter()
            .find(|a| a.software)
            .ok_or("no software adapter")?,
        None => ads
            .into_iter()
            .find(|a| !a.software)
            .ok_or("no hardware adapter")?,
    };
    println!("\nusing adapter {idx}: {name}");

    let mut g = Gpu::new(&adapter, cfg.chase_threads)?;
    let mut info = String::new();
    let _ = writeln!(info, "adapter: {name} ({vram:.0} MiB dedicated)");
    let _ = writeln!(info, "version: {}", env!("CARGO_PKG_VERSION"));
    let fractions: Vec<String> = cfg
        .read_fractions
        .iter()
        .map(|f| format!("{:.0}%", f * 100.0))
        .collect();
    let _ = writeln!(
        info,
        "block size: {} MiB, GPU touches {} of it per frame, frames: {} (+{} warmup), chase: {} threads x {} steps (scaled with the share), lat: {} steps",
        cfg.size_mib,
        fractions.join(" / "),
        cfg.frames,
        cfg.warmup,
        cfg.chase_threads,
        cfg.chase_steps,
        cfg.lat_steps
    );
    info.push_str(&machine_lines(&adapter));
    let mut links: Vec<(&str, Link)> = Vec::new();
    match pcie_link(vendor_id, device_id) {
        Some(l) => {
            let _ = writeln!(
                info,
                "pcie link at start: {} (card maximum {})",
                l.current(),
                l.maximum()
            );
            links.push(("at start", l));
        }
        None => {
            let _ = writeln!(info, "pcie link: not exposed by Windows for this adapter");
        }
    }
    probe(&mut g, &mut info);
    print!("{info}");

    let size = cfg.size_mib << 20;
    let nodes = size / NODE;
    // One random cycle through all nodes (Sattolo).
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut perm: Vec<u32> = (0..nodes as u32).collect();
    for i in (1..nodes).rev() {
        let j = rng.below(i);
        perm.swap(i, j);
    }
    let mut next = vec![0u32; nodes];
    for i in 0..nodes {
        next[perm[i] as usize] = perm[(i + 1) % nodes];
    }
    drop(perm);
    let mut scratch: Vec<*mut c_void> = vec![std::ptr::null_mut(); size / 4096];

    // Every strategy gets its own CPU block and target up front.
    let mut cases: Vec<Case> = Vec::new();
    for &strat in &cfg.strats {
        let mem = TitleMem::new(size, strat.write_watched())?;
        mem.fill(&next);
        match make_target(&mut g, strat, &mem) {
            Ok(t) => cases.push(Case {
                strat,
                mem,
                t,
                order: (0..size / BLOCK).collect(),
                s: Samples::default(),
            }),
            Err(e) => {
                println!("{:<11} skipped: {e}", strat.name());
                let _ = writeln!(info, "{} skipped: {e}", strat.name());
            }
        }
    }
    let total_mib: f64 = cases.iter().map(|c| c.t.extra_mib + cfg.size_mib as f64).sum();
    println!("memory held by the cases: {total_mib:.0} MiB; strategies alternate frame by frame\n");

    // Let the GPU clocks and the PCIe link leave their idle states before anything is timed:
    // many cards sit at PCIe 1.1 speed until they are given work.
    if !cases.is_empty() {
        println!("warming up the GPU and the PCIe link for a few seconds ...");
        let t0 = std::time::Instant::now();
        let mut f = 0usize;
        while t0.elapsed().as_secs_f64() < 3.0 {
            let n = cases.len();
            frame(&mut g, &cfg, &mut cases[f % n], 0, &mut rng, &mut scratch, false)?;
            f += 1;
        }
        if let Some(l) = pcie_link(vendor_id, device_id) {
            println!(
                "pcie link after warm-up: {} (card maximum {})\n",
                l.current(),
                l.maximum()
            );
            links.push(("after warm-up", l));
        }
    }

    let mut rows: Vec<Row> = Vec::new();
    let nodes32 = nodes as u32;
    for &rf in &cfg.read_fractions {
        let mut cf = cfg.clone();
        cf.read_fraction = rf;
        cf.chase_steps = ((cfg.chase_steps as f64 * rf).round() as u32).max(4);
        let cfg = &cf;
        println!("=== GPU touches {:.0}% of the block per frame ===\n", rf * 100.0);
        for &d in &cfg.dirty {
            let k = (((size / BLOCK) as f64) * d).round() as usize;
            for c in cases.iter_mut() {
                c.mem.reset_watch();
                c.s = Samples::default();
            }
            let n = cases.len();
            let mut ok = vec![true; n];
            for f in 0..cfg.warmup + cfg.frames {
                for i in 0..n {
                    let idx = (f + i) % n; // rotate who goes first
                    frame(
                        &mut g,
                        cfg,
                        &mut cases[idx],
                        k,
                        &mut rng,
                        &mut scratch,
                        f >= cfg.warmup,
                    )?;
                    if f + 1 == cfg.warmup + cfg.frames {
                        ok[idx] = verify(&g, cfg, nodes32, &next);
                    }
                }
            }
            for (i, c) in cases.iter_mut().enumerate() {
                let r = summarize(c, cfg, &g, d, ok[i]);
                report::console_line(&r);
                rows.push(r);
            }
            println!();
            let _ = std::io::stdout().flush();
        }
        if let Some(l) = pcie_link(vendor_id, device_id) {
            links.push(("during run", l));
        }
    }
    drop(cases);

    let mut post = String::new();
    if !links.is_empty() {
        let parts: Vec<String> = links
            .iter()
            .map(|(w, l)| format!("{w}: {}", l.current()))
            .collect();
        let _ = writeln!(post, "pcie link samples: {}", parts.join(", "));
        let min = links
            .iter()
            .map(|(_, l)| *l)
            .min_by(|a, b| a.rank().total_cmp(&b.rank()))
            .unwrap();
        if min.rank() + 0.01 < min.max_speed_rank() {
            let _ = writeln!(
                post,
                "WARNING: the PCIe link was seen at {} but the card can do {}. Reads of system memory are limited by the link in this run; rerun with the link at full speed (GPU-Z render test, Windows power plan High performance) before drawing conclusions.",
                min.current(),
                min.maximum()
            );
        }
    }
    let med = |pred: &dyn Fn(&Row) -> bool| {
        let mut v: Vec<f64> = rows
            .iter()
            .filter(|r| pred(r) && r.read_fraction >= 0.999)
            .map(|r| r.seq_gbs)
            .collect();
        if v.is_empty() {
            f64::NAN
        } else {
            median(&mut v)
        }
    };
    let host = med(&|r| matches!(r.strat, Strat::FullCopy | Strat::MirrorRam | Strat::InPlace));
    let vram = med(&|r| matches!(r.strat, Strat::VramCopy | Strat::Rebar));
    if host.is_finite() && vram.is_finite() {
        let _ = writeln!(
            post,
            "sequential read at 100%: system memory {host:.1} GB/s, VRAM {vram:.1} GB/s"
        );
        if host < 6.0 && vram > host * 5.0 {
            let _ = writeln!(
                post,
                "WARNING: system memory is read at only {host:.1} GB/s, which is what a PCIe 1.1 x16 or 2.0 x8 link gives. The link was probably throttled; check it with GPU-Z while the benchmark runs."
            );
        }
    }
    print!("{post}");
    info.push_str(&post);

    let base = report::write_results(&cfg.out_dir, &name, &info, &rows)?;
    println!("\nwrote {base}.csv and {base}.md");

    let failed = rows.iter().filter(|r| !r.verified).count();
    if failed > 0 {
        eprintln!("verification failed for {failed} case(s)");
        return Ok(3);
    }
    Ok(0)
}
