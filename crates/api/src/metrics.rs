use std::sync::atomic::AtomicU64;

pub fn render_metrics(
    pool_size: u32,
    queue_depth: u64,
    llm_inflight: u64,
    extraction_failures: &AtomicU64,
    llm_enabled: bool,
    mode: &str,
) -> String {
    let rss = resident_memory_bytes();
    let enabled = u8::from(llm_enabled);
    let failures = extraction_failures.load(std::sync::atomic::Ordering::Relaxed);
    format!(
        "\
# TYPE process_resident_memory_bytes gauge
process_resident_memory_bytes {rss}
# TYPE sqlite_pool_size gauge
sqlite_pool_size {pool_size}
# TYPE ingestion_queue_depth gauge
ingestion_queue_depth {queue_depth}
# TYPE llm_inflight gauge
llm_inflight {llm_inflight}
# TYPE extraction_failures_total counter
extraction_failures_total {failures}
# TYPE llm_enabled gauge
llm_enabled {enabled}
# TYPE mode gauge
mode{{mode=\"{mode}\"}} 1
"
    )
}

fn resident_memory_bytes() -> u64 {
    #[cfg(windows)]
    {
        windows_rss()
    }
    #[cfg(not(windows))]
    {
        linux_rss()
    }
}

#[cfg(not(windows))]
fn linux_rss() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmRSS:") else {
            continue;
        };
        let Some(kb) = rest.split_whitespace().next() else {
            return 0;
        };
        return kb.parse::<u64>().unwrap_or(0).saturating_mul(1024);
    }
    0
}

#[cfg(windows)]
fn windows_rss() -> u64 {
    use std::mem::MaybeUninit;
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }
    unsafe {
        let mut counters = MaybeUninit::<ProcessMemoryCounters>::zeroed().assume_init();
        counters.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        let ok = K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb);
        if ok == 0 {
            0
        } else {
            counters.working_set_size as u64
        }
    }
}
