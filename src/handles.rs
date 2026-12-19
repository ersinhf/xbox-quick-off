//! Force-closes other processes' open handles to specific kernel device objects.
//!
//! Disabling the Bluetooth adapter is vetoed (CR_REMOVE_VETOED, 0x17) when an app keeps the
//! controller's HID device open and ignores PnP query-remove (Ubisoft Connect does this).
//! Right before retrying the disable we close exactly those handles, the same way Process
//! Explorer's "Close Handle" does. The device is removed a moment later anyway, so the apps only
//! see the removal slightly earlier than they otherwise would.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

type Handle = *mut c_void;

const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
const OBJECT_NAME_INFORMATION: u32 = 1;
const PROCESS_DUP_HANDLE: u32 = 0x0040;
const DUPLICATE_CLOSE_SOURCE: u32 = 0x1;
const DUPLICATE_SAME_ACCESS: u32 = 0x2;
const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
const TOKEN_QUERY: u32 = 0x0008;
const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;
const GENERIC_READ: u32 = 0x8000_0000;
const FILE_SHARE_ALL: u32 = 0x0000_0007;
const OPEN_EXISTING: u32 = 3;
const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
const SYSTEM_PID: usize = 4;

/// A name query on a synchronous file handle with a pending read blocks until that read
/// completes, so every query runs on a worker thread and is abandoned after this long.
const NAME_QUERY_TIMEOUT: Duration = Duration::from_millis(150);

#[repr(C)]
#[derive(Clone, Copy)]
struct HandleEntry {
    object: usize,
    pid: usize,
    handle: usize,
    granted_access: u32,
    creator_back_trace_index: u16,
    object_type_index: u16,
    handle_attributes: u32,
    reserved: u32,
}

#[repr(C)]
struct Luid {
    low: u32,
    high: i32,
}

#[repr(C)]
struct TokenPrivileges {
    count: u32,
    luid: Luid,
    attributes: u32,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn NtQueryObject(h: Handle, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn GetCurrentProcessId() -> u32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn DuplicateHandle(
        src_process: Handle,
        src: Handle,
        dst_process: Handle,
        dst: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *const c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut Luid) -> i32;
    fn AdjustTokenPrivileges(
        token: Handle,
        disable_all: i32,
        new: *const TokenPrivileges,
        len: u32,
        prev: *mut c_void,
        ret: *mut u32,
    ) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// SeDebugPrivilege lets an elevated process open services (e.g. GameInput) for handle duplication.
fn enable_debug_privilege() {
    unsafe {
        let mut token: Handle = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return;
        }
        let mut luid = Luid { low: 0, high: 0 };
        let name = wide("SeDebugPrivilege");
        if LookupPrivilegeValueW(ptr::null(), name.as_ptr(), &mut luid) != 0 {
            let tp = TokenPrivileges {
                count: 1,
                luid,
                attributes: SE_PRIVILEGE_ENABLED,
            };
            AdjustTokenPrivileges(token, 0, &tp, 0, ptr::null_mut(), ptr::null_mut());
        }
        CloseHandle(token);
    }
}

fn snapshot_handles() -> Vec<HandleEntry> {
    let mut size: usize = 4 << 20;
    loop {
        // u64 storage keeps the buffer 8-byte aligned for the entry array.
        let mut buf = vec![0u64; size / 8];
        let mut ret: u32 = 0;
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_EXTENDED_HANDLE_INFORMATION,
                buf.as_mut_ptr() as *mut c_void,
                size as u32,
                &mut ret,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH && size < (512 << 20) {
            size = (size * 2).max(ret as usize + (1 << 20));
            continue;
        }
        if status < 0 {
            return Vec::new();
        }
        // SYSTEM_HANDLE_INFORMATION_EX: { NumberOfHandles, Reserved, Handles[] }
        let count = buf[0] as usize;
        let max = (size - 16) / std::mem::size_of::<HandleEntry>();
        let first = unsafe { (buf.as_ptr() as *const u8).add(16) as *const HandleEntry };
        return (0..count.min(max))
            .map(|i| unsafe { ptr::read_unaligned(first.add(i)) })
            .collect();
    }
}

/// Object type index of "File" on this system, found by locating a file handle we opened ourselves.
fn file_type_index(own_pid: usize) -> Option<(u16, Vec<HandleEntry>)> {
    let exe = std::env::current_exe().ok()?;
    let path = wide(&exe.to_string_lossy());
    let probe = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_ALL,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if probe == INVALID_HANDLE_VALUE || probe.is_null() {
        return None;
    }
    let entries = snapshot_handles();
    unsafe { CloseHandle(probe) };
    let idx = entries
        .iter()
        .find(|e| e.pid == own_pid && e.handle == probe as usize)?
        .object_type_index;
    Some((idx, entries))
}

fn query_object_name(h: usize) -> Option<String> {
    let mut buf = vec![0u64; 512];
    let mut ret: u32 = 0;
    let status = unsafe {
        NtQueryObject(
            h as Handle,
            OBJECT_NAME_INFORMATION,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * 8) as u32,
            &mut ret,
        )
    };
    if status < 0 {
        return None;
    }
    // UNICODE_STRING { Length: u16, MaximumLength: u16, (pad), Buffer: *const u16 }
    let len_bytes = (buf[0] & 0xFFFF) as usize;
    let text = buf[1] as *const u16;
    if len_bytes == 0 || text.is_null() {
        return None;
    }
    let chars = unsafe { std::slice::from_raw_parts(text, len_bytes / 2) };
    Some(String::from_utf16_lossy(chars))
}

