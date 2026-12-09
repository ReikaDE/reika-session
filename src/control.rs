// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The commands of `reika-session logout`, and the idle policy's `lock`.
//! They go to a socket that the running session listens on, not to a
//! process number in a file, so they cannot reach anything else.

use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    logout::{Input, Then},
    sys,
};

/// How long another program may keep the session waiting.
const TIME: Duration = Duration::from_millis(200);

pub struct Control {
    listener: UnixListener,
    path: PathBuf,
}

/// What a command asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Logout(Input),
    /// Lock the session, and answer once it is locked.
    Lock,
}

/// A command, and where its answer goes.
pub struct Command {
    pub asked: Asked,
    stream: UnixStream,
}

impl Command {
    pub fn answer(mut self, text: &str) {
        // Whoever asked may be gone.
        let _ = writeln!(self.stream, "{text}");
    }
}

impl Control {
    /// Only for whoever has the session's lock: a socket that is there is
    /// from a session that crashed.
    pub fn listen(path: PathBuf) -> io::Result<Control> {
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Control { listener, path })
    }

    pub fn fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    pub fn command(&self) -> Option<Command> {
        let (mut stream, _) = self.listener.accept().ok()?;
        if sys::peer_user(stream.as_raw_fd()).ok()? != sys::user_id() {
            return None;
        }
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(TIME)).ok()?;
        stream.set_write_timeout(Some(TIME)).ok()?;
        // One small write arrives at once. No more is read than that.
        let mut buffer = [0; 16];
        let len = stream.read(&mut buffer).ok()?;
        let input = match &buffer[..len] {
            b"logout\n" => Input::Logout,
            b"cancel\n" => Input::Cancel,
            b"now\n" => Input::Now,
            b"restart\n" => Input::LogoutThen(Then::Restart),
            b"shutdown\n" => Input::LogoutThen(Then::ShutDown),
            b"lock\n" => {
                let asked = Asked::Lock;
                return Some(Command { asked, stream });
            }
            _ => return None,
        };
        let asked = Asked::Logout(input);
        Some(Command { asked, stream })
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Whether a session listens.
pub fn running(path: &Path) -> bool {
    UnixStream::connect(path).is_ok()
}

/// Sends a command to the running session, and returns its answer.
pub fn send(path: &Path, command: &str) -> Result<String, String> {
    send_within(path, command, Duration::from_secs(10))
}

/// The same, with a time limit for the answer.
pub fn send_within(path: &Path, command: &str, time: Duration) -> Result<String, String> {
    let mut stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Err("no Reika session is running".into());
        }
        Err(e) => return Err(format!("no connection to the session: {e}")),
    };
    let mut talk = || {
        stream.set_read_timeout(Some(time))?;
        stream.write_all(format!("{command}\n").as_bytes())?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).map(|_| answer)
    };
    match talk() {
        Ok(answer) if answer.trim().is_empty() => Err("the session did not answer".into()),
        Ok(answer) => Ok(answer.trim().to_owned()),
        Err(e) => Err(format!("the session did not answer: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_reach_the_listener_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        assert!(send(&path, "logout").unwrap_err().contains("no Reika session"));
        // Left by a crash: nobody listens.
        drop(UnixListener::bind(&path).unwrap());
        assert!(send(&path, "logout").unwrap_err().contains("no Reika session"));
        assert!(!running(&path));

        let control = Control::listen(path.clone()).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(control.command().is_none(), "nobody asked");
        for (text, asked) in [
            ("logout", Asked::Logout(Input::Logout)),
            ("cancel", Asked::Logout(Input::Cancel)),
            ("now", Asked::Logout(Input::Now)),
            ("lock", Asked::Lock),
        ] {
            let path = path.clone();
            let client = std::thread::spawn(move || send(&path, text));
            let mut poll = [sys::poll_fd(control.fd(), libc::POLLIN)];
            sys::wait(&mut poll, Some(Duration::from_secs(5))).unwrap();
            let command = control.command().unwrap();
            assert_eq!(command.asked, asked);
            command.answer("yes");
            assert_eq!(client.join().unwrap(), Ok("yes".into()));
        }
        // Neither silence nor nonsense stops the session for long.
        let _silent = UnixStream::connect(&path).unwrap();
        assert!(control.command().is_none());
        let mut odd = UnixStream::connect(&path).unwrap();
        odd.write_all(&[b'x'; 5000]).unwrap();
        assert!(control.command().is_none());
        drop(control);
        assert!(!path.exists());
    }
}
