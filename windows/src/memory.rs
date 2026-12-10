//! Working set of the resident core.
//!
//! Loading checks every page of the mapped model, lexicon and index files once (format checks and
//! SHA-256), so right after a load all of them sit in the core's working set although decoding reads
//! a small part. Dropping the mapped pages after a load leaves them in the system's standby cache;
//! the pages decoding needs come back on their next read (a soft fault while they are cached).
//! Private memory is never trimmed, so nothing is written to the page file.
use std::ffi::c_void;
use windows::Win32::System::Memory::{VirtualQuery, VirtualUnlock, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_MAPPED};

/// Lexicon and model loads of this process so far.
pub(crate) fn resource_loads() -> u64 {
    shanjie_core::ffi::shanjie_windows_resource_loads(0) + shanjie_core::ffi::shanjie_windows_resource_loads(1)
}

/// Removes the pages of every committed mapped view from this process's working set. Returns the bytes covered.
pub(crate) fn trim_mapped_views() -> usize {
    let mut address = 0usize;
    let mut covered = 0usize;
    loop {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        if unsafe { VirtualQuery(Some(address as *const c_void), &mut info, size) } != size {
            break;
        }
        if info.State == MEM_COMMIT && info.Type == MEM_MAPPED {
            // VirtualUnlock of a range that is not locked fails with ERROR_NOT_LOCKED and removes its pages from the working set.
            let _ = unsafe { VirtualUnlock(info.BaseAddress, info.RegionSize) };
            covered += info.RegionSize;
        }
        match (info.BaseAddress as usize).checked_add(info.RegionSize) {
            Some(next) if next > address => address = next,
            _ => break,
        }
    }
    covered
}

/// Runs `load` and trims the mapped views when it loaded a lexicon or model.
pub(crate) fn after_load<T>(load: impl FnOnce() -> T) -> T {
    let before = resource_loads();
    let value = load();
    if resource_loads() != before {
        trim_mapped_views();
    }
    value
}
