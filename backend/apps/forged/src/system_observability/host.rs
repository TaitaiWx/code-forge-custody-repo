use std::path::Path;

use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct HostStats {
    hostname: Option<String>,
    num_cpu: usize,
    threads: Option<u64>,
    resident_bytes: Option<u64>,
    peak_resident_bytes: Option<u64>,
    load_avg: Option<[f64; 3]>,
    disk: Option<DiskUsage>,
}

#[derive(Serialize)]
struct DiskUsage {
    total_bytes: u64,
    available_bytes: u64,
    used_bytes: u64,
}

#[derive(Default)]
pub(super) struct Process {
    pub(super) threads: Option<u64>,
    pub(super) resident_bytes: Option<u64>,
    pub(super) peak_resident_bytes: Option<u64>,
}

pub(crate) fn collect_host(root: &Path) -> HostStats {
    let process = process();
    HostStats {
        hostname: hostname(),
        num_cpu: std::thread::available_parallelism().map_or(1, usize::from),
        threads: process.threads,
        resident_bytes: process.resident_bytes,
        peak_resident_bytes: process.peak_resident_bytes,
        load_avg: load_average(),
        disk: disk_usage(root),
    }
}

pub(crate) fn disk_usage_percent(root: &Path) -> Option<f64> {
    let disk = disk_usage(root)?;
    (disk.total_bytes != 0).then(|| {
        100.0 * disk.total_bytes.saturating_sub(disk.available_bytes) as f64
            / disk.total_bytes as f64
    })
}

pub(crate) fn sqlite_size(path: &Path) -> Option<i64> {
    let database = std::fs::metadata(path).ok()?.len();
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let wal = match std::fs::metadata(wal) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(_) => return None,
    };
    i64::try_from(database.checked_add(wal)?).ok()
}

#[cfg(target_os = "linux")]
pub(super) fn process() -> Process {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return Process::default();
    };
    let mut process = Process::default();
    for line in status.lines() {
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        let number = value
            .split_whitespace()
            .next()
            .and_then(|text| text.parse::<u64>().ok());
        match field {
            "Threads" => process.threads = number,
            "VmRSS" => process.resident_bytes = number.and_then(|n| n.checked_mul(1024)),
            "VmHWM" => process.peak_resident_bytes = number.and_then(|n| n.checked_mul(1024)),
            _ => {}
        }
    }
    process
}

#[cfg(target_os = "macos")]
pub(super) fn process() -> Process {
    use std::mem::{MaybeUninit, size_of};

    let mut usage = MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage receives writable storage for exactly one rusage.
    let peak_resident_bytes = unsafe {
        (libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) == 0)
            .then(|| usage.assume_init().ru_maxrss)
            .and_then(|value| u64::try_from(value).ok())
    };
    let mut info = MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: the buffer holds PROC_PIDTASKINFO and is read only when the
    // kernel confirms that it wrote the entire structure.
    let info = unsafe {
        let read = libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        (read == size).then(|| info.assume_init())
    };
    Process {
        threads: info
            .as_ref()
            .and_then(|info| u64::try_from(info.pti_threadnum).ok()),
        resident_bytes: info.map(|info| info.pti_resident_size),
        peak_resident_bytes,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn process() -> Process {
    Process::default()
}

#[cfg(unix)]
fn hostname() -> Option<String> {
    let mut bytes = [0u8; 256];
    // SAFETY: the buffer is writable for the reported length. Bound the read
    // independently because some platforms truncate without a NUL.
    if unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len()) } != 0 {
        return None;
    }
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    (end > 0).then(|| String::from_utf8_lossy(&bytes[..end]).into_owned())
}

#[cfg(not(unix))]
fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.is_empty())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn load_average() -> Option<[f64; 3]> {
    let mut values = [0_f64; 3];
    // SAFETY: values contains three writable doubles for getloadavg.
    let count = unsafe { libc::getloadavg(values.as_mut_ptr(), 3) };
    (count == 3
        && values
            .iter()
            .all(|value| value.is_finite() && *value >= 0.0))
    .then_some(values)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn load_average() -> Option<[f64; 3]> {
    None
}

#[cfg(unix)]
fn disk_usage(root: &Path) -> Option<DiskUsage> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};

    let path = CString::new(root.as_os_str().as_bytes()).ok()?;
    let mut info = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path is a live C string and the result is read only after success.
    let info = unsafe {
        (libc::statvfs(path.as_ptr(), info.as_mut_ptr()) == 0).then(|| info.assume_init())
    }?;
    let block = if info.f_frsize == 0 {
        info.f_bsize
    } else {
        info.f_frsize
    } as u64;
    let total_bytes = (info.f_blocks as u64).saturating_mul(block);
    let free_bytes = (info.f_bfree as u64).saturating_mul(block);
    let available_bytes = (info.f_bavail as u64).saturating_mul(block);
    Some(DiskUsage {
        total_bytes,
        available_bytes,
        used_bytes: total_bytes.saturating_sub(free_bytes),
    })
}

#[cfg(not(unix))]
fn disk_usage(_: &Path) -> Option<DiskUsage> {
    None
}
