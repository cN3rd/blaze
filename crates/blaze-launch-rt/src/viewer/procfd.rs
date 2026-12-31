//! The facts `/api/resources` answers, asked of the kernel in this process: on macOS libproc
//! (`proc_pidinfo(PROC_PIDLISTFDS)` sized by its own first call, then `proc_pidfdinfo` per
//! descriptor, `PROC_PIDFDSOCKETINFO` for a socket and `PROC_PIDFDVNODEPATHINFO` for a vnode),
//! on Linux `/proc/<pid>/fd` and `/proc/<pid>/net/{tcp,tcp6,udp,udp6}`. No process is
//! started. A refusal is the call, the pid and the errno ([`ResourcesError`]); a descriptor
//! closed between the list and its own call is not one (it is no longer open), and nothing
//! else is passed over.

use rustix::io::Errno;

use super::resources::{Refused, Resources, ResourcesError};

/// `call` refused for process `pid` with `errno`.
fn refused(call: &'static str, pid: u32, errno: Errno) -> ResourcesError {
    let refused = if matches!(errno, Errno::SRCH | Errno::NOENT) {
        Refused::Gone
    } else if matches!(errno, Errno::PERM | Errno::ACCESS) {
        Refused::Denied
    } else {
        Refused::Failed
    };
    ResourcesError { call, pid, errno: errno.raw_os_error() as u16, name: "OS error", refused }
}

/// Process `pid`'s descriptors, sockets and open files (none asked for pid 0).
pub(super) fn gather(pid: u32) -> Result<Resources, ResourcesError> {
    let mut facts = Resources::new_in(pid);
    if pid == 0 {
        return Ok(facts);
    }
    let raw = i32::try_from(pid).map_err(|_| refused("the query's pid", pid, Errno::SRCH))?;
    gather_os(raw, &mut facts)?;
    Ok(facts)
}

#[cfg(target_os = "macos")]
mod macos_procfd {
    use libc::{self, proc_fdinfo};
    use rustix::io::Errno;
    use std::vec::Vec;

    use super::super::resources::{End, Ip, Proto, Socket, TcpState};
    use super::{Resources, ResourcesError, refused};

    fn error() -> Errno {
        Errno::from_raw_os_error(
            std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
        )
    }

