//! Process memory measurement and optional allocator purge hook.
//!
//! `async_doctor_ty` stays allocator-agnostic; the CLI binary (`async_doctor`)
//! registers its jemalloc purge callback at startup so coordinated Salsa waves
//! return freed dirty/muzzy pages to the OS promptly.

use std::sync::OnceLock;

static PURGE_HOOK: OnceLock<fn()> = OnceLock::new();

/// Register a process-wide callback invoked after dropping a retired Salsa wave.
///
/// Safe to call once at CLI startup; subsequent calls are ignored.
pub fn register_memory_purge_hook(hook: fn()) {
    let _ = PURGE_HOOK.set(hook);
}

/// Ask the registered allocator (if any) to purge freed dirty/muzzy pages.
pub(crate) fn release_freed_memory() {
    if let Some(hook) = PURGE_HOOK.get() {
        hook();
    }
}

/// Current process resident set size (RSS) in bytes, when supported by the OS.
pub(crate) fn current_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        macos_rss_bytes()
    }
    #[cfg(target_os = "linux")]
    {
        linux_rss_bytes()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn macos_rss_bytes() -> Option<u64> {
    // `mach_task_basic_info` layout from <mach/task_info.h> on 64-bit Darwin.
    #[repr(C)]
    struct TimeValue {
        seconds: i32,
        microseconds: i32,
    }
    #[repr(C)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: TimeValue,
        system_time: TimeValue,
        policy: i32,
        suspend_count: i32,
    }

    const MACH_TASK_BASIC_INFO: u32 = 20;
    const KERN_SUCCESS: i32 = 0;

    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_info(
            target_task: u32,
            flavor: u32,
            task_info_out: *mut MachTaskBasicInfo,
            task_info_out_cnt: *mut u32,
        ) -> i32;
    }

    let mut info = std::mem::MaybeUninit::<MachTaskBasicInfo>::zeroed();
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<u32>()) as u32;
    // SAFETY: `mach_task_self_` is the current process's Mach task port,
    // `info` is valid writable storage for `MACH_TASK_BASIC_INFO`, and `count`
    // holds its exact size in `natural_t` (`u32`) words.
    let kr = unsafe {
        task_info(
            mach_task_self_,
            MACH_TASK_BASIC_INFO,
            info.as_mut_ptr(),
            &mut count,
        )
    };
    if kr == KERN_SUCCESS {
        // SAFETY: `task_info` returned `KERN_SUCCESS`, so `info` is initialized.
        Some(unsafe { info.assume_init() }.resident_size)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn linux_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_proc_status_vm_rss_bytes(&status)
}

/// Parse `VmRSS:` (reported in KiB, independent of kernel page size) from
/// Linux `/proc/self/status`.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_status_vm_rss_bytes(status: &str) -> Option<u64> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_status_vm_rss_is_page_size_independent() {
        let sample =
            "Name:\tasync-doctor\nVmSize:\t  512000 kB\nVmRSS:\t  123456 kB\nThreads:\t4\n";
        assert_eq!(parse_proc_status_vm_rss_bytes(sample), Some(123_456 * 1024));
        assert_eq!(
            parse_proc_status_vm_rss_bytes("Name:\tasync-doctor\n"),
            None
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn current_rss_bytes_reports_nonzero_on_supported_os() {
        let rss = current_rss_bytes().expect("RSS available on Linux/macOS");
        assert!(rss > 0, "expected positive RSS, got {rss}");
    }
}
