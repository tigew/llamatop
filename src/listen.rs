//! Runs the helper llamatop-tap for one server and feeds what it reads to `tap`.

use crate::far::Far;
use crate::server::Server;
use crate::tap::Note;
use std::io::{BufRead, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::mpsc::sync_channel;
use std::thread;
use std::time::Duration;

const HELPER: &str = "llamatop-tap";
/// packets that wait to be looked into, of 64 KB at most on one machine
const QUEUE: usize = 4096;
/// of the folder for a socket, as the whole name may have 107 bytes
const LONGEST: usize = 70;
/// exit codes of the helper
const USAGE: i32 = 2;
const NO_PERMISSION: i32 = 3;
const NO_SERVER: i32 = 4;

impl Server {
    pub fn listen_loop(&self) {
        let set = |n: Note| self.tap.lock().unwrap().note = n;
        if self.info.pid.is_none() && self.info.far.is_none() {
            return set(Note::Off("This works only for a server on this machine or behind an SSH tunnel, not for others given by URL.".into()));
        }
        match &self.info.base {
            None => return set(Note::Off("This server listens on a unix socket, not on the network.".into())),
            Some(b) if b.starts_with("https") => return set(Note::Off("This server uses HTTPS, so its traffic cannot be read.".into())),
            _ => {}
        }
        while !self.stopping() {
            if let Some(f) = &self.info.far {
                if let Some(there) = f.copy(self.info.far_pid) {
                    if !self.read_copy(f, &there) && !self.stopping() {
                        set(Note::Off("The server passes on its text, but SSH does not bring it here.".into()));
                    }
                    self.nap(2.0);
                    continue;
                }
                if self.info.base.as_ref() != Some(&f.base) {
                    set(Note::Elsewhere);
                    self.nap(1.0);
                    continue;
                }
            }
            let Some(path) = find() else {
                set(Note::Off(format!("The helper {HELPER} was not found. It belongs next to llamatop, or in the PATH.")));
                self.nap(5.0);
                continue;
            };
            let stamp = changed(&path);
            match self.run_helper(&path) {
                Ok(()) => {}
                Err((NO_PERMISSION, _)) => {
                    set(Note::NeedsGrant(path.clone()));
                    // it starts by itself once the permission is there
                    while !self.stopping() && changed(&path) == stamp {
                        self.nap(1.0);
                    }
                    continue;
                }
                Err((_, why)) => set(Note::Off(why)),
            }
            self.nap(2.0);
        }
    }

    fn stopping(&self) -> bool {
        self.stop.load(Relaxed)
    }

    fn nap(&self, seconds: f64) {
        for _ in 0..(seconds * 10.0) as usize {
            if self.stopping() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Gets the text from the server itself, through SSH. Returns whether it came.
    fn read_copy(&self, far: &Far, there: &str) -> bool {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir =
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir() && d.as_os_str().len() < LONGEST).unwrap_or_else(std::env::temp_dir);
        let here = dir.join(format!("llamatop-{}-{}.sock", std::process::id(), N.fetch_add(1, Relaxed)));
        let Ok(child) = far.bring(there, &here) else { return false };
        *self.helper.lock().unwrap() = Some(child);
        if self.stopping() {
            self.stop();
        }
        let ended = || self.stopping() || self.helper.lock().unwrap().as_mut().is_none_or(|c| !matches!(c.try_wait(), Ok(None)));
        let mut came = false;
        for _ in 0..150 {
            // SSH makes the socket so that only this user can open it
            if let Ok(s) = UnixStream::connect(&here) {
                let _ = std::fs::remove_file(&here);
                came = self.read_helper(BufReader::with_capacity(1 << 20, s));
                break;
            }
            if ended() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_file(&here);
        self.tap.lock().unwrap().reset(crate::now());
        if let Some(mut c) = self.helper.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        came
    }

    /// Returns when the helper ends. The error is its exit code and message.
    fn run_helper(&self, path: &Path) -> Result<(), (i32, String)> {
        let mut c = Command::new(path);
        if let Some(f) = &self.info.far {
            // the text goes through this end of the tunnel
            c.args([f.tunnel.load(Relaxed).to_string(), f.local_port.to_string()]);
        } else {
            c.arg(self.info.pid.unwrap_or(0).to_string());
        }
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| (0, format!("{HELPER} does not start: {e}")))?;
        let (out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        *self.helper.lock().unwrap() = Some(child);
        if self.stopping() {
            self.stop();
            return Ok(());
        }
        // the most that a user may ask for; without it, it only gets a bit tighter
        unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20) };
        let done = AtomicBool::new(false);
        thread::scope(|s| {
            if let Some(f) = &self.info.far {
                // the server itself has more than the tunnel, but it opens its socket a bit later
                s.spawn(|| {
                    while !done.load(Relaxed) {
                        if f.copy(self.info.far_pid).is_some()
                            && let Some(c) = self.helper.lock().unwrap().as_mut()
                        {
                            let _ = c.kill();
                        }
                        thread::sleep(Duration::from_millis(300));
                    }
                });
            }
            self.read_helper(BufReader::with_capacity(1 << 20, out));
            done.store(true, Relaxed);
        });
        let mut msg = String::new();
        let _ = err.by_ref().take(4096).read_to_string(&mut msg);
        self.tap.lock().unwrap().reset(crate::now());
        let code = self.helper.lock().unwrap().take().and_then(|mut c| {
            let _ = c.kill();
            c.wait().ok()?.code()
        });
        match code {
            Some(0) | None => Ok(()),
            Some(USAGE) if self.info.far.is_some() => {
                Err((USAGE, format!("The helper {HELPER} is from an older llamatop, which did not know SSH tunnels. Install the new one.")))
            }
            Some(NO_SERVER) => Err((NO_SERVER, format!("Not listening: {}.", msg.trim()))),
            Some(n) => Err((n, format!("{HELPER}: {}", crate::logs::sanitize(msg.trim())))),
        }
    }

    /// Returns whether it was a helper.
    fn read_helper(&self, mut r: impl BufRead) -> bool {
        let mut head = String::new();
        if r.by_ref().take(200).read_line(&mut head).is_err() {
            return false;
        }
        let Some(ports) = head.strip_prefix("llamatop-tap 1 ") else { return false };
        {
            let mut t = self.tap.lock().unwrap();
            t.ports = ports.split_whitespace().filter_map(|p| p.parse().ok()).collect();
            t.note = Note::On;
        }
        // A large request comes in one burst, and packets are lost while the helper waits for us. So
        // this thread only takes them, and another one looks into them.
        let (to, from) = sync_channel::<(Vec<u8>, f64)>(QUEUE);
        thread::scope(move |s| {
            s.spawn(move || {
                for (p, at) in from {
                    self.tap.lock().unwrap().packet(&p, at);
                }
            });
            let mut len = [0; 4];
            while r.read_exact(&mut len).is_ok() {
                let n = u32::from_le_bytes(len) as usize;
                if n > 1 << 20 {
                    return;
                }
                let mut buf = vec![0; n];
                if r.read_exact(&mut buf).is_err() || to.send((buf, crate::now())).is_err() {
                    return;
                }
            }
        });
        true
    }
}

/// Next to this program first, then in the PATH.
fn find() -> Option<PathBuf> {
    let own = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf()));
    let path = std::env::var_os("PATH").unwrap_or_default();
    own.into_iter().chain(std::env::split_paths(&path)).map(|d| d.join(HELPER)).find(|p| p.is_file())
}

/// Changes when the file or its permissions do.
fn changed(p: &Path) -> Option<(u64, i64, i64)> {
    p.metadata().ok().map(|m| (m.ino(), m.ctime(), m.ctime_nsec()))
}
