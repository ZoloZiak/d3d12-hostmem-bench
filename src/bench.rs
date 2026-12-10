use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;

use crate::cli::{Cfg, Strat};
use crate::d3d::{transition, uav_barrier_all};
use crate::gpu::{Gpu, CHASE_GROUP, LAT_THREADS, SEQ_GROUPS, SEQ_THREADS};
use crate::mem::{TitleMem, BLOCK, NODE};
use crate::target::Target;
use crate::util::{median, ms, p90, Rng, MIB};
use crate::R;

#[derive(Default)]
pub(crate) struct Samples {
    pub(crate) cpu_write: Vec<f64>,
    pub(crate) cpu_sync: Vec<f64>,
    pub(crate) gpu_copy: Vec<f64>,
    pub(crate) seq: Vec<f64>,
    pub(crate) chase: Vec<f64>,
    pub(crate) lat: Vec<f64>,
    pub(crate) frame: Vec<f64>,
    pub(crate) bytes_synced: Vec<f64>,
}

pub(crate) struct Row {
    pub(crate) strat: Strat,
    pub(crate) dirty: f64,
    pub(crate) read_fraction: f64,
    pub(crate) cpu_write_ms: f64,
    pub(crate) cpu_sync_ms: f64,
    pub(crate) gpu_copy_ms: f64,
    pub(crate) seq_ms: f64,
    pub(crate) seq_gbs: f64,
    pub(crate) chase_ms: f64,
    pub(crate) chase_mloads: f64,
    pub(crate) frame_ms: f64,
    pub(crate) frame_p90_ms: f64,
    pub(crate) synced_mib: f64,
    pub(crate) extra_mib: f64,
    pub(crate) verified: bool,
    pub(crate) lat_ns: f64,
}

/// 16-byte words the seq pass reads: the first `read_fraction` of the block.
pub(crate) fn seq_words(size: usize, cfg: &Cfg) -> u32 {
    (((size as f64 * cfg.read_fraction) / 16.0).floor() as u32).max(1)
}

/// One strategy with its own CPU block, so all strategies can be measured frame by frame
/// in turn and a laptop's thermal drift falls on all of them alike.
pub(crate) struct Case {
    pub(crate) strat: Strat,
    pub(crate) mem: TitleMem,
    pub(crate) t: Target,
    pub(crate) order: Vec<usize>,
    pub(crate) s: Samples,
}

