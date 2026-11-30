//! Exact per-connection TCP byte counts from the kernel, through netlink's
//! socket-diagnostics interface (NETLINK_SOCK_DIAG, the same one `ss` uses).
//!
//! `tcp_bytes()` lists every TCP socket on the machine with its inode and the
//! bytes it has received + sent (tcpi_bytes_received + tcpi_bytes_acked; the
//! kernel counts the SYN as one acked byte, so a connection starts at 1).
//! `inodes_of_group()` finds the sockets owned by one process group, so the
//! download's own traffic can be counted exactly.
//!
//! Struct sizes and offsets below were checked against this system's kernel
//! headers (linux/inet_diag.h, linux/tcp.h). Every length is checked before
//! reading, so a shorter structure from another kernel is skipped, not misread.
//! All unsafe code in the program is in this file.

use std::collections::HashMap;
use std::io;

const NETLINK_SOCK_DIAG: i32 = 4;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_DUMP: u16 = 0x300;
const INET_DIAG_INFO: u16 = 2;

const NLMSG_HDR: usize = 16; // struct nlmsghdr
const REQ_V2: usize = 56; // struct inet_diag_req_v2
const DIAG_MSG: usize = 72; // struct inet_diag_msg
const INODE_OFF: usize = 68; // inet_diag_msg.idiag_inode
const BYTES_ACKED_OFF: usize = 120; // tcp_info.tcpi_bytes_acked
const BYTES_RECEIVED_OFF: usize = 128; // tcp_info.tcpi_bytes_received

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// A netlink socket that closes itself.
struct Fd(i32);
impl Drop for Fd {
    fn drop(&mut self) {
        // SAFETY: we own this descriptor and close it exactly once.
        unsafe { libc::close(self.0) };
    }
}

/// inode -> total bytes moved (received + sent) for every TCP socket.
pub fn tcp_bytes() -> io::Result<HashMap<u64, u64>> {
    // SAFETY: plain socket(2) call; the result is checked.
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, NETLINK_SOCK_DIAG) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = Fd(fd);
    let mut out = HashMap::new();
    for (seq, family) in [(1u32, libc::AF_INET as u8), (2, libc::AF_INET6 as u8)] {
        dump(&fd, seq, family, &mut out)?;
    }
    Ok(out)
}

fn dump(fd: &Fd, seq: u32, family: u8, out: &mut HashMap<u64, u64>) -> io::Result<()> {
    // nlmsghdr + inet_diag_req_v2 (id left zero = all sockets)
    let mut req = [0u8; NLMSG_HDR + REQ_V2];
    req[0..4].copy_from_slice(&((NLMSG_HDR + REQ_V2) as u32).to_ne_bytes());
    req[4..6].copy_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    req[6..8].copy_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    req[8..12].copy_from_slice(&seq.to_ne_bytes());
    req[NLMSG_HDR] = family;
    req[NLMSG_HDR + 1] = libc::IPPROTO_TCP as u8;
    req[NLMSG_HDR + 2] = 1 << (INET_DIAG_INFO - 1); // ask for tcp_info
    req[NLMSG_HDR + 4..NLMSG_HDR + 8].copy_from_slice(&u32::MAX.to_ne_bytes()); // all states

    // SAFETY: zeroed sockaddr_nl with only the family set; pid 0 = kernel.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as u16;
    // SAFETY: buffer and address are valid for the lengths given.
    let sent = unsafe {
        libc::sendto(
            fd.0,
            req.as_ptr().cast(),
            req.len(),
            0,
            (&addr as *const libc::sockaddr_nl).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as u32,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }

    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // SAFETY: buf is valid for buf.len() bytes.
        let n = unsafe { libc::recv(fd.0, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let data = &buf[..n as usize];
        let mut off = 0;
        while off + NLMSG_HDR <= data.len() {
            let len = u32_at(data, off).unwrap_or(0) as usize;
            let ty = u16_at(data, off + 4).unwrap_or(0);
            if len < NLMSG_HDR || off + len > data.len() {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "malformed netlink message"));
            }
            match ty {
                NLMSG_DONE => return Ok(()),
                NLMSG_ERROR => {
                    let code = u32_at(data, off + NLMSG_HDR).map(|c| c as i32).unwrap_or(0);
                    return if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(-code)) };
                }
                SOCK_DIAG_BY_FAMILY => {
                    if let Some((inode, bytes)) = parse(&data[off + NLMSG_HDR..off + len]) {
                        out.insert(inode, bytes);
                    }
                }
                _ => {}
            }
            off += align4(len);
        }
    }
}

