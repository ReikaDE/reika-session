// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! System calls: the connection to the compositor, processes that cannot
//! be mistaken for others, signals, and waiting.

use std::{
    ffi::c_int,
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
    sync::atomic::{AtomicI32, Ordering},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::wire;

fn check(result: c_int) -> io::Result<c_int> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        value => Ok(value),
    }
}

/// A connection that keeps messages apart. Both ends are closed on exec.
pub fn socket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds: [RawFd; 2] = [-1; 2];
    let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
    // Safety: room for two descriptors, which nothing else owns.
    unsafe {
        check(libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()))?;
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

/// Whether programs started from now on have this descriptor.
pub fn keep_on_exec(fd: RawFd, keep: bool) -> io::Result<()> {
    let flags = if keep { 0 } else { libc::FD_CLOEXEC };
    // Safety: a plain flag change.
    check(unsafe { libc::fcntl(fd, libc::F_SETFD, flags) }).map(drop)
}

pub enum Received {
    Message(Vec<u8>),
    TooLong,
    Nothing,
    Closed,
}

pub fn receive(socket: &OwnedFd) -> io::Result<Received> {
    let fd = socket.as_raw_fd();
    let mut buffer = vec![0u8; wire::MAX];
    let flags = libc::MSG_DONTWAIT | libc::MSG_TRUNC;
    // Safety: the buffer is valid for its length. With `MSG_TRUNC`, the
    // result is the message's length, which may be more than that.
    let len = unsafe { libc::recv(fd, buffer.as_mut_ptr().cast(), buffer.len(), flags) };
    if len < 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(Received::Nothing),
            io::ErrorKind::ConnectionReset => Ok(Received::Closed),
            _ => Err(error),
        };
    }
    let len = len as usize;
    if len > buffer.len() {
        return Ok(Received::TooLong);
    }
    if len == 0 {
        // Closed, or an empty message.
        let mut poll = [poll_fd(fd, libc::POLLRDHUP)];
        wait(&mut poll, Some(Duration::ZERO))?;
        if poll[0].revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0 {
            return Ok(Received::Closed);
        }
    }
    buffer.truncate(len);
    Ok(Received::Message(buffer))
}

pub fn send(socket: &OwnedFd, message: &[u8]) -> io::Result<()> {
    let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    // Safety: the message is valid for its length. Packets are sent whole.
    let sent = unsafe { libc::send(socket.as_raw_fd(), message.as_ptr().cast(), message.len(), flags) };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn poll_fd(fd: RawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

/// Waits until something happens (`revents`), or the time is over. A
/// negative descriptor is left out.
pub fn wait(fds: &mut [libc::pollfd], timeout: Option<Duration>) -> io::Result<()> {
    // Rounded up, so that a deadline has passed afterward.
    let timeout = timeout.map_or(-1, |t| {
        t.as_micros().div_ceil(1000).try_into().unwrap_or(c_int::MAX)
    });
    // Safety: valid `pollfd`s, and their number.
    match check(unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) }) {
        Err(e) if e.kind() != io::ErrorKind::Interrupted => Err(e),
        _ => Ok(()),
    }
}

/// A process. Numbers are used again, so its start time is part of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    start: u64,
}

impl Process {
    pub fn of(pid: u32) -> Option<Process> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name, in parentheses, can have any character.
        let start = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?;
        let start = start.parse().ok()?;
        Some(Process { pid, start })
    }

    /// Holds on to it, if it is still this process.
    pub fn open(&self) -> Option<Handle> {
        let pid = libc::pid_t::try_from(self.pid).ok()?;
        // Safety: returns a new descriptor, or an error.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        let fd = RawFd::try_from(fd).ok().filter(|fd| *fd >= 0)?;
        // Safety: nothing else owns it.
        let handle = Handle(unsafe { OwnedFd::from_raw_fd(fd) });
        // Only now is it sure which process the number belongs to.
        (Process::of(self.pid) == Some(*self)).then_some(handle)
    }
}

/// A pidfd. It is readable once the process has ended.
#[derive(Debug)]
pub struct Handle(OwnedFd);

impl Handle {
    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    fn signal(&self, signal: c_int) {
        let info = std::ptr::null::<libc::siginfo_t>();
        // Safety: only sends a signal. It fails if the process has ended.
        unsafe { libc::syscall(libc::SYS_pidfd_send_signal, self.fd(), signal, info, 0) };
    }

    /// Whether it ended in time.
    pub fn wait(&self, time: Duration) -> bool {
        let end = Instant::now() + time;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut poll = [poll_fd(self.fd(), libc::POLLIN)];
            if wait(&mut poll, Some(left)).is_err() || poll[0].revents != 0 {
                return poll[0].revents != 0;
            }
            if left.is_zero() {
                return false;
            }
        }
    }

    /// Asks it to end.
    pub fn ask(&self) {
        self.signal(libc::SIGTERM);
    }

    pub fn kill(&self) {
        self.signal(libc::SIGKILL);
    }

    /// Asks it to end, and kills it if it does not in time.
    pub fn end(&self, time: Duration) -> bool {
        self.ask();
        if self.wait(time) {
            return true;
        }
        self.kill();
        self.wait(Duration::from_secs(2));
        false
    }
}

