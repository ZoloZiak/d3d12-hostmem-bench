use std::ffi::c_void;
use std::fmt::Write as _;
use std::time::Instant;

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, MapViewOfFile3, UnmapViewOfFile, VirtualAlloc, VirtualAlloc2,
    VirtualFree, VirtualProtect, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MEM_COMMIT, MEM_DECOMMIT,
    MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS,
    PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE, VIRTUAL_ALLOCATION_TYPE,
};

use crate::d3d::{buffer_desc, committed, heap_type, map};
use crate::gpu::Gpu;
use crate::mem::BLOCK;
use crate::util::{ms, process_mem};

const MEM_WRITE_WATCH: VIRTUAL_ALLOCATION_TYPE = VIRTUAL_ALLOCATION_TYPE(0x0020_0000);
const PROBE_SIZE: usize = 64 << 20;
const PAT: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Plain,
    Watched,
    Section,
    Placeholder,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Plain => "plain",
            Kind::Watched => "write-watched",
            Kind::Section => "section view",
            Kind::Placeholder => "placeholder view",
        }
    }
    fn is_view(self) -> bool {
        matches!(self, Kind::Section | Kind::Placeholder)
    }
}

/// One probed CPU allocation of any kind, with whatever handle backs it.
struct ProbeMem {
    kind: Kind,
    ptr: *mut u8,
    section: HANDLE,
}

fn err_text(e: &windows::core::Error) -> String {
    let m = e.message();
    if m.is_empty() {
        format!("{:#x}", e.code().0)
    } else {
        m
    }
}

fn status<T>(r: &windows::core::Result<T>) -> String {
    match r {
        Ok(_) => "ok".to_string(),
        Err(e) => format!("FAILED ({})", err_text(e)),
    }
}

impl ProbeMem {
    fn alloc(kind: Kind, size: usize) -> Result<ProbeMem, String> {
        unsafe {
            if !kind.is_view() {
                let mut t = MEM_COMMIT | MEM_RESERVE;
                if kind == Kind::Watched {
                    t |= MEM_WRITE_WATCH;
                }
                let p = VirtualAlloc(None, size, t, PAGE_READWRITE) as *mut u8;
                if p.is_null() {
                    return Err("VirtualAlloc failed".into());
                }
                return Ok(ProbeMem {
                    kind,
                    ptr: p,
                    section: HANDLE::default(),
                });
            }
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                (size as u64 >> 32) as u32,
                size as u32,
                PCWSTR::null(),
            )
            .map_err(|e| format!("CreateFileMappingW failed: {}", err_text(&e)))?;
            let ptr = if kind == Kind::Section {
                MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, size).Value as *mut u8
            } else {
                let ph = VirtualAlloc2(
                    None,
                    None,
                    size,
                    MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                    PAGE_NOACCESS.0,
                    None,
                );
                if ph.is_null() {
                    let _ = CloseHandle(section);
                    return Err("VirtualAlloc2 (placeholder) failed".into());
                }
                let v = MapViewOfFile3(
                    section,
                    None,
                    Some(ph as *const c_void),
                    0,
                    size,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE.0,
                    None,
                );
                if v.Value.is_null() {
                    let _ = VirtualFree(ph, 0, MEM_RELEASE);
                }
                v.Value as *mut u8
            };
            if ptr.is_null() {
                let _ = CloseHandle(section);
                let what = if kind == Kind::Section {
                    "MapViewOfFile"
                } else {
                    "MapViewOfFile3 (MEM_REPLACE_PLACEHOLDER)"
                };
                return Err(format!("{what} failed"));
            }
            Ok(ProbeMem { kind, ptr, section })
        }
    }

    /// Releases everything and describes how that went.
    fn finish(self) -> String {
        unsafe {
            if !self.kind.is_view() {
                let r = VirtualFree(self.ptr as *mut c_void, 0, MEM_RELEASE);
                return format!("VirtualFree(MEM_RELEASE) {}", status(&r));
            }
            let unmapped = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr as *mut c_void,
            });
            let mut s = format!("UnmapViewOfFile {}", status(&unmapped));
            if self.kind == Kind::Placeholder && unmapped.is_ok() {
                s += &match VirtualFree(self.ptr as *mut c_void, 0, MEM_RELEASE) {
                    Ok(()) => ", placeholder remainder VirtualFree(MEM_RELEASE) ok".to_string(),
                    Err(e) => format!(", no placeholder remainder (VirtualFree: {})", err_text(&e)),
                };
            }
            let _ = CloseHandle(self.section);
            s
        }
    }
}

