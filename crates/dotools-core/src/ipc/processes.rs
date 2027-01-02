//! Launcher-only process state. The stdio proxy owns short-lived IPC sessions,
//! so stream count and live process count answer different questions. Never
//! enumerate processes, request arguments, retain handles or serialize this data.
use chrono::{DateTime, Utc};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Authenticated proxies are rediscovered on their next call after eviction.
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const LIMIT: usize = super::CONNECTION_LIMIT;

/// Local view of the host and recent verified stdio proxy processes.
#[derive(Debug)]
pub struct ProcessSnapshot {
    /// Capture time, in UTC.
    pub at: DateTime<Utc>,
    /// The native UI and resident host share this PID.
    pub host_pid: u32,
    /// Host working set on Windows or resident bytes on macOS, when available.
    pub host_resident_bytes: Option<u64>,
    /// Active declarative runs in this host, excluding reminder scheduling.
    pub active_runs: usize,
    /// Recent live verified proxies, most recent first.
    pub proxies: Vec<ProxyInfo>,
}

/// One live, OS-verified process observed by this host.
#[derive(Clone, Debug)]
pub struct ProxyInfo {
    /// OS-verified proxy process ID.
    pub pid: u32,
    /// This is an untrusted display name. Ownership is the separate host ID.
    pub label: String,
    /// Host-assigned identity of the connected proxy, before pairing.
    pub client_id: String,
    /// Time of the last successful handshake or request.
    pub last_used: DateTime<Utc>,
    /// Currently open authenticated IPC streams. An idle proxy may have none.
    pub connections: usize,
    /// Working set on Windows or resident bytes on macOS, when available.
    pub resident_bytes: Option<u64>,
}

#[derive(Clone, Copy)]
struct Process {
    created: u64,
    resident_bytes: Option<u64>,
}

struct Observed {
    created: u64,
    touched: Instant,
    info: ProxyInfo,
}

#[derive(Default)]
pub(crate) struct Registry(Mutex<HashMap<u32, Observed>>);

pub(super) struct Session<'a> {
    registry: &'a Registry,
    pid: u32,
    created: u64,
}

impl Registry {
    /// Only called after successful authentication and an OS PID match. A
    /// command-line diagnostic, even with the same client name, has no marker.
    pub(super) fn connected(&self, pid: u32, label: &str, client_id: &str) -> Option<Session<'_>> {
        let process = inspect(pid)?;
        self.observe(pid, process, label, client_id)
    }

    fn observe(
        &self,
        pid: u32,
        process: Process,
        label: &str,
        client_id: &str,
    ) -> Option<Session<'_>> {
        let mut rows = self.0.lock().ok()?;
        rows.retain(|_, r| r.info.connections != 0 || r.touched.elapsed() < MAX_AGE);
        if rows.len() >= LIMIT && !rows.contains_key(&pid) {
            let oldest = rows
                .iter()
                .filter(|(_, r)| r.info.connections == 0)
                .min_by_key(|(_, r)| r.touched)
                .map(|(&pid, _)| pid)?;
            rows.remove(&oldest);
        }
        let connections = rows
            .get(&pid)
            .filter(|r| r.created == process.created)
            .map_or(1, |r| r.info.connections + 1);
        rows.insert(
            pid,
            Observed {
                created: process.created,
                touched: Instant::now(),
                info: ProxyInfo {
                    pid,
                    label: label.to_owned(),
                    client_id: client_id.to_owned(),
                    last_used: Utc::now(),
                    connections,
                    resident_bytes: process.resident_bytes,
                },
            },
        );
        Some(Session {
            registry: self,
            pid,
            created: process.created,
        })
    }

    pub(crate) fn snapshot(&self, active_runs: usize) -> ProcessSnapshot {
        let host_pid = std::process::id();
        ProcessSnapshot {
            at: Utc::now(),
            host_pid,
            host_resident_bytes: inspect(host_pid).and_then(|p| p.resident_bytes),
            active_runs,
            proxies: self.live(inspect),
        }
    }

    fn live(&self, probe: impl Fn(u32) -> Option<Process>) -> Vec<ProxyInfo> {
        // Slow OS queries must never block a new IPC session.
        let candidates: Vec<_> = self
            .0
            .lock()
            .map(|rows| {
                rows.iter()
                    .map(|(&pid, row)| (pid, row.created, row.touched))
                    .collect()
            })
            .unwrap_or_default();
        let mut result = Vec::new();
        for (pid, created, touched) in candidates {
            let current = probe(pid).filter(|p| p.created == created);
            if let Ok(mut rows) = self.0.lock()
                && let Some(row) = rows.get(&pid)
                && row.created == created
            {
                if let Some(process) = current
                    && (row.info.connections != 0 || row.touched.elapsed() < MAX_AGE)
                {
                    let mut info = row.info.clone();
                    info.resident_bytes = process.resident_bytes;
                    result.push(info);
                } else if touched == row.touched {
                    rows.remove(&pid);
                }
            }
        }
        result.sort_by_key(|p| std::cmp::Reverse(p.last_used));
        result
    }
}

