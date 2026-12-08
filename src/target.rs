use std::ffi::c_void;

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

use crate::cli::Strat;
use crate::d3d::{buffer_desc, committed, heap_sysmem_wb, heap_type, map, transition};
use crate::gpu::Gpu;
use crate::mem::TitleMem;
use crate::util::MIB;
use crate::R;

pub(crate) struct Target {
    /// The buffer the shaders read.
    pub(crate) read: ID3D12Resource,
    /// CPU pointer the sync step copies into (mirror, ReBAR buffer or upload buffer).
    pub(crate) dst: *mut u8,
    /// For vram_copy: upload buffer (= dst) and the device-local buffer.
    pub(crate) upload: Option<ID3D12Resource>,
    /// Kept alive for inplace.
    pub(crate) _heap: Option<ID3D12Heap>,
    pub(crate) _keep: Vec<ID3D12Resource>,
    pub(crate) extra_mib: f64,
}

pub(crate) fn make_target(g: &mut Gpu, strat: Strat, mem: &TitleMem) -> R<Target> {
    let size = mem.size as u64;
    unsafe {
        match strat {
            Strat::FullCopy | Strat::MirrorRam => {
                let r = committed(
                    &g.dev,
                    &heap_sysmem_wb(),
                    size,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COMMON,
                )?;
                let p = map(&r)?;
                std::ptr::copy_nonoverlapping(mem.ptr, p, mem.size);
                Ok(Target {
                    read: r,
                    dst: p,
                    upload: None,
                    _heap: None,
                    _keep: vec![],
                    extra_mib: size as f64 / MIB,
                })
            }
            Strat::Rebar => {
                let props = heap_type(D3D12_HEAP_TYPE_GPU_UPLOAD);
                let r = committed(
                    &g.dev,
                    &props,
                    size,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COMMON,
                )
                .or_else(|_| {
                    committed(
                        &g.dev,
                        &props,
                        size,
                        D3D12_RESOURCE_FLAG_NONE,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                    )
                })?;
                let p = map(&r)?;
                std::ptr::copy_nonoverlapping(mem.ptr, p, mem.size);
                Ok(Target {
                    read: r,
                    dst: p,
                    upload: None,
                    _heap: None,
                    _keep: vec![],
                    extra_mib: size as f64 / MIB,
                })
            }
            Strat::VramCopy => {
                let up = committed(
                    &g.dev,
                    &heap_type(D3D12_HEAP_TYPE_UPLOAD),
                    size,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                )?;
                let p = map(&up)?;
                std::ptr::copy_nonoverlapping(mem.ptr, p, mem.size);
                let def = committed(
                    &g.dev,
                    &heap_type(D3D12_HEAP_TYPE_DEFAULT),
                    size,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COMMON,
                )?;
                g.begin()?;
                g.list.ResourceBarrier(&[transition(
                    &def,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                g.list.CopyBufferRegion(&def, 0, &up, 0, size);
                g.list.ResourceBarrier(&[transition(
                    &def,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
                g.submit_and_wait()?;
                Ok(Target {
                    read: def,
                    dst: p,
                    upload: Some(up),
                    _heap: None,
                    _keep: vec![],
                    extra_mib: 2.0 * size as f64 / MIB,
                })
            }
            Strat::InPlace => {
                let dev3: ID3D12Device3 = g.dev.cast()?;
                let heap: ID3D12Heap = dev3.OpenExistingHeapFromAddress(mem.ptr as *const c_void)?;
                let hsize = heap.GetDesc().SizeInBytes;
                let mut r: Option<ID3D12Resource> = None;
                g.dev.CreatePlacedResource(
                    &heap,
                    0,
                    &buffer_desc(hsize.min(size), D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut r,
                )?;
                Ok(Target {
                    read: r.unwrap(),
                    dst: std::ptr::null_mut(),
                    upload: None,
                    _heap: Some(heap),
                    _keep: vec![],
                    extra_mib: 0.0,
                })
            }
        }
    }
}
