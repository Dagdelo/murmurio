//! Host CPU and board utilization are percentages. All memory values are bytes.
use murmurio_store::{Metric, Sample, SourceClass};

pub fn sample(now_ms: i64, prefix: &str) -> Vec<Sample> {
    #[cfg(windows)]
    let values = windows::read();
    #[cfg(not(windows))]
    let values = [None; 5];
    [
        Metric::Cpu,
        Metric::Memory,
        Metric::HostMemory,
        Metric::Gpu,
        Metric::Vram,
    ]
    .into_iter()
    .zip(values)
    .map(|(metric, value)| Sample {
        id: format!("{prefix}-{now_ms}-{metric:?}"),
        at_ms: now_ms,
        class: SourceClass::System,
        profile: None,
        metric,
        value,
    })
    .collect()
}

// GetSystemTimes includes idle time in the kernel counter.
#[cfg(any(windows, test))]
fn busy_percent(previous: [u64; 3], current: [u64; 3]) -> Option<f64> {
    let idle = current[0].checked_sub(previous[0])?;
    let kernel = current[1].checked_sub(previous[1])?;
    let user = current[2].checked_sub(previous[2])?;
    let total = kernel.checked_add(user)?;
    let busy = total.checked_sub(idle)?;
    (total > 0).then(|| 100.0 * busy as f64 / total as f64)
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::mem::{size_of, transmute};
    use std::ptr::null_mut;
    use std::sync::{
        Mutex, OnceLock,
        mpsc::{Receiver, SyncSender, sync_channel},
    };
    use std::time::Duration;
    use windows_sys::Win32::{
        Foundation::{FILETIME, FreeLibrary},
        System::{
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            SystemInformation::{GetSystemDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::{GetCurrentProcess, GetSystemTimes},
        },
    };

    pub(super) fn read() -> [Option<f64>; 5] {
        static PREV: Mutex<Option<[u64; 3]>> = Mutex::new(None);
        let mut times = [FILETIME::default(); 3];
        let [idle, kernel, user] = &mut times;
        let mut process = PROCESS_MEMORY_COUNTERS::default();
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // All synchronous out-parameters live until the calls return. The pseudo-handle is borrowed.
        let (ok, working_set, host) = unsafe {
            let ok = GetSystemTimes(idle, kernel, user) != 0;
            let working_set = (GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut process,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ) != 0)
                .then_some(process.WorkingSetSize as f64);
            let host = (GlobalMemoryStatusEx(&mut memory) != 0)
                .then(|| memory.ullTotalPhys.checked_sub(memory.ullAvailPhys))
                .flatten()
                .map(|v| v as f64);
            (ok, working_set, host)
        };
        let next = ok
            .then(|| times.map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)));
        let cpu = PREV.lock().ok().and_then(|mut prev| {
            let before = std::mem::replace(&mut *prev, next);
            super::busy_percent(before?, next?)
        });
        let (gpu, vram) = board().unwrap_or_default();
        [cpu, working_set, host, gpu, vram]
    }

    type Reading = (Option<f64>, Option<f64>);
    type Reply = SyncSender<Reading>;

    // One bounded worker isolates driver stalls. Each request gets its own reply channel.
    fn board() -> Option<Reading> {
        static WORKER: OnceLock<Option<SyncSender<Reply>>> = OnceLock::new();
        let tx = WORKER
            .get_or_init(|| {
                let (tx, rx) = sync_channel(1);
                std::thread::Builder::new()
                    .name("board-metrics".into())
                    .spawn(move || {
                        let _ = run(rx);
                    })
                    .ok()?;
                Some(tx)
            })
            .as_ref()?;
        let (reply, rx) = sync_channel(1);
        tx.try_send(reply).ok()?;
        rx.recv_timeout(Duration::from_millis(150)).ok()
    }

    type Device = *mut c_void;
    type Status = unsafe extern "C" fn() -> i32;
    type ByIndex = unsafe extern "C" fn(u32, *mut Device) -> i32;
    type Utilization = unsafe extern "C" fn(Device, *mut Rates) -> i32;
    type Memory = unsafe extern "C" fn(Device, *mut Bytes) -> i32;

    #[repr(C)]
    #[derive(Default)]
    struct Rates {
        gpu: u32,
        memory: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Bytes {
        total: u64,
        free: u64,
        used: u64,
    }

    fn run(requests: Receiver<Reply>) -> Option<()> {
        let mut path = vec![0u16; 512];
        // Load only the system copy and restrict dependency search to System32.
        let dll = unsafe {
            let n = GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) as usize;
            if n == 0 || n >= path.len() {
                return None;
            }
            path.truncate(n);
            path.extend("\\nvml.dll\0".encode_utf16());
            LoadLibraryExW(path.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if dll.is_null() {
            return None;
        }
        // The named NVML exports use these C signatures. Keep the DLL loaded for all calls.
        let result =
            (|| unsafe {
                let init = transmute::<unsafe extern "system" fn() -> isize, Status>(
                    GetProcAddress(dll, c"nvmlInit_v2".as_ptr().cast())?,
                );
                let stop = transmute::<unsafe extern "system" fn() -> isize, Status>(
                    GetProcAddress(dll, c"nvmlShutdown".as_ptr().cast())?,
                );
                let device = transmute::<unsafe extern "system" fn() -> isize, ByIndex>(
                    GetProcAddress(dll, c"nvmlDeviceGetHandleByIndex_v2".as_ptr().cast())?,
                );
                let usage = transmute::<unsafe extern "system" fn() -> isize, Utilization>(
                    GetProcAddress(dll, c"nvmlDeviceGetUtilizationRates".as_ptr().cast())?,
                );
                let memory = transmute::<unsafe extern "system" fn() -> isize, Memory>(
                    GetProcAddress(dll, c"nvmlDeviceGetMemoryInfo".as_ptr().cast())?,
                );
                if init() != 0 {
                    return None;
                }
                for reply in requests {
                    let mut gpu = null_mut();
                    let mut rates = Rates::default();
                    let mut bytes = Bytes::default();
                    let ok = device(0, &mut gpu) == 0 && !gpu.is_null();
                    let utilization = (ok && usage(gpu, &mut rates) == 0 && rates.gpu <= 100)
                        .then_some(f64::from(rates.gpu));
                    let used = (ok
                        && memory(gpu, &mut bytes) == 0
                        && bytes.total > 0
                        && bytes.used <= bytes.total)
                        .then_some(bytes.used as f64);
                    let _ = reply.send((utilization, used));
                }
                stop();
                Some(())
            })();
        unsafe {
            FreeLibrary(dll);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_uses_host_deltas_and_rejects_resets() {
        assert_eq!(busy_percent([10, 15, 30], [60, 85, 60]), Some(50.));
        assert_eq!(busy_percent([0; 3], [0; 3]), None);
        assert_eq!(busy_percent([1; 3], [0; 3]), None);
        assert_eq!(busy_percent([0; 3], [2, 1, 0]), None);
    }

    #[test]
    fn resource_series_are_distinct_and_content_free() {
        let rows = sample(1234, "run1");
        assert_eq!(rows.len(), 5);
        for (i, row) in rows.iter().enumerate() {
            assert!(rows[..i].iter().all(|s| s.id != row.id));
            assert_eq!(row.class, SourceClass::System);
            assert_eq!(row.at_ms, 1234);
            assert_eq!(row.profile, None);
            assert!(row.value.is_none_or(|v| v.is_finite() && v >= 0.));
            #[cfg(not(windows))]
            assert!(row.value.is_none());
        }
    }
}