const SIGNALS: [c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// The pipe's writing end, never closed once it is set.
static PIPE: AtomicI32 = AtomicI32::new(-1);

/// Only does what a signal handler may: write, and leave `errno` alone.
extern "C" fn handle_signal(signal: c_int) {
    let byte = signal as u8;
    // Safety: `errno` is this thread's own, and `byte` lives through the
    // write. A full pipe already says that there was a signal.
    unsafe {
        let errno = *libc::__errno_location();
        libc::write(PIPE.load(Ordering::Relaxed), (&raw const byte).cast(), 1);
        *libc::__errno_location() = errno;
    }
}

/// Signals that end the session arrive here. Programs it starts get the
/// default action (a signalfd would leave them blocked there).
pub struct Signals(File);

impl Signals {
    pub fn catch() -> io::Result<Signals> {
        let (reader, writer) = io::pipe()?;
        let (reader, writer) = (OwnedFd::from(reader), OwnedFd::from(writer));
        for fd in [&reader, &writer] {
            // Safety: plain flag changes on descriptors this function owns.
            check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) })?;
        }
        PIPE.store(writer.into_raw_fd(), Ordering::Relaxed);
        // Safety: `action` and `mask` are set up before they are used, and
        // the handler only does what a handler may.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handle_signal as extern "C" fn(c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            let mut mask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut mask);
            for signal in SIGNALS {
                check(libc::sigaction(signal, &action, std::ptr::null_mut()))?;
                libc::sigaddset(&mut mask, signal);
            }
            // Whatever started this may have blocked them.
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &mask, std::ptr::null_mut());
        }
        Ok(Signals(reader.into()))
    }

    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// Whether there was one since the last call.
    pub fn arrived(&mut self) -> bool {
        let mut any = false;
        while matches!(self.0.read(&mut [0; 16]), Ok(1..)) {
            any = true;
        }
        any
    }
}

/// Locks a file until it is closed, also by a crash. Without `block`,
/// false if another process has it.
pub fn lock(file: &File, block: bool) -> io::Result<bool> {
    let operation = if block {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    loop {
        // Safety: a valid descriptor.
        match check(unsafe { libc::flock(file.as_raw_fd(), operation) }) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Kills the process group of a child that was not waited for yet, so its
/// number still is its own.
pub fn kill_group(leader: u32) {
    if let Ok(group @ 2..) = libc::pid_t::try_from(leader) {
        // Safety: only sends a signal.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

/// For the sandbox's tests, and only in debug builds: dies after the step
/// that `REIKA_SESSION_CRASH_AFTER` names.
pub fn step(name: &str) {
    if cfg!(debug_assertions) && std::env::var_os("REIKA_SESSION_CRASH_AFTER").is_some_and(|s| s == name) {
        // Safety: only a signal, for this process.
        unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
    }
}

pub fn user_id() -> u32 {
    // Safety: it always succeeds.
    unsafe { libc::getuid() }
}

/// The user at the other end of a Unix socket.
pub fn peer_user(fd: RawFd) -> io::Result<u32> {
    let mut peer = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // Safety: `peer` and `len` are valid for the call to fill in.
    check(unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &raw mut len,
        )
    })?;
    Ok(peer.uid)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn an_old_process_number_is_not_used() {
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let process = Process::of(child.id()).unwrap();
        let other = Process {
            start: process.start + 1,
            ..process
        };
        assert!(other.open().is_none(), "another process with its number");
        let handle = process.open().unwrap();
        assert!(!handle.wait(Duration::ZERO));
        assert!(handle.end(Duration::from_secs(5)));
        child.wait().unwrap();
        assert!(process.open().is_none());
    }

    #[test]
    fn a_process_that_ignores_sigterm_is_killed() {
        let mut child = Command::new("sh")
            .args(["-c", "trap '' TERM; echo; while :; do sleep 0.05; done"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Once it wrote something, the trap is set.
        child.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
        let handle = Process::of(child.id()).unwrap().open().unwrap();
        assert!(!handle.end(Duration::from_millis(200)));
        assert!(handle.wait(Duration::ZERO));
        child.wait().unwrap();
    }

    #[test]
    fn messages_are_kept_apart_and_closing_is_noticed() {
        let (a, b) = socket_pair().unwrap();
        assert!(matches!(receive(&b).unwrap(), Received::Nothing));
        send(&a, b"one").unwrap();
        send(&a, b"").unwrap();
        send(&a, &vec![1; wire::MAX + 1]).unwrap();
        send(&a, b"two").unwrap();
        assert!(matches!(receive(&b).unwrap(), Received::Message(m) if m == b"one"));
        assert!(matches!(receive(&b).unwrap(), Received::Message(m) if m.is_empty()));
        assert!(matches!(receive(&b).unwrap(), Received::TooLong));
        assert!(matches!(receive(&b).unwrap(), Received::Message(m) if m == b"two"));
        drop(a);
        // A program that another test starts right now has it until exec.
        let mut poll = [poll_fd(b.as_raw_fd(), libc::POLLIN)];
        wait(&mut poll, Some(Duration::from_secs(5))).unwrap();
        assert!(matches!(receive(&b).unwrap(), Received::Closed));
    }
}