/// One inet_diag_msg + attributes -> (inode, received + sent).
fn parse(msg: &[u8]) -> Option<(u64, u64)> {
    if msg.len() < DIAG_MSG {
        return None;
    }
    let inode = u32_at(msg, INODE_OFF)? as u64;
    let mut off = DIAG_MSG;
    while off + 4 <= msg.len() {
        let len = u16_at(msg, off)? as usize;
        let ty = u16_at(msg, off + 2)?;
        if len < 4 || off + len > msg.len() {
            return None;
        }
        if ty == INET_DIAG_INFO {
            let info = &msg[off + 4..off + len];
            let bytes = u64_at(info, BYTES_ACKED_OFF)? + u64_at(info, BYTES_RECEIVED_OFF)?;
            return Some((inode, bytes));
        }
        off += align4(len);
    }
    None
}

/// Socket inodes (of any kind) held open by any process whose process group
/// is `pgid` (pacman and its download helper, which may run as another user).
/// Callers look these up in `tcp_bytes()`, so non-TCP sockets drop out.
/// Each socket appears once: a child process inherits its parent's open
/// sockets, and counting a shared one twice would double our own traffic.
pub fn inodes_of_group(pgid: u32) -> Vec<u64> {
    let mut inodes = vec![];
    let Ok(procs) = std::fs::read_dir("/proc") else { return inodes };
    for e in procs.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().filter(|s| s.bytes().all(|b| b.is_ascii_digit())) else { continue };
        if process_group(pid) != Some(pgid) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        for fd in fds.flatten() {
            if let Ok(target) = std::fs::read_link(fd.path()) {
                let t = target.to_string_lossy();
                if let Some(n) = t.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']'))
                    && let Ok(i) = n.parse()
                {
                    inodes.push(i);
                }
            }
        }
    }
    inodes.sort_unstable();
    inodes.dedup();
    inodes
}

fn process_group(pid: &str) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // fields after "(comm)": state ppid pgrp ...
    stat.rsplit_once(')')?.1.split_whitespace().nth(2)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::time::Duration;

    /// Kernel counters update when ACKs arrive, a moment after the data:
    /// poll (up to 2 s) until the socket shows `want`, then return what it shows.
    fn settled(inode: u64, want: u64) -> Option<u64> {
        let mut last = None;
        for _ in 0..40 {
            last = tcp_bytes().unwrap().get(&inode).copied();
            if last == Some(want) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        last
    }

    fn inode_of(fd: i32) -> u64 {
        std::fs::metadata(format!("/proc/self/fd/{fd}")).unwrap().ino()
    }

    #[test]
    fn counts_the_exact_bytes_of_a_real_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let payload = vec![7u8; 300_000];
        let h = std::thread::spawn(move || {
            let mut got = vec![0u8; 300_000];
            server.read_exact(&mut got).unwrap();
            server.write_all(&[1u8; 1000]).unwrap();
            server
        });
        client.write_all(&payload).unwrap();
        let mut back = [0u8; 1000];
        client.read_exact(&mut back).unwrap();
        let _server = h.join().unwrap();

        tcp_bytes().expect("netlink sock_diag should work as a normal user");
        // sent 300 000 (acked) + received 1000, +1 because the kernel counts
        // the connection handshake (SYN) as one acked byte.
        let bytes = settled(inode_of(client.as_raw_fd()), 301_000 + 1);
        assert_eq!(bytes, Some(301_000 + 1), "exact byte count from the kernel");
    }

    #[test]
    fn finds_sockets_of_a_child_process_group() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // A child in its own group holding a connection, like pacman's helper.
        let mut child = Command::new("bash")
            .args(["-c", &format!("exec 3<>/dev/tcp/127.0.0.1/{port}; head -c 50000 /dev/zero >&3; sleep 5")])
            .stdin(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let mut got = vec![0u8; 50_000];
        server.read_exact(&mut got).unwrap();
        // Only TCP sockets count (that is what the meter looks up). bash holds
        // the connection and its `sleep` inherits it: one socket, two
        // processes, listed once.
        let mut inodes = vec![];
        for _ in 0..40 {
            let tcp = tcp_bytes().unwrap();
            inodes = inodes_of_group(child.id()).into_iter().filter(|i| tcp.contains_key(i)).collect();
            if !inodes.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(inodes.len(), 1, "the child's one TCP socket, listed once: {inodes:?}");
        assert_eq!(settled(inodes[0], 50_000 + 1), Some(50_000 + 1), "its exact bytes (+1 for the SYN)");
        // Stop the whole group: bash's `sleep` would otherwise outlive the test.
        let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", child.id())]).status();
        let _ = child.wait();
    }
}
