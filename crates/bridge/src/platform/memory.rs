//! Current-process resident memory sampling across Linux, macOS, and Windows.

/// Returns the current process's resident memory footprint in bytes when the OS provides it.
///
/// - Linux: resident pages from `/proc/self/statm` multiplied by `_SC_PAGESIZE`.
/// - macOS: `ri_phys_footprint` (or `ri_resident_size` fallback) from `proc_pid_rusage`.
/// - Windows: `WorkingSetSize` from `K32GetProcessMemoryInfo`.
pub fn resident_bytes() -> Option<u64> {
    resident_bytes_impl()
}

#[cfg(target_os = "linux")]
fn resident_bytes_impl() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions and returns the positive page size.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_size = u64::try_from(page_size).ok()?;
    pages.checked_mul(page_size)
}

#[cfg(target_os = "macos")]
fn resident_bytes_impl() -> Option<u64> {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid writable `rusage_info_v2` buffer matching `RUSAGE_INFO_V2`.
    let rc = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            (&mut info as *mut libc::rusage_info_v2).cast::<libc::rusage_info_t>(),
        )
    };
    if rc != 0 {
        return None;
    }
    if info.ri_phys_footprint > 0 {
        Some(info.ri_phys_footprint)
    } else if info.ri_resident_size > 0 {
        Some(info.ri_resident_size)
    } else {
        None
    }
}

#[cfg(windows)]
fn resident_bytes_impl() -> Option<u64> {
    use windows_sys::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = u32::try_from(std::mem::size_of::<PROCESS_MEMORY_COUNTERS>()).ok()?;
    counters.cb = size;
    // SAFETY: `GetCurrentProcess()` returns the pseudo-handle for this process and `counters`
    // is a properly sized output buffer.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    if ok == 0 {
        return None;
    }
    u64::try_from(counters.WorkingSetSize).ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn resident_bytes_impl() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::resident_bytes;

    #[test]
    fn samples_nonzero_resident_memory_on_supported_hosts() {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            let rss = resident_bytes().expect("supported host should report resident memory");
            assert!(rss > 0, "expected positive RSS, got {rss}");
        }
    }
}