fn pattern(seed: usize, i: usize) -> u8 {
    (i.wrapping_mul(31).wrapping_add(seed) & 0xff) as u8
}

fn verdict(r: Result<(), String>) -> String {
    match r {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("FAILED ({e})"),
    }
}

/// Puts a buffer on the opened heap and checks both directions of coherence.
/// `base` is the CPU address of the heap's first byte.
fn placed_checks(g: &mut Gpu, heap: &ID3D12Heap, base: *mut u8) -> String {
    let width = unsafe { heap.GetDesc().SizeInBytes };
    let mut buf: Option<ID3D12Resource> = None;
    let r = unsafe {
        g.dev.CreatePlacedResource(
            heap,
            0,
            &buffer_desc(width, D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER),
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut buf,
        )
    };
    let buf = match (r, buf) {
        (Ok(()), Some(b)) => b,
        (Err(e), _) => return format!("placed buffer FAILED: {}", err_text(&e)),
        _ => return "placed buffer FAILED: no resource".into(),
    };
    let gpu_reads = (|| -> Result<(), String> {
        let rb = committed(
            &g.dev,
            &heap_type(D3D12_HEAP_TYPE_READBACK),
            PAT as u64,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .map_err(|e| err_text(&e))?;
        let p = map(&rb).map_err(|e| e.to_string())?;
        for i in 0..PAT {
            unsafe { base.add(i).write_volatile(pattern(7, i)) };
        }
        g.copy_buffer(&rb, 0, &buf, 0, PAT as u64)
            .map_err(|e| e.to_string())?;
        for i in 0..PAT {
            if unsafe { p.add(i).read_volatile() } != pattern(7, i) {
                return Err(format!("mismatch at byte {i}"));
            }
        }
        Ok(())
    })();
    let cpu_reads = (|| -> Result<(), String> {
        let up = committed(
            &g.dev,
            &heap_type(D3D12_HEAP_TYPE_UPLOAD),
            PAT as u64,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )
        .map_err(|e| err_text(&e))?;
        let p = map(&up).map_err(|e| e.to_string())?;
        for i in 0..PAT {
            unsafe {
                base.add(8192 + i).write_volatile(0xEE);
                p.add(i).write_volatile(pattern(113, i));
            }
        }
        g.copy_buffer(&buf, 8192, &up, 0, PAT as u64)
            .map_err(|e| e.to_string())?;
        for i in 0..PAT {
            if unsafe { base.add(8192 + i).read_volatile() } != pattern(113, i) {
                return Err(format!("mismatch at byte {i}"));
            }
        }
        Ok(())
    })();
    format!(
        "placed buffer {} KiB ok; GPU reads CPU bytes: {}; CPU reads GPU writes: {}",
        width >> 10,
        verdict(gpu_reads),
        verdict(cpu_reads)
    )
}

fn probe_kind(
    g: &mut Gpu,
    dev3: Option<&ID3D12Device3>,
    dev13: Option<&ID3D12Device13>,
    kind: Kind,
    info: &mut String,
) {
    let label = kind.label();
    let mem = match ProbeMem::alloc(kind, PROBE_SIZE) {
        Ok(m) => m,
        Err(e) => {
            let _ = writeln!(info, "probe {label}: alloc failed: {e}");
            return;
        }
    };
    unsafe {
        std::ptr::write_bytes(mem.ptr, 1, PROBE_SIZE); // touch every page
        let open_partial = || -> windows::core::Result<ID3D12Heap> {
            dev13
                .unwrap()
                .OpenExistingHeapFromAddress1(mem.ptr.add(BLOCK) as *const c_void, 1 << 20)
        };
        // The partial heap is opened first and released before the whole range is opened,
        // so neither result is influenced by the other being open.
        let mut partial_ok = false;
        let partial_line = if dev13.is_some() {
            match open_partial() {
                Ok(h) => {
                    partial_ok = true;
                    format!("ok, heap {} KiB", h.GetDesc().SizeInBytes >> 10)
                }
                Err(e) => format!("FAILED: {}", err_text(&e)),
            }
        } else {
            "skipped (no ID3D12Device13)".to_string()
        };

        let (ws0, pf0) = process_mem();
        let mut whole: Option<ID3D12Heap> = None;
        let whole_line = match dev3 {
            Some(d3) => {
                let t = Instant::now();
                let r: windows::core::Result<ID3D12Heap> =
                    d3.OpenExistingHeapFromAddress(mem.ptr as *const c_void);
                let open_ms = ms(t);
                let (ws1, pf1) = process_mem();
                match r {
                    Ok(h) => {
                        let s = format!(
                            "ok in {open_ms:.2} ms, heap {} MiB, working set {:+.1} MiB, pagefile {:+.1} MiB",
                            h.GetDesc().SizeInBytes >> 20,
                            ws1 - ws0,
                            pf1 - pf0
                        );
                        whole = Some(h);
                        s
                    }
                    Err(e) => format!("FAILED: {}", err_text(&e)),
                }
            }
            None => "skipped (no ID3D12Device3)".to_string(),
        };
        let _ = writeln!(
            info,
            "probe {label}: OpenExistingHeapFromAddress 64 MiB: {whole_line}"
        );
        let _ = writeln!(
            info,
            "probe {label}: OpenExistingHeapFromAddress1 1 MiB at +64 KiB: {partial_line}"
        );

        let chosen = match whole {
            Some(h) => Some((h, 0usize, "whole")),
            None if partial_ok => open_partial().ok().map(|h| (h, BLOCK, "partial")),
            None => None,
        };
        if let Some((heap, off, tag)) = chosen {
            let base = mem.ptr.add(off);
            let _ = writeln!(
                info,
                "probe {label}: on {tag} heap: {}",
                placed_checks(g, &heap, base)
            );

            let mut old = PAGE_PROTECTION_FLAGS::default();
            let page = base.add(4096) as *const c_void;
            let prot = VirtualProtect(page, 4096, PAGE_READONLY, &mut old);
            let mut s = format!("VirtualProtect READONLY on one page: {}", status(&prot));
            if prot.is_ok() {
                let _ = VirtualProtect(page, 4096, PAGE_READWRITE, &mut old);
            }
            if !kind.is_view() {
                let r = VirtualFree(mem.ptr.add(32 << 20) as *mut c_void, BLOCK, MEM_DECOMMIT);
                s += &format!("; VirtualFree(MEM_DECOMMIT) 64 KiB at +32 MiB: {}", status(&r));
            }
            let _ = writeln!(info, "probe {label}: under {tag} heap: {s}");
            drop(heap);
        }
        let _ = writeln!(info, "probe {label}: after heap release: {}", mem.finish());
    }
}

pub(crate) fn probe(g: &mut Gpu, info: &mut String) {
    unsafe {
        let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE::default();
        let ok = g
            .dev
            .CheckFeatureSupport(
                D3D12_FEATURE_ARCHITECTURE,
                &mut arch as *mut _ as *mut c_void,
                std::mem::size_of_val(&arch) as u32,
            )
            .is_ok();
        let _ = writeln!(
            info,
            "architecture: {}",
            if ok {
                format!(
                    "UMA={} CacheCoherentUMA={}",
                    arch.UMA.as_bool(),
                    arch.CacheCoherentUMA.as_bool()
                )
            } else {
                "query failed".into()
            }
        );
        let mut o16 = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        let ok = g
            .dev
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS16,
                &mut o16 as *mut _ as *mut c_void,
                std::mem::size_of_val(&o16) as u32,
            )
            .is_ok();
        let _ = writeln!(
            info,
            "GPU upload heap (ReBAR) supported: {}",
            if ok {
                o16.GPUUploadHeapSupported.as_bool().to_string()
            } else {
                "query failed".into()
            }
        );
        let dev3 = g.dev.cast::<ID3D12Device3>();
        let dev13 = g.dev.cast::<ID3D12Device13>();
        let _ = writeln!(
            info,
            "ID3D12Device3 (OpenExistingHeapFromAddress): {}",
            dev3.is_ok()
        );
        let _ = writeln!(
            info,
            "ID3D12Device13 (OpenExistingHeapFromAddress1): {}",
            dev13.is_ok()
        );

        for kind in [Kind::Plain, Kind::Watched, Kind::Section, Kind::Placeholder] {
            probe_kind(g, dev3.as_ref().ok(), dev13.as_ref().ok(), kind, info);
        }
    }
}
