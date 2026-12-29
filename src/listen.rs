//! Runs the helper llamatop-tap for one server and feeds what it reads to `tap`.

use crate::server::Server;
use crate::tap::Note;
use std::io::{BufRead, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::sync_channel;
use std::thread;
use std::time::Duration;

const HELPER: &str = "llamatop-tap";
/// packets that wait to be looked into, of 64 KB at most on one machine
const QUEUE: usize = 4096;
/// exit codes of the helper
const NO_PERMISSION: i32 = 3;
const NO_SERVER: i32 = 4;

impl Server {
    pub fn listen_loop(&self) {
        let set = |n: Note| self.tap.lock().unwrap().note = n;
        let Some(pid) = self.info.pid else {
            return set(Note::Off("This works only for a server on this machine, not for one given by URL.".into()));
        };
        match &self.info.base {
            None => return set(Note::Off("This server listens on a unix socket, not on the network.".into())),
            Some(b) if b.starts_with("https") => return set(Note::Off("This server uses HTTPS, so its traffic cannot be read.".into())),
            _ => {}
        }
        while !self.stopping() {
            let Some(path) = find() else {
                set(Note::Off(format!("The helper {HELPER} was not found. It belongs next to llamatop, or in the PATH.")));
                self.nap(5.0);
                continue;
            };
            let stamp = changed(&path);
            match self.run_helper(&path, pid) {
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

    /// Returns when the helper ends. The error is its exit code and message.
    fn run_helper(&self, path: &Path, pid: u32) -> Result<(), (i32, String)> {
        let mut c = Command::new(path);
        c.arg(pid.to_string()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| (0, format!("{HELPER} does not start: {e}")))?;
        let (out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        *self.helper.lock().unwrap() = Some(child);
        if self.stopping() {
            self.stop();
            return Ok(());
        }
        // the most that a user may ask for; without it, it only gets a bit tighter
        unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20) };
        self.read_helper(BufReader::with_capacity(1 << 20, out));
        let mut msg = String::new();
        let _ = err.by_ref().take(4096).read_to_string(&mut msg);
        self.tap.lock().unwrap().reset(crate::now());
        let code = self.helper.lock().unwrap().take().and_then(|mut c| {
            let _ = c.kill();
            c.wait().ok()?.code()
        });
        match code {
            Some(0) | None => Ok(()),
            Some(NO_SERVER) => Err((NO_SERVER, format!("Not listening: {}.", msg.trim()))),
            Some(n) => Err((n, format!("{HELPER}: {}", crate::logs::sanitize(msg.trim())))),
        }
    }

    fn read_helper(&self, mut r: impl BufRead) {
        let mut head = String::new();
        if r.by_ref().take(200).read_line(&mut head).is_err() {
            return;
        }
        let Some(ports) = head.strip_prefix("llamatop-tap 1 ") else { return };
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