/// Runs name queries on a worker thread so one blocking handle cannot hang the power-off.
struct NameQuerier {
    tx: Sender<usize>,
    rx: Receiver<Option<String>>,
}

impl NameQuerier {
    fn new() -> Self {
        let (tx, worker_rx) = mpsc::channel::<usize>();
        let (worker_tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for h in worker_rx {
                if worker_tx.send(query_object_name(h)).is_err() {
                    break;
                }
            }
        });
        Self { tx, rx }
    }

    /// `Err(())` means the query timed out; the worker is stuck and must be replaced.
    fn query(&self, h: usize) -> Result<Option<String>, ()> {
        self.tx.send(h).map_err(|_| ())?;
        self.rx.recv_timeout(NAME_QUERY_TIMEOUT).map_err(|_| ())
    }
}

fn names_match(handle_name: &str, device_names: &[String]) -> bool {
    device_names.iter().any(|d| {
        handle_name.eq_ignore_ascii_case(d)
            || (handle_name.len() > d.len()
                && handle_name.as_bytes()[d.len()] == b'\\'
                && handle_name[..d.len()].eq_ignore_ascii_case(d))
    })
}

/// Closes every handle, in any process (ours included), that refers to one of `device_names`
/// (kernel device object names such as `\Device\0000009a`). Returns how many were closed.
pub fn close_device_handles(device_names: &[String]) -> usize {
    if device_names.is_empty() {
        return 0;
    }
    enable_debug_privilege();

    let own_pid = unsafe { GetCurrentProcessId() } as usize;
    let Some((file_type, entries)) = file_type_index(own_pid) else {
        return 0;
    };

    let current = unsafe { GetCurrentProcess() };
    let mut processes: HashMap<usize, Handle> = HashMap::new();
    let mut querier = NameQuerier::new();
    let mut closed = 0;

    for e in entries.iter().filter(|e| e.object_type_index == file_type && e.pid > SYSTEM_PID) {
        let process = if e.pid == own_pid {
            current
        } else {
            *processes
                .entry(e.pid)
                .or_insert_with(|| unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, e.pid as u32) })
        };
        if process.is_null() {
            continue;
        }

        let mut dup: Handle = ptr::null_mut();
        let ok = unsafe {
            DuplicateHandle(process, e.handle as Handle, current, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS)
        };
        if ok == 0 {
            continue;
        }

        let name = match querier.query(dup as usize) {
            Ok(name) => {
                unsafe { CloseHandle(dup) };
                name
            }
            Err(()) => {
                // The stuck worker still uses `dup`; leave it to that thread and start a new one.
                querier = NameQuerier::new();
                continue;
            }
        };

        if name.is_some_and(|n| names_match(&n, device_names)) {
            let ok = unsafe {
                DuplicateHandle(
                    process,
                    e.handle as Handle,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    DUPLICATE_CLOSE_SOURCE,
                )
            };
            if ok != 0 {
                closed += 1;
            }
        }
    }

    for (_, p) in processes {
        if !p.is_null() {
            unsafe { CloseHandle(p) };
        }
    }
    closed
}

#[cfg(test)]
mod tests {
    use super::names_match;

    #[test]
    fn matches_device_and_sub_paths_only() {
        let devs = vec![r"\Device\0000009a".to_string()];
        assert!(names_match(r"\Device\0000009a", &devs));
        assert!(names_match(r"\device\0000009A\KBD", &devs));
        assert!(!names_match(r"\Device\0000009ab", &devs));
        assert!(!names_match(r"\Device\00000099", &devs));
    }
}
