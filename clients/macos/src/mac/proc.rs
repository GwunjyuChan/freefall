//! Process identity: the kernel start time pins a pid to one process (a pid
//! alone can be reused). Same as the Swift client's `ProcessIdentity.of`.

use freefall_client_core::privacy::ProcessProbe;

fn bsdinfo(pid: u32) -> Option<libc::proc_bsdinfo> {
    let pid = i32::try_from(pid).ok()?;
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` is a writable proc_bsdinfo of `size` bytes.
    let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (n == size && info.pbi_pid as i32 == pid).then_some(info)
}

/// Start time in microseconds since the epoch, or None when no process has
/// that pid.
pub fn start_time(pid: u32) -> Option<u64> {
    let info = bsdinfo(pid)?;
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// The executable's path.
pub fn path(pid: u32) -> Option<String> {
    let pid = i32::try_from(pid).ok()?;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for its whole length.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok()
}

pub fn own_pid() -> u32 {
    std::process::id()
}

pub struct DarwinProbe;

impl ProcessProbe for DarwinProbe {
    fn start_time(&self, pid: u32) -> Option<u64> {
        start_time(pid)
    }
}
