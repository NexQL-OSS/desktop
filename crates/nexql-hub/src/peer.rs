//! What the hub knows about the process on the other end of a socket.
//!
//! Everything here fails closed: `None` means "cannot tell", and the caller
//! refuses. Linux reads `/proc`. macOS asks the kernel through `libproc` and
//! `sysctl`. Other Unix systems are not supported.

use std::os::fd::RawFd;
use std::path::PathBuf;

/// A process as it was at one moment. The start time tells a process from a
/// later one with the same number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Process {
    pub pid: i32,
    started: u64,
}

impl Process {
    /// `None` when `pid` has gone, or only its exit status is left.
    pub fn find(pid: i32) -> Option<Self> {
        let started = sys::started(pid)?;
        Some(Self { pid, started })
    }

    pub fn is_running(&self) -> bool {
        Self::find(self.pid) == Some(*self)
    }
}

pub(crate) use sys::{command_line, effective_uid, exe_path, parent_pid, peer_pid, supported};

#[cfg(target_os = "linux")]
mod sys {
    use super::*;

    pub fn supported() -> bool {
        std::path::Path::new("/proc/self/status").exists()
    }

    /// `SO_PEERCRED`, fixed by the kernel when the process connected.
    pub fn peer_pid(_fd: RawFd, from_cred: Option<i32>) -> Option<i32> {
        from_cred
    }

    pub fn effective_uid() -> u32 {
        // Without a `libc` dependency on Linux.
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
                line.split_whitespace().nth(1)?.parse().ok()
            })
            .unwrap_or(0)
    }

    pub fn parent_pid(pid: i32) -> Option<i32> {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        status
            .lines()
            .find_map(|l| l.strip_prefix("PPid:"))?
            .trim()
            .parse()
            .ok()
    }

    pub fn started(pid: i32) -> Option<u64> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name, in brackets, may itself hold spaces and brackets.
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
        if matches!(fields.next()?, "Z" | "X") {
            return None;
        }
        // Field 22 of the file; the state read above was field 3.
        fields.nth(18)?.parse().ok()
    }

    pub fn exe_path(pid: i32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }

    pub fn command_line(pid: i32) -> Vec<String> {
        std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|raw| {
                raw.split(|b| *b == 0)
                    .filter(|a| !a.is_empty())
                    .map(|a| String::from_utf8_lossy(a).into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::os::unix::ffi::OsStringExt as _;

    use super::*;

    pub fn supported() -> bool {
        true
    }

    /// `LOCAL_PEERPID`: the process that last used the other end. Not
    /// `LOCAL_PEEREPID`, which names whoever a socket was delegated for.
    pub fn peer_pid(fd: RawFd, _from_cred: Option<i32>) -> Option<i32> {
        let mut pid: libc::pid_t = 0;
        let mut len = size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: `pid` and `len` are valid for writes of the size given.
        let done = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&raw mut pid).cast(),
                &raw mut len,
            )
        };
        (done == 0 && pid > 0).then_some(pid)
    }

    pub fn effective_uid() -> u32 {
        // SAFETY: takes nothing and cannot fail.
        unsafe { libc::geteuid() }
    }

    fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
        // SAFETY: the structure is plain numbers, for which zero is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is valid for writes of `size` bytes.
        let read = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        (read == size).then_some(info)
    }

    pub fn parent_pid(pid: i32) -> Option<i32> {
        i32::try_from(bsd_info(pid)?.pbi_ppid).ok()
    }

    pub fn started(pid: i32) -> Option<u64> {
        let info = bsd_info(pid)?;
        (info.pbi_status != libc::SZOMB)
            .then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
    }

    pub fn exe_path(pid: i32) -> Option<PathBuf> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: `buf` is valid for writes of its length.
        let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        buf.truncate(usize::try_from(len).ok().filter(|&n| n > 0)?);
        Some(std::ffi::OsString::from_vec(buf).into())
    }

    pub fn command_line(pid: i32) -> Vec<String> {
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut size = 0usize;
        // SAFETY: a null buffer asks only for the size.
        let sized = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if sized != 0 || size == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; size];
        // SAFETY: `buf` is valid for writes of `size` bytes.
        let read = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if read != 0 {
            return Vec::new();
        }
        buf.truncate(size);
        super::parse_procargs(&buf)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod sys {
    use super::*;

    pub fn supported() -> bool {
        false
    }
    pub fn peer_pid(_fd: RawFd, _from_cred: Option<i32>) -> Option<i32> {
        None
    }
    pub fn effective_uid() -> u32 {
        // SAFETY: takes nothing and cannot fail.
        unsafe { libc::geteuid() }
    }
    pub fn parent_pid(_pid: i32) -> Option<i32> {
        None
    }
    pub fn started(_pid: i32) -> Option<u64> {
        None
    }
    pub fn exe_path(_pid: i32) -> Option<PathBuf> {
        None
    }
    pub fn command_line(_pid: i32) -> Vec<String> {
        Vec::new()
    }
}

/// The argument list out of a macOS `KERN_PROCARGS2` answer: the count, the
/// executable's path, padding, then the arguments, each ending in a NUL.
#[cfg(any(target_os = "macos", test))]
fn parse_procargs(raw: &[u8]) -> Vec<String> {
    let Some((count, rest)) = raw.split_first_chunk::<4>() else {
        return Vec::new();
    };
    let count = usize::try_from(i32::from_ne_bytes(*count)).unwrap_or(0);
    let Some(path_end) = rest.iter().position(|&b| b == 0) else {
        return Vec::new();
    };
    let rest = &rest[path_end..];
    let start = rest.iter().position(|&b| b != 0).unwrap_or(rest.len());
    rest[start..]
        .split(|&b| b == 0)
        .take(count)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_macos_argument_block_gives_the_arguments_only() {
        let mut raw = 3i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(
            b"/Apps/nexql-desktop\0\0\0\0nexql-desktop\0attach\0--socket\0HOME=/x\0",
        );
        assert_eq!(
            parse_procargs(&raw),
            ["nexql-desktop", "attach", "--socket"]
        );
        assert!(parse_procargs(&raw[..3]).is_empty());
        assert!(parse_procargs(&[1, 0, 0, 0, b'x']).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_ended_process_is_not_running_even_before_it_is_collected() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let process = Process::find(child.id() as i32).unwrap();
        assert!(process.is_running());
        child.kill().unwrap();
        // A zombie still has its `/proc` entry.
        for _ in 0..100 {
            if !process.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!process.is_running());
        child.wait().unwrap();
    }
}