/// One frame of one strategy: the CPU dirties `k` blocks, the strategy syncs, the GPU reads.
pub(crate) fn frame(
    g: &mut Gpu,
    cfg: &Cfg,
    c: &mut Case,
    k: usize,
    rng: &mut Rng,
    scratch: &mut Vec<*mut c_void>,
    keep: bool,
) -> R<()> {
    let strat = c.strat;
    let mem = &c.mem;
    let t = &c.t;
    let size = mem.size;
    let nblocks = size / BLOCK;
    let nodes = (size / NODE) as u32;
    let read_va = unsafe { t.read.GetGPUVirtualAddress() };
    let out_va = unsafe { g.out.GetGPUVirtualAddress() };

    for i in 0..k {
        let j = i + rng.below(nblocks - i);
        c.order.swap(i, j);
    }
    let t0 = Instant::now();
    mem.dirty_blocks(&c.order[..k]);
    let cpu_write = ms(t0);

    let t1 = Instant::now();
    let runs = if strat.write_watched() {
        mem.dirty_runs(scratch)
    } else {
        Vec::new()
    };
    let mut synced = 0usize;
    unsafe {
        match strat {
            Strat::FullCopy => {
                std::ptr::copy_nonoverlapping(mem.ptr, t.dst, size);
                synced = size;
            }
            Strat::MirrorRam | Strat::Rebar | Strat::VramCopy => {
                for &(o, l) in &runs {
                    std::ptr::copy_nonoverlapping(mem.ptr.add(o), t.dst.add(o), l);
                    synced += l;
                }
            }
            Strat::InPlace => {}
        }
    }
    let cpu_sync = ms(t1);

    let t2 = Instant::now();
    g.begin()?;
    unsafe {
        let l = &g.list;
        l.ResourceBarrier(&[transition(
            &g.out,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        l.EndQuery(&g.qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
        if strat == Strat::VramCopy {
            let up = t.upload.as_ref().unwrap();
            l.ResourceBarrier(&[transition(
                &t.read,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            for &(o, len) in &runs {
                l.CopyBufferRegion(&t.read, o as u64, up, o as u64, len as u64);
            }
            l.ResourceBarrier(&[transition(
                &t.read,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
        }
        l.EndQuery(&g.qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
        l.SetComputeRootSignature(&g.root);
        l.SetComputeRootShaderResourceView(1, read_va);
        l.SetComputeRootUnorderedAccessView(2, out_va);
        let seqc: [u32; 4] = [seq_words(size, cfg), SEQ_THREADS, 0, 0];
        l.SetPipelineState(&g.pso_seq);
        l.SetComputeRoot32BitConstants(0, 4, seqc.as_ptr() as *const c_void, 0);
        l.Dispatch(SEQ_GROUPS, 1, 1);
        l.ResourceBarrier(&[uav_barrier_all()]);
        l.EndQuery(&g.qheap, D3D12_QUERY_TYPE_TIMESTAMP, 2);
        let chc: [u32; 4] = [nodes, cfg.chase_steps, SEQ_THREADS * 4, 0];
        l.SetPipelineState(&g.pso_chase);
        l.SetComputeRoot32BitConstants(0, 4, chc.as_ptr() as *const c_void, 0);
        l.Dispatch(g.chase_threads / CHASE_GROUP, 1, 1);
        l.ResourceBarrier(&[uav_barrier_all()]);
        l.EndQuery(&g.qheap, D3D12_QUERY_TYPE_TIMESTAMP, 3);
        let latc: [u32; 4] = [nodes, cfg.lat_steps, (SEQ_THREADS + g.chase_threads) * 4, 0];
        l.SetComputeRoot32BitConstants(0, 4, latc.as_ptr() as *const c_void, 0);
        l.Dispatch(LAT_THREADS / CHASE_GROUP, 1, 1);
        l.ResourceBarrier(&[uav_barrier_all()]);
        l.EndQuery(&g.qheap, D3D12_QUERY_TYPE_TIMESTAMP, 4);
        if strat == Strat::VramCopy {
            l.ResourceBarrier(&[transition(
                &t.read,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        l.ResourceBarrier(&[transition(
            &g.out,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        l.CopyBufferRegion(
            &g.out_rb,
            0,
            &g.out,
            SEQ_THREADS as u64 * 4,
            (g.chase_threads + LAT_THREADS) as u64 * 4,
        );
        l.ResourceBarrier(&[transition(
            &g.out,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
        l.ResolveQueryData(&g.qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 5, &g.ts_rb, 0);
    }
    g.submit_and_wait()?;
    let gpu_wall = ms(t2);

    if keep {
        let ts = unsafe { std::slice::from_raw_parts(g.ts_ptr, 5) };
        let d = |a: usize, b: usize| (ts[b].wrapping_sub(ts[a])) as f64 * 1000.0 / g.freq;
        c.s.cpu_write.push(cpu_write);
        c.s.cpu_sync.push(cpu_sync);
        c.s.gpu_copy.push(d(0, 1));
        c.s.seq.push(d(1, 2));
        c.s.chase.push(d(2, 3));
        c.s.lat.push(d(3, 4));
        c.s.frame.push(cpu_sync + gpu_wall);
        c.s.bytes_synced.push(synced as f64);
    }
    Ok(())
}

/// The chase result of the strategy's last frame, against the CPU's own walk of the chain.
pub(crate) fn verify(g: &Gpu, cfg: &Cfg, nodes: u32, next: &[u32]) -> bool {
    let ct = g.chase_threads as usize;
    let out = unsafe { std::slice::from_raw_parts(g.out_rb_ptr, ct + LAT_THREADS as usize) };
    let walk = |tid: u32, steps: u32| {
        let mut n = tid.wrapping_mul(2_654_435_761u32) % nodes;
        for _ in 0..steps {
            n = next[n as usize];
        }
        n
    };
    let chase_ok = [0u32, 1, 7, g.chase_threads / 2, g.chase_threads - 1]
        .iter()
        .all(|&tid| out[tid as usize] == walk(tid, cfg.chase_steps));
    let lat_ok = [0u32, LAT_THREADS - 1]
        .iter()
        .all(|&tid| out[ct + tid as usize] == walk(tid, cfg.lat_steps));
    chase_ok && lat_ok
}

pub(crate) fn summarize(c: &mut Case, cfg: &Cfg, g: &Gpu, dirty: f64, verified: bool) -> Row {
    let size = c.mem.size;
    let s = &mut c.s;
    let seq_ms = median(&mut s.seq);
    let chase_ms = median(&mut s.chase);
    let lat_ms = median(&mut s.lat);
    Row {
        strat: c.strat,
        dirty,
        read_fraction: cfg.read_fraction,
        cpu_write_ms: median(&mut s.cpu_write),
        cpu_sync_ms: median(&mut s.cpu_sync),
        gpu_copy_ms: median(&mut s.gpu_copy),
        seq_ms,
        seq_gbs: seq_words(size, cfg) as f64 * 16.0 / (seq_ms / 1000.0) / 1e9,
        chase_ms,
        chase_mloads: (g.chase_threads as f64 * cfg.chase_steps as f64) / (chase_ms / 1000.0) / 1e6,
        frame_ms: median(&mut s.frame.clone()),
        frame_p90_ms: p90(&mut s.frame),
        synced_mib: median(&mut s.bytes_synced) / MIB,
        extra_mib: c.t.extra_mib,
        verified,
        lat_ns: lat_ms * 1e6 / cfg.lat_steps as f64,
    }
}