impl Session<'_> {
    pub(super) fn activity(&self) {
        if let Ok(mut rows) = self.registry.0.lock()
            && let Some(row) = rows.get_mut(&self.pid)
            && row.created == self.created
        {
            row.touched = Instant::now();
            row.info.last_used = Utc::now();
        }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        if let Ok(mut rows) = self.registry.0.lock()
            && let Some(row) = rows.get_mut(&self.pid)
            && row.created == self.created
        {
            row.info.connections = row.info.connections.saturating_sub(1);
        }
    }
}

#[cfg(windows)]
fn inspect(pid: u32) -> Option<Process> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{FILETIME, STILL_ACTIVE},
        System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{
                GetExitCodeProcess, GetProcessTimes, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
    };
    // SAFETY: OpenProcess requests query-only access for this OS-reported PID.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: This newly returned, non-null handle has one owner. Every
    // return path closes it, including a failed image or creation-time check.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let h = handle.as_raw_handle();
    let mut image = vec![0u16; 32_768];
    let mut size = image.len() as u32;
    let mut created = FILETIME::default();
    let mut ended = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let mut exit = 0;
    // SAFETY: h is borrowed from the live owner. All outputs have the ABI
    // types required by Win32 and the image capacity is specified in WCHARs.
    let live = unsafe {
        QueryFullProcessImageNameW(h, 0, image.as_mut_ptr(), &mut size) != 0
            && GetProcessTimes(h, &mut created, &mut ended, &mut kernel, &mut user) != 0
            && GetExitCodeProcess(h, &mut exit) != 0
            && exit == STILL_ACTIVE as u32
    };
    if !live {
        return None;
    }
    let local = std::env::current_exe().ok()?;
    let name = String::from_utf16(image.get(..size as usize)?).ok()?;
    if !name
        .trim_start_matches(r"\\?\")
        .eq_ignore_ascii_case(local.to_str()?.trim_start_matches(r"\\?\"))
    {
        return None;
    }
    let cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS {
        cb,
        ..Default::default()
    };
    // SAFETY: memory is a properly sized writable structure for this call.
    let measured = unsafe { GetProcessMemoryInfo(h, &mut memory, cb) != 0 };
    Some(Process {
        created: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        resident_bytes: measured.then_some(memory.WorkingSetSize as u64),
    })
}

#[cfg(target_os = "macos")]
fn inspect(pid: u32) -> Option<Process> {
    use std::{mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let pid = i32::try_from(pid).ok()?;
    let mut image = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: image is a writable byte array of the indicated size.
    let length = unsafe { libc::proc_pidpath(pid, image.as_mut_ptr().cast(), image.len() as u32) };
    if length <= 0
        || image.get(..length as usize)? != std::env::current_exe().ok()?.as_os_str().as_bytes()
    {
        return None;
    }
    let mut info = MaybeUninit::<libc::proc_taskallinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_taskallinfo>() as i32;
    // SAFETY: the flavor matches the destination layout, and a short or
    // denied read never reaches assume_init.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKALLINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: proc_pidinfo returned exactly the complete structure size.
    let info = unsafe { info.assume_init() };
    Some(Process {
        created: info.pbsd.pbi_start_tvsec * 1_000_000 + info.pbsd.pbi_start_tvusec,
        resident_bytes: Some(info.ptinfo.pti_resident_size),
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn inspect(_: u32) -> Option<Process> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn process(created: u64) -> Process {
        Process {
            created,
            resident_bytes: Some(1024),
        }
    }

    #[test]
    fn a_reused_pid_never_carries_a_stale_lease_or_identity() {
        let registry = Registry::default();
        let old = registry.observe(7, process(10), "first", "owner1").unwrap();
        assert!(registry.live(|_| Some(process(11))).is_empty());
        let current = registry
            .observe(7, process(11), "second", "owner2")
            .unwrap();
        drop(old);
        let info = registry.live(|_| Some(process(11)));
        assert_eq!(info[0].connections, 1);
        assert_eq!(info[0].client_id, "owner2");
        drop(current);
        assert_eq!(registry.live(|_| Some(process(11)))[0].connections, 0);
        assert!(registry.live(|_| None).is_empty());
    }

    #[test]
    fn bounded_idle_process_cache_preserves_connected_clients() {
        let registry = Registry::default();
        let _keep = registry.observe(1, process(10), "first", "user").unwrap();
        for pid in 2..(LIMIT * 3) as u32 {
            drop(registry.observe(pid, process(10), "test", "user").unwrap());
        }
        assert_eq!(registry.live(|_| Some(process(10))).len(), LIMIT);
        for row in registry.0.lock().unwrap().values_mut() {
            row.touched -= MAX_AGE;
        }
        let rows = registry.live(|_| Some(process(10)));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pid, 1);
    }
}