    fn word(bytes: &[u8], offset: usize) -> i32 {
        i32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn answer<const N: usize>(pid: i32, fd: i32, flavor: i32) -> Result<[u64; N], Errno> {
        let mut data = [0u64; N];
        let size = i32::try_from(core::mem::size_of_val(&data)).map_err(|_| Errno::OVERFLOW)?;
        let got = unsafe { libc::proc_pidfdinfo(pid, fd, flavor, data.as_mut_ptr().cast(), size) };
        if got == size {
            Ok(data)
        } else if got <= 0 {
            Err(error())
        } else {
            Err(Errno::INVAL)
        }
    }

    /// An `in_port_t` in network order in the low 16 bits of an `int`.
    fn port(raw: i32) -> u16 {
        u16::try_from(raw & 0xFFFF).map(u16::from_be).unwrap_or(0)
    }

    /// The socket `info` is, if it is a TCP or UDP one over IP.
    fn socket(info: &[u64; 99]) -> Option<Socket> {
        // socket_fdinfo is 24-byte proc_fileinfo followed by 768-byte socket_info.
        let bytes = unsafe { core::slice::from_raw_parts(info.as_ptr().cast::<u8>(), 792) };
        let family = word(bytes, 184);
        if family != libc::AF_INET && family != libc::AF_INET6 {
            return None;
        }
        let proto = match word(bytes, 180) {
            libc::IPPROTO_TCP => Proto::Tcp,
            libc::IPPROTO_UDP => Proto::Udp,
            _ => return None,
        };
        let kind = word(bytes, 256);
        if kind != 1 && kind != 2 {
            return None;
        }
        let v4 = bytes[288] & 1 != 0;
        let ip = |bytes: [u8; 16]| match bytes {
            [.., a, b, c, d] if v4 => Ip::V4([a, b, c, d]),
            bytes => Ip::V6(bytes),
        };
        let state = match proto {
            Proto::Tcp if kind == 2 => TcpState::from_darwin(word(bytes, 344)),
            Proto::Tcp => None,
            Proto::Udp => None,
        };
        let addr = |at| bytes[at..at + 16].try_into().unwrap();
        Some(Socket {
            proto,
            local: End { ip: ip(addr(312)), port: port(word(bytes, 268)) },
            remote: End { ip: ip(addr(296)), port: port(word(bytes, 264)) },
            state,
        })
    }

    pub(super) fn gather_os<'a>(raw: i32, facts: &mut Resources) -> Result<(), ResourcesError> {
        let pid = facts.pid;
        let listed = "proc_pidinfo(PROC_PIDLISTFDS)";
        // The list's room from libproc's own first answer (the table and 20 spare); a descriptor
        // opened between the two calls past the spare is not listed, as with any snapshot.
        let size = core::mem::size_of::<proc_fdinfo>();
        unsafe { *libc::__error() = 0 };
        let listed_bytes =
            unsafe { libc::proc_pidinfo(raw, libc::PROC_PIDLISTFDS, 0, core::ptr::null_mut(), 0) };
        if listed_bytes <= 0 {
            return Err(refused(listed, pid, error()));
        }
        if listed_bytes as usize % size != 0 {
            return Err(refused(listed, pid, Errno::INVAL));
        }
        let room = (listed_bytes as usize / size).saturating_add(20);
        let bytes = room
            .checked_mul(size)
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| refused(listed, pid, Errno::OVERFLOW))?;
        {
            let mut fds = Vec::from_iter(
                core::iter::repeat_with(|| unsafe { core::mem::zeroed::<proc_fdinfo>() })
                    .take(room),
            );
            unsafe { *libc::__error() = 0 };
            let got = unsafe {
                libc::proc_pidinfo(
                    raw,
                    libc::PROC_PIDLISTFDS,
                    0,
                    fds.as_mut_slice().as_mut_ptr().cast(),
                    bytes,
                )
            };
            if got < 0 {
                return Err(refused(listed, pid, error()));
            }
            if got == 0 && error().raw_os_error() != 0 {
                return Err(refused(listed, pid, error()));
            }
            if got > bytes || got as usize % size != 0 {
                return Err(refused(listed, pid, Errno::INVAL));
            }
            fds.truncate(got as usize / size);
            for fd in fds.as_slice().iter() {
                facts.fd_count = facts.fd_count.saturating_add(1);
                match fd.proc_fdtype {
                    x if x == libc::PROX_FDTYPE_SOCKET as u32 && facts.wants_socket() => {
                        match answer::<99>(raw, fd.proc_fd, 3) {
                            Ok(info) => {
                                if let Some(socket) = socket(&info) {
                                    facts.push_socket(socket);
                                }
                            }
                            Err(Errno::BADF) => {}
                            Err(errno) => {
                                return Err(refused(
                                    "proc_pidfdinfo(PROC_PIDFDSOCKETINFO)",
                                    pid,
                                    errno,
                                ));
                            }
                        }
                    }
                    x if x == libc::PROX_FDTYPE_VNODE as u32 && facts.wants_file() => {
                        match answer::<150>(raw, fd.proc_fd, 2) {
                            Ok(info) => {
                                let bytes = unsafe {
                                    core::slice::from_raw_parts(info.as_ptr().cast::<u8>(), 1200)
                                };
                                if word(bytes, 160) == 1 {
                                    let path = &bytes[176..];
                                    facts.push_file(
                                        &path[..path
                                            .iter()
                                            .position(|&byte| byte == 0)
                                            .unwrap_or(path.len())],
                                    );
                                }
                            }
                            Err(Errno::BADF) => {}
                            Err(errno) => {
                                return Err(refused(
                                    "proc_pidfdinfo(PROC_PIDFDVNODEPATHINFO)",
                                    pid,
                                    errno,
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
use macos_procfd::gather_os;

#[cfg(target_os = "linux")]
use core::fmt::Write as _;
#[cfg(target_os = "linux")]
use std::{fs, io, os::unix::ffi::OsStrExt};

#[cfg(target_os = "linux")]
use arrayvec::ArrayString;
use std::vec::Vec;

#[cfg(target_os = "linux")]
use super::resources::{FdLink, Proto, fd_link, proc_net_sockets};

/// The most bytes of one /proc/net table read (a table line is 150 bytes: 27k sockets).
#[cfg(target_os = "linux")]
const MOST_TABLE_BYTES: usize = 4 << 20;

#[cfg(target_os = "linux")]
fn io_refused(call: &'static str, pid: u32, error: &io::Error) -> ResourcesError {
    let errno = error.raw_os_error().map_or(Errno::INVAL, Errno::from_raw_os_error);
    refused(call, pid, errno)
}

#[cfg(target_os = "linux")]
fn gather_os(raw: i32, facts: &mut Resources) -> Result<(), ResourcesError> {
    {
        let pid = facts.pid;
        // A decimal i32 and the longest table name fit in this path.
        let mut path = ArrayString::<64>::new();
        if write!(path, "/proc/{raw}/fd").is_err() {
            return Err(refused("format proc fd path", pid, Errno::INVAL));
        }
        let listing = "opendir(/proc/<pid>/fd)";
        let entries =
            fs::read_dir(path.as_str()).map_err(|error| io_refused(listing, pid, &error))?;
        let mut links = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| io_refused(listing, pid, &error))?;
            let Some(fd) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            match fs::read_link(entry.path()) {
                Ok(target) => links.push((fd, <[_]>::to_vec(target.as_os_str().as_bytes()))),
                // Closed since the listing: no longer open.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_refused("readlink(/proc/<pid>/fd/<n>)", pid, &error)),
            }
        }
        links.as_mut_slice().sort_unstable_by_key(|&(fd, _)| fd);
        let mut wanted = Vec::new();
        for (_, target) in links.as_slice().iter() {
            if let FdLink::Socket(inode) = fd_link(target.as_slice()) {
                wanted.push(inode);
            }
        }
        wanted.as_mut_slice().sort_unstable();
        wanted.dedup();
        let mut sockets = Vec::new();
        if !wanted.as_slice().is_empty() {
            let tables: [(&str, &'static str, Proto, bool); 4] = [
                ("tcp", "read(/proc/<pid>/net/tcp)", Proto::Tcp, false),
                ("tcp6", "read(/proc/<pid>/net/tcp6)", Proto::Tcp, true),
                ("udp", "read(/proc/<pid>/net/udp)", Proto::Udp, false),
                ("udp6", "read(/proc/<pid>/net/udp6)", Proto::Udp, true),
            ];
            for (table, call, proto, v6) in tables {
                path.clear();
                if write!(path, "/proc/{raw}/net/{table}").is_err() {
                    return Err(refused("format proc net path", pid, Errno::INVAL));
                }
                let bytes = match super::read_bounded(path.as_str(), MOST_TABLE_BYTES) {
                    Ok(bytes) => bytes,
                    // A kernel without IPv6 has no `6` tables: no socket is in them.
                    Err(error) if error.kind() == io::ErrorKind::NotFound && v6 => continue,
                    Err(error) => return Err(io_refused(call, pid, &error)),
                };
                proc_net_sockets(bytes.as_slice(), proto, v6, wanted.as_slice(), &mut sockets)
                    .map_err(|_| refused(call, pid, Errno::INVAL))?;
            }
        }
        sockets.as_mut_slice().sort_unstable_by_key(|&(inode, _)| inode);
        for (_, target) in links.as_slice().iter() {
            facts.add_linux_fd(target.as_slice(), sockets.as_slice());
        }
        Ok(())
    }
}
