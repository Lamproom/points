//! A folder's files changing, from inotify: WirePlumber's state files,
//! which it saves by writing a new file and renaming it over the old one.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Calls `changed` with each file name written or moved into `dir`, until
/// the watch fails. Returns why it stopped.
pub fn dir(dir: &Path, mut changed: impl FnMut(&str)) -> String {
    let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
        return "a folder name with a NUL".into();
    };
    // SAFETY: plain syscalls on a descriptor this function owns.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_CLOEXEC);
        if fd < 0 {
            return format!("inotify: {}", std::io::Error::last_os_error());
        }
        let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_DELETE;
        if libc::inotify_add_watch(fd, path.as_ptr(), mask) < 0 {
            let e = std::io::Error::last_os_error();
            libc::close(fd);
            return format!("cannot watch {}: {e}", dir.display());
        }
        let mut buf = [0u8; 4096];
        loop {
            let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
            if n <= 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                libc::close(fd);
                return format!("inotify read: {e}");
            }
            let mut at = 0usize;
            let head = std::mem::size_of::<libc::inotify_event>();
            while at + head <= n as usize {
                let ev = buf
                    .as_ptr()
                    .add(at)
                    .cast::<libc::inotify_event>()
                    .read_unaligned();
                let name_at = at + head;
                let len = ev.len as usize;
                let raw = &buf[name_at..(name_at + len).min(n as usize)];
                let name = raw.split(|b| *b == 0).next().unwrap_or_default();
                changed(&String::from_utf8_lossy(name));
                at = name_at + len;
            }
        }
    }
}
