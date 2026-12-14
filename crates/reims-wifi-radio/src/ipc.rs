//! The SEQPACKET socket toward QEMU: the helper listens, QEMU's `reims-wlan-pci`
//! connects once per VM boot, and one message is one datagram in both directions.

use anyhow::{Context, Result};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::RawFd;
use std::path::Path;

/// A bound listening socket.
pub struct Listener {
    fd: RawFd,
    #[allow(dead_code)]
    path: std::path::PathBuf,
}

/// An accepted connection to one QEMU.
pub struct Conn {
    fd: RawFd,
}

impl Listener {
    /// Whether something is listening at `path`: a connect that lands, or would block
    /// on a full backlog, means a live helper. Only ECONNREFUSED (a stale socket file)
    /// and ENOENT (none there) mean free; every other error counts as live too - the
    /// caller would rather refuse to start than delete another helper's radio from
    /// under it.
    pub fn probe(path: &Path) -> bool {
        let p = path.as_os_str().as_encoded_bytes();
        if p.len() >= 108 {
            return true; // cannot tell; refuse rather than guess
        }
        let fd =
            unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return true;
        }
        let mut a: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        a.sun_family = libc::AF_UNIX as u16;
        for (d, s) in a.sun_path.iter_mut().zip(p) {
            *d = *s as libc::c_char;
        }
        let rc = unsafe {
            libc::connect(
                fd,
                std::ptr::addr_of!(a).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_un>() as u32,
            )
        };
        let live = if rc == 0 {
            true // a listener answered
        } else {
            !matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECONNREFUSED) | Some(libc::ENOENT)
            )
        };
        unsafe { libc::close(fd) };
        live
    }

    /// Binds `path`, replacing a stale socket file from a crashed run (a live listener
    /// fails the bind with EADDRINUSE and is left alone).
    pub fn bind(path: &Path) -> Result<Self> {
        let fd =
            unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("socket(SEQPACKET)");
        }
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as u16;
        let p = path.as_os_str().as_encoded_bytes();
        if p.len() >= 108 {
            unsafe { libc::close(fd) };
            anyhow::bail!("socket path too long: {}", path.display());
        }
        for (d, s) in addr.sun_path.iter_mut().zip(p) {
            *d = *s as libc::c_char;
        }
        let rc = unsafe {
            libc::bind(
                fd,
                std::ptr::addr_of!(addr).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_un>() as u32,
            )
        };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            if e.raw_os_error() != Some(libc::EADDRINUSE) {
                return Err(e).with_context(|| format!("bind {}", path.display()));
            }
            // EADDRINUSE: either a live helper (refuse) or a socket file left by a
            // crashed one (reclaim). A SEQPACKET connect answers which.
            if Self::probe(path) {
                return Err(std::io::Error::from_raw_os_error(libc::EADDRINUSE)).with_context(
                    || format!("{} in use; another radio helper is running", path.display()),
                );
            }
            std::fs::remove_file(path).ok();
            let rc = unsafe {
                libc::bind(
                    fd,
                    std::ptr::addr_of!(addr).cast::<libc::sockaddr>(),
                    std::mem::size_of::<libc::sockaddr_un>() as u32,
                )
            };
            if rc < 0 {
                let e = std::io::Error::last_os_error();
                unsafe { libc::close(fd) };
                return Err(e).context("bind(retry)");
            }
        }
        // QEMU connects as the same user; 0600 keeps other users out of the frame path.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).ok();
        if unsafe { libc::listen(fd, 1) } < 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(e).context("listen");
        }
        Ok(Self {
            fd,
            path: path.to_path_buf(),
        })
    }

    /// The listening fd, for the poll loop.
    pub fn fd(&self) -> RawFd {
        self.fd
    }

    /// Accepts QEMU's connection. One VM per helper, so backlog 1 and one live client;
    /// a reconnect after a guest reboot just replaces the old fd.
    pub fn accept(&self) -> Result<Conn> {
        let fd = unsafe { libc::accept(self.fd, std::ptr::null_mut(), std::ptr::null_mut()) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("accept");
        }
        // SEQPACKET send/recv with MSG_DONTWAIT is the nonblocking form we poll on.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        Ok(Conn { fd })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
        std::fs::remove_file(&self.path).ok();
    }
}

impl Conn {
    pub fn fd(&self) -> RawFd {
        self.fd
    }

    /// Sends one whole message. A full peer queue returns `Err(WAGAIN)`; the caller
    /// drops the frame (a stall must never block the radio side).
    pub fn send(&self, msg: &[u8]) -> Result<(), std::io::Error> {
        let rc = unsafe { libc::send(self.fd, msg.as_ptr().cast(), msg.len(), libc::MSG_DONTWAIT) };
        if rc < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Receives one message; `Ok(None)` on peer close (the guest shut down or QEMU
    /// exited), errors otherwise. A nonblocking read with no data yields WouldBlock
    /// mapped to an empty read, which the poll loop only does after POLLRDNORM.
    pub fn recv(&self, buf: &mut [u8]) -> Result<Option<usize>, std::io::Error> {
        let n = unsafe {
            libc::recv(
                self.fd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if n == 0 {
            return Ok(None);
        }
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EAGAIN) {
                return Ok(Some(0));
            }
            return Err(e);
        }
        Ok(Some(n as usize))
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}
