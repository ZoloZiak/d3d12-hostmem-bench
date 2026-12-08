use std::ffi::c_void;

use windows::Win32::System::Memory::{
    GetWriteWatch, VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
    VIRTUAL_ALLOCATION_TYPE,
};

use crate::R;

const MEM_WRITE_WATCH: VIRTUAL_ALLOCATION_TYPE = VIRTUAL_ALLOCATION_TYPE(0x0020_0000);
const WRITE_WATCH_FLAG_RESET: u32 = 1;
pub(crate) const NODE: usize = 64; // bytes per chase node
pub(crate) const BLOCK: usize = 64 * 1024; // the CPU dirties memory in 64 KiB blocks
const NODES_PER_BLOCK: usize = BLOCK / NODE;

pub(crate) struct TitleMem {
    pub(crate) ptr: *mut u8,
    pub(crate) size: usize,
    pub(crate) watched: bool,
}

impl TitleMem {
    pub(crate) fn new(size: usize, watched: bool) -> R<TitleMem> {
        let mut t = MEM_COMMIT | MEM_RESERVE;
        if watched {
            t |= MEM_WRITE_WATCH;
        }
        let p = unsafe { VirtualAlloc(None, size, t, PAGE_READWRITE) } as *mut u8;
        if p.is_null() {
            return Err(format!("VirtualAlloc of {} MiB failed", size >> 20).into());
        }
        Ok(TitleMem {
            ptr: p,
            size,
            watched,
        })
    }

    /// Node i holds the index of the next node of one random cycle in its first word,
    /// and filler in the other fifteen.
    pub(crate) fn fill(&self, next: &[u32]) {
        for (i, &n) in next.iter().enumerate() {
            unsafe {
                let w = self.ptr.add(i * NODE) as *mut u32;
                w.write(n);
                for k in 1..16u32 {
                    w.add(k as usize).write((i as u32) ^ k.wrapping_mul(0x9E37_79B9));
                }
            }
        }
        self.reset_watch();
    }

    pub(crate) fn reset_watch(&self) {
        if self.watched {
            let mut cap = 0usize;
            unsafe {
                GetWriteWatch(
                    WRITE_WATCH_FLAG_RESET,
                    self.ptr as *const c_void,
                    self.size,
                    None,
                    Some(&mut cap),
                    None,
                );
            }
        }
    }

    /// The CPU's frame: rewrite the next-index word of every node of the chosen blocks
    /// (the same value, so the chain stays valid; the page is dirty all the same).
    pub(crate) fn dirty_blocks(&self, blocks: &[usize]) {
        for &b in blocks {
            let base = b * NODES_PER_BLOCK;
            for n in base..base + NODES_PER_BLOCK {
                unsafe {
                    let w = self.ptr.add(n * NODE) as *mut u32;
                    w.write_volatile(w.read_volatile());
                }
            }
        }
    }

    /// Dirty ranges (offset, length) since the last call, as write watching reports them.
    pub(crate) fn dirty_runs(&self, scratch: &mut Vec<*mut c_void>) -> Vec<(usize, usize)> {
        let mut count = scratch.len();
        let mut gran: u32 = 0;
        let r = unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                self.ptr as *const c_void,
                self.size,
                Some(scratch.as_mut_ptr()),
                Some(&mut count),
                Some(&mut gran),
            )
        };
        let mut runs: Vec<(usize, usize)> = Vec::new();
        if r != 0 {
            // Fall back to everything if the call fails.
            runs.push((0, self.size));
            return runs;
        }
        let g = gran as usize;
        for &a in &scratch[..count] {
            let off = a as usize - self.ptr as usize;
            match runs.last_mut() {
                Some((o, l)) if *o + *l == off => *l += g,
                _ => runs.push((off, g)),
            }
        }
        runs
    }
}

impl Drop for TitleMem {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFree(self.ptr as *mut c_void, 0, MEM_RELEASE);
        }
    }
}
