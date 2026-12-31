//! Servers on other machines that are reached through an SSH tunnel (`ssh -L`) of the user.
//!
//! The tunnel is found by itself. What HTTP does not tell (graphics card, processes, log) comes from
//! a second SSH connection with the same settings, on which a small script only reads. Nothing is
//! installed there and nothing is written there.

use crate::gpu::{self, Gpu};
use crate::server::{self, Info};
use crate::system::{self, Proc, ProcSampler, Sys, SysSampler};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{fs, thread};

const SCRIPT: &str = include_str!("far.sh");
/// Is there a llama-server at all?
const ANY: &str = "for d in /proc/[0-9]*; do c=; read -r c <$d/comm; [ \"$c\" = llama-server ] && echo yes && exit; done 2>/dev/null";
/// Marks the tunnels of llamatop itself, so that no llamatop takes one for a tunnel of the user. It is
/// never run, as local commands are not permitted.
const OURS: &str = "LocalCommand=llamatop";
/// no news for this long: the connection is gone
const OLD: Duration = Duration::from_secs(12);
/// a server is shown without what SSH tells if that takes longer
const PATIENCE: Duration = Duration::from_secs(6);
/// of its log, when it is opened
const LOG_TAIL: u64 = 1 << 20;
const LINE: u64 = 1 << 20;

/// The hardware of a machine.
#[derive(Clone, Debug, Default)]
pub struct Machine {
    pub gpus: Vec<Gpu>,
    pub gpu_error: Option<String>,
    pub gpu_hist: VecDeque<f32>,
    pub sys: Sys,
}

/// A llama-server on the other machine.
#[derive(Clone, Debug, Default)]
pub struct Process {
    pub pid: u32,
    ticks: u64,
    args: Vec<String>,
    env: Vec<(String, String)>,
    start: Option<f64>,
    proc: Option<Proc>,
    /// this end of a tunnel of our own, if that of the user leads to another port
    local: Option<u16>,
    /// the socket where libllamatop_copy.so passes on its text
    copy: Option<String>,
}

/// A tunnel of our own to a port that the one of the user does not lead to.
#[derive(Debug)]
struct Aside {
    to: (String, u16),
    local: u16,
    child: Child,
}

#[derive(Debug, Default)]
struct State {
    machine: Machine,
    processes: Vec<Process>,
    at: Option<Instant>,
    /// why there is nothing
    trouble: Option<String>,
    child: Option<Child>,
    aside: Option<Aside>,
}

/// A server behind a tunnel.
#[derive(Debug)]
pub struct Far {
    /// "ssh:host:port", the same after a new start of anything
    pub place: String,
    /// as the user calls it
    pub host: String,
    /// who it is rented from, or else the host
    pub name: String,
    /// this end of the tunnel
    pub base: String,
    pub local_port: u16,
    port: u16,
    /// the process of the tunnel
    pub tunnel: AtomicU32,
    /// the server runs on the machine that SSH goes to, not on one behind it
    direct: bool,
    ssh: Vec<String>,
    born: Instant,
    stop: AtomicBool,
    state: Mutex<State>,
}

/// What is known about the process of the server.
pub enum Seen {
    Runs(Box<Process>),
    /// the machine answers, but no server runs there
    Gone,
    /// too early to tell
    Wait,
    Unknown,
}

impl Far {
    pub fn look(&self) -> Seen {
        let s = self.state.lock().unwrap();
        if s.at.is_none_or(|t| t.elapsed() >= OLD) {
            return if self.direct && s.trouble.is_none() && self.born.elapsed() < PATIENCE { Seen::Wait } else { Seen::Unknown };
        }
        match s.processes.iter().find(|p| p.port() == self.port.to_string() || p.local.is_some()) {
            Some(p) => Seen::Runs(Box::new(p.clone())),
            None => Seen::Gone,
        }
    }

    /// The hardware there, or why it is not known.
    pub fn machine(&self) -> Result<Machine, String> {
        let s = self.state.lock().unwrap();
        if s.at.is_some_and(|t| t.elapsed() < OLD) {
            return Ok(s.machine.clone());
        }
        Err(match &s.trouble {
            _ if !self.direct => format!("the server is on another machine behind {}", self.host),
            Some(t) => format!("SSH to {}: {t}", self.host),
            None => format!("waiting for SSH to {}", self.host),
        })
    }

    pub fn proc(&self, pid: u32) -> Option<Proc> {
        let s = self.state.lock().unwrap();
        s.at.filter(|t| t.elapsed() < OLD)?;
        s.processes.iter().find(|p| p.pid == pid)?.proc.clone()
    }

    pub fn info(self: &Arc<Self>, p: Option<&Process>, api_key: Option<&str>) -> Info {
        let mut i =
            Info { key: self.place.clone(), base: Some(self.base.clone()), far: Some(self.clone()), api_key: api_key.map(String::from), ..Default::default() };
        if let Some(p) = p {
            i.key = self.key(p);
            i.far_pid = Some(p.pid);
            i.start = p.start;
            i.base = p.local.map(|l| format!("http://127.0.0.1:{l}")).or(i.base);
            i.api_key = server::key_in(&p.args, &p.env).map(String::from).or(i.api_key);
            (i.args, i.env) = (p.args.clone(), p.env.clone());
        }
        i
    }

    pub fn key(&self, p: &Process) -> String {
        format!("{}/{}", self.place, server::key_of(p.pid, p.ticks))
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
        let mut s = self.state.lock().unwrap();
        let own = s.aside.take().map(|a| a.child);
        for mut c in s.child.take().into_iter().chain(own) {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// The server may run on another port than the tunnel leads to, as one for a test does. Then the
    /// newest one there is shown, through a tunnel of our own.
    fn reach(&self, ps: &mut [Process]) {
        let old = self.state.lock().unwrap().aside.take();
        let end = |a: Option<Aside>| {
            if let Some(mut a) = a {
                let _ = a.child.kill();
                let _ = a.child.wait();
            }
        };
        let Some(p) = other(ps, self.port).filter(|_| self.direct) else { return end(old) };
        let Ok(port) = p.port().parse() else { return end(old) };
        let to = (p.host(), port);
        let mut a = match old {
            Some(a) if a.to == to => a,
            old => {
                end(old);
                // something else answers there, such as a proxy in front of the server
                if probe(&self.base).is_some() {
                    return;
                }
                let Some(local) = free_port() else { return };
                let Ok(child) = self.tunnel_to(&to, local) else { return };
                Aside { to, local, child }
            }
        };
        if !matches!(a.child.try_wait(), Ok(None)) {
            // the same port again, as the server is known by it
            match self.tunnel_to(&a.to, a.local) {
                Ok(c) => a.child = c,
                Err(_) => return,
            }
        }
        p.local = Some(a.local);
        self.state.lock().unwrap().aside = Some(a);
        // it may have been stopped in the meantime
        if self.stop.load(Relaxed) {
            self.stop();
        }
    }

    fn tunnel_to(&self, to: &(String, u16), local: u16) -> std::io::Result<Child> {
        let mut c = command(&self.ssh, "cat >/dev/null", Some(format!("127.0.0.1:{local}:{}:{}", to.0, to.1)));
        // it ends when nobody holds this end any more
        c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
    }

    fn command(&self, script: &str) -> Command {
        command(&self.ssh, script, None)
    }

    /// Where the server itself passes on its text, if it was started like that.
    pub fn copy(&self, pid: Option<u32>) -> Option<String> {
        self.state.lock().unwrap().processes.iter().find(|p| Some(p.pid) == pid)?.copy.clone()
    }

    /// Brings that socket to this machine, as `here`.
    pub fn bring(&self, there: &str, here: &std::path::Path) -> std::io::Result<Child> {
        let mut c = command(&self.ssh, "cat >/dev/null", Some(format!("{}:{there}", here.display())));
        c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
    }

    /// Keeps the numbers of the other machine new.
    fn run(&self) {
        let mut pause = 3;
        while !self.stop.load(Relaxed) {
            let mut c = self.command(SCRIPT);
            c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
            let trouble = match c.spawn() {
                Err(e) => format!("ssh does not start: {e}"),
                Ok(mut child) => {
                    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
                    self.state.lock().unwrap().child = Some(child);
                    if self.stop.load(Relaxed) {
                        return self.stop();
                    }
                    let why = thread::spawn(move || last_line(err));
                    if self.read(BufReader::new(out)) {
                        pause = 3;
                    }
                    if let Some(mut c) = self.state.lock().unwrap().child.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    Some(why.join().unwrap_or_default()).filter(|w| !w.is_empty()).unwrap_or("the connection ended".into())
                }
            };
            self.state.lock().unwrap().trouble = Some(trouble);
            for _ in 0..pause * 10 {
                if self.stop.load(Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            pause = (pause * 2).min(60);
        }
    }

    /// Returns whether anything came.
    fn read(&self, mut r: impl BufRead) -> bool {
        let mut samplers = Samplers::default();
        let (mut block, mut line, mut some) = (String::new(), vec![], false);
        while r.by_ref().take(LINE).read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if line == b"@end\n" {
                let (m, mut p) = parse(&block, &mut samplers, crate::now());
                self.reach(&mut p);
                let mut s = self.state.lock().unwrap();
                let mut hist = std::mem::take(&mut s.machine.gpu_hist);
                server::push(&mut hist, m.gpus.iter().map(|g| g.util).max().unwrap_or(0) as f32);
                s.machine = Machine { gpu_hist: hist, ..m };
                (s.processes, s.at, s.trouble, some) = (p, Some(Instant::now()), None, true);
                block.clear();
            } else {
                block.push_str(&String::from_utf8_lossy(&line));
                // not what was asked for
                if block.len() > 4 * LINE as usize {
                    return some;
                }
            }
            line.clear();
        }
        some
    }

    /// Follows the log of the server. `feed` gets the new text, `name` what is read. `pos` is where to go on
    /// after the connection was lost. Returns when it ends.
    pub fn follow(&self, info: &Info, pos: &mut Option<u64>, child: &Mutex<Option<Child>>, name: impl Fn(String), mut feed: impl FnMut(Vec<u8>)) {
        let Some(pid) = info.far_pid else { return };
        let mut c = self.command(&log_script(pid, server::log_file(info), *pos));
        // it ends there when nobody holds this end any more
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let Ok(mut ssh) = c.spawn() else { return };
        let mut r = BufReader::new(ssh.stdout.take().unwrap());
        *child.lock().unwrap() = Some(ssh);
        if self.stop.load(Relaxed) {
            return;
        }
        let mut head = String::new();
        if r.by_ref().take(8192).read_line(&mut head).is_err() {
            return;
        }
        let head = crate::logs::sanitize(head.trim_end());
        let Some((start, path)) = head.strip_prefix("@log ").and_then(|h| h.split_once(' ')) else {
            if let Some(why) = head.strip_prefix("@none ") {
                name(format!("none: {why}"));
            }
            return;
        };
        name(format!("{path} on {}", self.name));
        let mut at = start.parse::<u64>().ok();
        let mut line = vec![];
        // the first line can be a part of one
        let mut skip = pos.is_none() && at.is_some_and(|a| a > 0);
        while r.by_ref().take(LINE).read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            at = at.map(|a| a + line.len() as u64);
            if !std::mem::take(&mut skip) {
                feed(std::mem::take(&mut line));
            }
            line.clear();
            *pos = at.or(Some(0));
        }
    }
}

/// Another connection to the machine that `ssh` leads to. `forward`: a tunnel that it has.
fn command(ssh: &[String], script: &str, forward: Option<String>) -> Command {
    let mut c = Command::new("ssh");
    // the first one of the same name counts, so these win over those of the tunnel
    for o in [
        "BatchMode=yes",
        "ConnectTimeout=10",
        "ServerAliveInterval=10",
        "ServerAliveCountMax=3",
        "ControlMaster=no",
        "ControlPath=none",
        "RemoteCommand=none",
        "RequestTTY=no",
        "PermitLocalCommand=no",
        "LogLevel=ERROR",
        OURS,
        // those in the settings of the user would clash with the tunnel that is there
        if forward.is_some() { "ExitOnForwardFailure=no" } else { "ClearAllForwardings=yes" },
    ] {
        c.args(["-o", o]);
    }
    if let Some(f) = forward {
        c.args(["-L", &f]);
    }
    c.args(ssh).arg(format!("sh -c '{script}'"));
    c
}

fn free_port() -> Option<u16> {
    Some(std::net::TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok()?.port())
}

/// The newest server, if none has this port.
fn other(ps: &mut [Process], port: u16) -> Option<&mut Process> {
    if ps.iter().any(|p| p.port() == port.to_string()) {
        return None;
    }
    ps.iter_mut().max_by_key(|p| (p.ticks, p.pid))
}

impl Process {
    /// Where it can be reached on its own machine.
    fn host(&self) -> String {
        let var = self.env.iter().find(|e| e.0 == "LLAMA_ARG_HOST").map(|e| e.1.as_str());
        match server::arg(&self.args, &["--host"]).or(var).and_then(|h| h.parse::<std::net::IpAddr>().ok()) {
            Some(std::net::IpAddr::V6(h)) if !h.is_unspecified() => format!("[{h}]"),
            Some(h) if !h.is_unspecified() => h.to_string(),
            _ => "127.0.0.1".into(),
        }
    }

    fn port(&self) -> &str {
        let var = self.env.iter().find(|e| e.0 == "LLAMA_ARG_PORT").map(|e| e.1.as_str());
        server::arg(&self.args, &["--port"]).or(var).unwrap_or("8080")
    }
}

/// Reads the log of a process from its end, or from where it was left.
fn log_script(pid: u32, file: Option<&str>, pos: Option<u64>) -> String {
    // the name comes from the other machine, and must stay a name there
    let plain = |f: &&str| f.chars().all(|c| c.is_alphanumeric() || "/._-+=:,@%~ ".contains(c));
    let named = file.filter(plain).map_or(String::new(), |f| if f.starts_with('/') { format!("\"{f}\"") } else { format!("\"/proc/{pid}/cwd/{f}\"") });
    let from = pos.map_or(format!("$((n > {LOG_TAIL} ? n - {LOG_TAIL} : 0))"), |p| format!("$((n >= {p} ? {p} : 0))"));
    let lines = if pos.is_some() { 0 } else { 5000 };
    format!(
        "for f in {named} /proc/{pid}/fd/2 /proc/{pid}/fd/1; do \
         if [ -f \"$f\" ]; then n=$(wc -c <\"$f\"); s={from}; echo \"@log $s $(readlink -f \"$f\")\"; tail -c +$((s + 1)) -f \"$f\" & \
         cat >/dev/null; kill $!; exit; fi; done; \
         case \"$(readlink /proc/{pid}/fd/2)\" in socket:*) u=; grep -q /user@ /proc/{pid}/cgroup && u=--user; \
         echo \"@log - journal of pid {pid}\"; journalctl $u _PID={pid} -b -q -f -n {lines} -o cat & cat >/dev/null; kill $!; exit;; esac; \
         echo \"@none the server writes to a terminal or a pipe (start it with --log-file)\""
    )
}

fn last_line(r: impl Read) -> String {
    let mut last = String::new();
    for l in BufReader::new(r.take(1 << 20)).split(b'\n').map_while(Result::ok) {
        let l = crate::logs::sanitize(String::from_utf8_lossy(&l).trim());
        if !l.is_empty() {
            last = l;
        }
    }
    last
}

// ---------------------------------------------------------------- what the script tells

#[derive(Default)]
struct Samplers {
    sys: SysSampler,
    procs: HashMap<(u32, u64), ProcSampler>,
}

fn parse(text: &str, samplers: &mut Samplers, now: f64) -> (Machine, Vec<Process>) {
    let mut parts: Vec<(&str, &str, Vec<&str>)> = vec![];
    for l in text.lines() {
        match (l.strip_prefix('@'), parts.last_mut()) {
            (Some(h), _) => {
                let (name, rest) = h.split_once(' ').unwrap_or((h, ""));
                parts.push((name, rest, vec![]));
            }
            (None, Some(p)) => p.2.push(l),
            _ => {}
        }
    }
    let part = |n: &str| parts.iter().find(|p| p.0 == n);
    let body = |n: &str| part(n).map_or(String::new(), |p| p.2.join("\n"));
    let number = |n: &str| part(n).and_then(|p| p.1.trim().parse::<u64>().ok());
    let (cores, load) = part("load").and_then(|p| p.1.split_once(' ')).unwrap_or(("1", ""));
    let mut sys = samplers.sys.of(&body("stat"), &body("mem"), load);
    sys.cores = cores.parse().unwrap_or(1);
    // a container may have less than the machine
    if let Some(limit) = number("limit").filter(|&l| l < sys.mem_total) {
        let free = limit.saturating_sub(number("used").unwrap_or(0));
        (sys.mem_total, sys.mem_avail) = (limit, sys.mem_avail.min(free));
    }
    let mut apps = HashMap::new();
    for l in body("apps").lines() {
        if let Some((pid, mib)) = l.split_once(',')
            && let (Ok(pid), Ok(mib)) = (pid.trim().parse(), mib.trim().parse::<u64>())
        {
            apps.insert(pid, mib << 20);
        }
    }
    let gpu_text = body("gpu");
    let gpus: Vec<Gpu> = gpu_text.lines().filter_map(|l| gpu::from_smi(l, &apps)).collect();
    let error = || crate::logs::sanitize(gpu_text.lines().next().unwrap_or("nvidia-smi says nothing"));
    let machine = Machine { gpu_error: gpus.is_empty().then(|| format!("no NVIDIA GPU data: {}", error())), gpus, sys, ..Default::default() };

    let boot: Option<f64> = body("stat").lines().find_map(|l| l.strip_prefix("btime ")).and_then(|b| b.trim().parse().ok());
    // the clocks of the two machines differ
    let ahead = part("time").and_then(|p| p.1.trim_end_matches(".%N").parse::<f64>().ok()).map_or(0.0, |t| now - t);
    let mut processes = vec![];
    let starts: Vec<usize> = parts.iter().enumerate().filter(|p| p.1.0 == "proc").map(|p| p.0).collect();
    for i in starts {
        let own = |n: &str| parts[i + 1..].iter().take_while(|p| p.0 != "proc").find(|p| p.0 == n).map_or(&[][..], |p| &p.2);
        let Ok(pid) = parts[i].1.trim().parse::<u32>() else { continue };
        let stat = parts[i].2.join("\n");
        let Some(ticks) = system::ticks_in(&stat) else { continue };
        let words = |n: &str| own(n).iter().map(|l| l.strip_prefix(' ').unwrap_or(l).to_string());
        let args: Vec<String> = words("args").filter(|a| !a.is_empty()).collect();
        // the all-in-one binary does other things too
        let name = args.first().map_or("", |a| a.rsplit('/').next().unwrap_or(a));
        if args.is_empty() || name == "llama" && !args.get(1).is_some_and(|a| a == "serve" || a == "server") {
            continue;
        }
        let mut env: Vec<(String, String)> = words("env").filter_map(|e| e.split_once('=').map(|(a, b)| (a.into(), b.into()))).collect();
        env.sort();
        let status = own("status").join("\n");
        let copy = parts[i + 1..].iter().take_while(|p| p.0 != "proc").find(|p| p.0 == "copy").map(|p| p.1.to_string());
        let copy = copy.filter(|c| c.starts_with("/tmp/llamatop-") && c.chars().all(|c| c.is_ascii_alphanumeric() || "/-.".contains(c)));
        let proc = samplers.procs.entry((pid, ticks)).or_default().of(&stat, &status, &status);
        // the ticks are 100 a second on all usual machines
        processes.push(Process { pid, ticks, args, env, start: boot.map(|b| b + ticks as f64 / 100.0 + ahead), proc, local: None, copy });
    }
    samplers.procs.retain(|k, _| processes.iter().any(|p| (p.pid, p.ticks) == *k));
    (machine, processes)
}

// ---------------------------------------------------------------- tunnels

/// A port that an SSH process passes on.
#[derive(Clone, Debug, PartialEq)]
struct Forward {
    local: u16,
    host: String,
    port: u16,
}

/// Of the output of `ssh -G`: "localforward [127.0.0.1]:8093 [127.0.0.1]:8080"
fn forward(l: &str) -> Option<Forward> {
    let (from, to) = l.strip_prefix("localforward ")?.trim().split_once(' ')?;
    let (host, port) = to.trim().rsplit_once(':')?;
    let host = host.trim_matches(['[', ']']).to_string();
    Some(Forward { local: from.rsplit(':').next()?.parse().ok()?, host, port: port.parse().ok()? })
}

/// The options and the host for another connection to the same machine, without what the tunnel is for.
/// None if there is no host.
fn same_way(args: &[String]) -> Option<(Vec<String>, String)> {
    const VALUED: &str = "BbcDEeFIiJLlmOoPpQRSWw";
    const KEPT: &str = "BbcFIiJlmoPp";
    let mut out = vec![];
    let mut host = None;
    let mut it = args.iter().skip(1).peekable();
    let mut plain = false;
    while let Some(a) = it.next() {
        if a == "--" && !plain && host.is_none() {
            plain = true;
        } else if a.starts_with('-') && a.len() > 1 && !plain {
            for (i, c) in a[1..].char_indices() {
                if VALUED.contains(c) {
                    let rest = &a[1 + i + c.len_utf8()..];
                    let v = if rest.is_empty() { it.next()?.clone() } else { rest.to_string() };
                    if KEPT.contains(c) {
                        out.extend([format!("-{c}"), v]);
                    }
                    break;
                }
                if "46Ck".contains(c) {
                    out.push(format!("-{c}"));
                }
            }
        } else if host.is_none() {
            host = Some(a.clone());
            // options can come after it too
            plain = false;
        } else {
            // the command
            break;
        }
    }
    let host = host?;
    out.extend(["--".into(), host.clone()]);
    Some((out, host))
}

fn name_of(host: &str, hostname: &str) -> String {
    let is = |d: &str| hostname == d || hostname.ends_with(&format!(".{d}"));
    if is("vast.ai") {
        return "Vast.ai".into();
    }
    if is("runpod.io") || is("runpod.net") {
        return "RunPod".into();
    }
    crate::logs::sanitize(host.trim_start_matches("ssh://").rsplit('@').next().unwrap_or(host))
}

/// The SSH processes of this user that listen on a port: (process, its start, ports).
fn listeners() -> Vec<(u32, u64, Vec<u16>)> {
    let ssh = |pid: &u32| fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "ssh");
    let pids = fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()).filter(ssh);
    let mut open: Option<HashMap<String, u16>> = None;
    let mut v = vec![];
    for pid in pids {
        // only those of the user can be read
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        let open = open.get_or_insert_with(|| {
            let tables = ["/proc/self/net/tcp", "/proc/self/net/tcp6"].map(|f| fs::read_to_string(f).unwrap_or_default());
            let row = |l: &str| {
                let f: Vec<&str> = l.split_whitespace().collect();
                let port = u16::from_str_radix(f.get(1)?.rsplit(':').next()?, 16).ok()?;
                (*f.get(3)? == "0A").then_some((f.get(9)?.to_string(), port))
            };
            tables.iter().flat_map(|t| t.lines().skip(1).filter_map(row)).collect()
        });
        let link = |f: fs::DirEntry| fs::read_link(f.path()).ok()?.to_str()?.strip_prefix("socket:[")?.strip_suffix(']').map(String::from);
        let ports: HashSet<u16> = fds.flatten().filter_map(link).filter_map(|i| open.get(&i).copied()).collect();
        if !ports.is_empty()
            && let Some(t) = system::start_ticks(pid)
        {
            v.push((pid, t, ports.into_iter().collect()));
        }
    }
    v
}

/// Is this a llama-server? None if nothing answers.
fn probe(base: &str) -> Option<bool> {
    let agent: ureq::Agent =
        ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(5))).max_redirects(0).http_status_as_error(false).build().into();
    let r = agent.get(format!("{base}/health")).call().ok()?;
    Some(r.headers().get("server").and_then(|s| s.to_str().ok()).is_some_and(|s| s.contains("llama.cpp")))
}

/// Does a llama-server run on this machine, whatever its port is?
fn has_one(ssh: &[String]) -> bool {
    command(ssh, ANY, None).stdin(Stdio::null()).stderr(Stdio::null()).output().is_ok_and(|o| o.stdout.starts_with(b"yes"))
}

struct Tunnel {
    far: Forward,
    host: String,
    name: String,
    ssh: Vec<String>,
    /// None: not known yet, and when to ask again
    is: Option<bool>,
    next: Instant,
}

fn tunnels_of(pid: u32, ports: &[u16]) -> Vec<Tunnel> {
    let raw = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let mut args: Vec<String> = raw.split(|&b| b == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect();
    args.pop();
    if args.iter().any(|a| a == OURS) {
        return vec![];
    }
    let Some((ssh, host)) = same_way(&args) else { return vec![] };
    // SSH itself tells what its options and the settings of the user mean together
    let Ok(o) = Command::new("ssh").arg("-G").args(&args[1..]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return vec![] };
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let hostname = text.lines().find_map(|l| l.strip_prefix("hostname ")).unwrap_or("").to_string();
    let forwards = text.lines().filter_map(forward).filter(|f| ports.contains(&f.local));
    forwards.map(|far| Tunnel { far, host: host.clone(), name: name_of(&host, &hostname), ssh: ssh.clone(), is: None, next: Instant::now() }).collect()
}

/// Looks for tunnels to a llama-server. `only`: just those with these addresses. `file` keeps those that
/// were found, so that one whose server is off right now is known the next time.
pub fn find(fars: Arc<Mutex<Vec<Arc<Far>>>>, only: Option<Vec<String>>, file: Option<PathBuf>, write: bool) {
    let mut kept: Vec<String> = file.as_ref().and_then(|f| fs::read_to_string(f).ok()).unwrap_or_default().lines().map(String::from).collect();
    let mut known: HashMap<(u32, u64), Vec<Tunnel>> = HashMap::new();
    loop {
        let now = listeners();
        known.retain(|k, _| now.iter().any(|n| (n.0, n.1) == *k));
        for (pid, start, ports) in now {
            for t in known.entry((pid, start)).or_insert_with(|| tunnels_of(pid, &ports)) {
                let base = format!("http://127.0.0.1:{}", t.far.local);
                let place = format!("ssh:{}:{}", crate::logs::sanitize(&t.host), t.far.port);
                if only.as_ref().is_some_and(|o| !o.iter().any(|u| same_address(u, &base))) {
                    continue;
                }
                if t.is.is_none() && kept.contains(&place) {
                    t.is = Some(true);
                }
                if t.is.is_none() && t.next <= Instant::now() {
                    t.is = probe(&base);
                    // nothing is at the end of the tunnel, but the server can be next to it
                    if t.is.is_none() && is_there(&t.far.host) && has_one(&t.ssh) {
                        t.is = Some(true);
                    }
                    t.next = Instant::now() + Duration::from_secs(20);
                    if t.is == Some(true) {
                        kept.push(place.clone());
                        if let Some(f) = file.as_ref().filter(|_| write) {
                            let _ = keep(f, &place);
                        }
                    }
                }
                if t.is != Some(true) {
                    continue;
                }
                let mut fars = fars.lock().unwrap();
                if let Some(f) = fars.iter().find(|f| f.place == place && f.base == base) {
                    f.tunnel.store(pid, Relaxed);
                    continue;
                }
                if let Some(i) = fars.iter().position(|f| f.place == place) {
                    // two tunnels to the same server: one is enough
                    if system::start_ticks(fars[i].tunnel.load(Relaxed)).is_some() {
                        continue;
                    }
                    fars.remove(i).stop();
                }
                let far = Arc::new(Far {
                    place,
                    host: crate::logs::sanitize(&t.host),
                    name: t.name.clone(),
                    base,
                    local_port: t.far.local,
                    port: t.far.port,
                    tunnel: AtomicU32::new(pid),
                    direct: is_there(&t.far.host),
                    ssh: t.ssh.clone(),
                    born: Instant::now(),
                    stop: AtomicBool::new(false),
                    state: Mutex::default(),
                });
                if far.direct {
                    let f = far.clone();
                    thread::spawn(move || f.run());
                }
                fars.push(far);
            }
        }
        thread::sleep(Duration::from_secs(2));
    }
}

/// The machine that SSH goes to, not one behind it.
fn is_there(host: &str) -> bool {
    ["localhost", "127.0.0.1", "::1"].contains(&host)
}

fn same_address(url: &str, base: &str) -> bool {
    let u = url.trim_end_matches('/').replace("://localhost:", "://127.0.0.1:");
    u == base || format!("http://{u}").replace("://localhost:", "://127.0.0.1:") == base
}

fn keep(f: &PathBuf, place: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(d) = f.parent() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    fs::OpenOptions::new().append(true).create(true).mode(0o600).open(f)?.write_all(format!("{place}\n").as_bytes())
}

/// The place that a key of a server belongs to: "" for all servers of this machine.
pub fn place_in(key: &str) -> &str {
    if key.starts_with("ssh:") {
        return key.split('/').next().unwrap_or(key);
    }
    if key.contains("://") { key } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn another_connection_the_same_way() {
        let way = |s: &str| same_way(&words(s)).map(|w| w.0.join(" "));
        assert_eq!(way("ssh -N -o BatchMode=yes -L 127.0.0.1:8093:127.0.0.1:8080 box").unwrap(), "-o BatchMode=yes -- box");
        assert_eq!(way("ssh -fNL8093:localhost:8080 -p22 -i key me@box -v").unwrap(), "-p 22 -i key -- me@box");
        assert_eq!(way("ssh -4D 1080 -J gate -- box sleep 5").unwrap(), "-4 -J gate -- box");
        assert_eq!((way("ssh -N"), way("ssh -N -L")), (None, None));
    }

    #[test]
    fn forwards() {
        let f = |local, host: &str, port| Some(Forward { local, host: host.into(), port });
        assert_eq!(forward("localforward [127.0.0.1]:8093 [127.0.0.1]:8080"), f(8093, "127.0.0.1", 8080));
        assert_eq!(forward("localforward 8093 [::1]:8080"), f(8093, "::1", 8080));
        assert_eq!((forward("localforward /run/x.sock [a]:1"), forward("hostname x")), (None, None));
        assert!(same_address("localhost:8093/", "http://127.0.0.1:8093") && !same_address("http://a:8093", "http://127.0.0.1:8093"));
        assert_eq!((name_of("me@box", "ssh.vast.ai").as_str(), name_of("me@box", "notvast.ai").as_str()), ("Vast.ai", "box"));
        assert_eq!((place_in("ssh:a:1/5@6"), place_in("5@6"), place_in("http://a:1")), ("ssh:a:1", "", "http://a:1"));
    }

    #[test]
    fn numbers_of_the_other_machine() {
        let text = |cpu: u64| {
            format!(
                "@time 1000.5\n@load 48 1.50 1 1 1/1 1\n@stat\ncpu  {cpu} 0 0 100 0 0 0 0\nbtime 100\n@mem\nMemTotal: 2000 kB\nMemAvailable: 1500 kB\n\
                 @limit 1024000\n@used 24000\n@gpu\nNVIDIA GeForce RTX 3070, 93, 7000, 8192, 51, 163.81, 270.00, [N/A], 1980, 6801, 4, 16, 0x0000000000000008\n\
                 @apps\n77, 6000\n@proc 77\n77 (llama-server) S 1 1 1 0 -1 0 0 0 0 0 {cpu} 0 0 0 20 0 9 0 5000 1 1\n@status\nVmRSS: 10 kB\nThreads: 9\nread_bytes: 0\n\
                 @copy /tmp/llamatop-0/77.sock\n@args\n /x/llama-server\n --port\n 8081\n @end of it\n@env\n LLAMA_ARG_N=1\n@proc 78\n78 (llama) S 1 1 1 0 -1 0 0 0 0 0 1 0 0 0 20 0 9 0 5000 1 1\n@args\n llama\n run\n"
            )
        };
        let mut s = Samplers::default();
        parse(&text(100), &mut s, 1010.5);
        let (m, p) = parse(&text(200), &mut s, 1010.5);
        let g = &m.gpus[0];
        assert_eq!((g.name.as_str(), g.util, g.mem_used, g.fan, g.procs[&77]), ("RTX 3070", 93, 7000 << 20, None, 6000 << 20));
        assert_eq!((g.throttle, m.gpu_error.is_none()), (Some(("hardware slowdown", true)), true));
        assert_eq!((m.sys.cores, m.sys.cpu_pct, m.sys.mem_total, m.sys.mem_avail, m.sys.load1), (48, 100.0, 1_024_000, 1_000_000, 1.5));
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].pid, p[0].port(), p[0].start, p[0].args.len()), (77, "8081", Some(160.0), 4));
        assert_eq!((p[0].host().as_str(), other(&mut p.clone(), 8081).is_none(), other(&mut p.clone(), 8080).map(|p| p.pid)), ("127.0.0.1", true, Some(77)));
        assert!(p[0].proc.as_ref().is_some_and(|p| p.threads == 9 && p.rss == 10240 && p.cpu_pct > 0.0));
        assert_eq!(p[0].copy.as_deref(), Some("/tmp/llamatop-0/77.sock"));
        // nothing of it is what was asked for
        let (m, p) = parse("@gpu\nsh: nvidia-smi: not found\n@proc x\n@stat\n@time ?\n", &mut s, 0.0);
        assert!(p.is_empty() && m.gpus.is_empty() && m.gpu_error.unwrap().contains("not found"));
    }

    #[test]
    fn scripts_stay_in_their_quotes() {
        assert!(!ANY.contains('\''));
        assert!(!SCRIPT.lines().filter(|l| !l.starts_with('#')).any(|l| l.contains('\'')));
        let s = log_script(5, Some("a'; rm -rf $(x)"), None);
        assert!(!s.contains('\'') && !s.contains("rm -rf"));
        assert!(log_script(5, Some("logs/a b.txt"), Some(7)).contains("\"/proc/5/cwd/logs/a b.txt\""));
        // both are valid for a shell
        for s in [s.as_str(), SCRIPT, ANY] {
            assert!(Command::new("sh").args(["-n", "-c", s]).status().unwrap().success());
        }
    }

    #[test]
    fn a_log_goes_on_where_it_was_left() {
        let p = std::env::temp_dir().join(format!("llamatop-far-{}", std::process::id()));
        fs::write(&p, "one\ntwo\nthree\n").unwrap();
        let run = |pos| {
            let mut c = Command::new("sh").args(["-c", &log_script(1, p.to_str(), pos)]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            thread::sleep(Duration::from_millis(300));
            // the end of the connection
            drop(c.stdin.take());
            let mut s = String::new();
            c.stdout.take().unwrap().read_to_string(&mut s).unwrap();
            c.wait().unwrap();
            s.split_once('\n').map(|(a, b)| (a.split(' ').nth(1).unwrap().to_string(), b.to_string())).unwrap()
        };
        assert_eq!(run(None), ("0".into(), "one\ntwo\nthree\n".into()));
        assert_eq!(run(Some(8)), ("8".into(), "three\n".into()));
        assert_eq!(run(Some(99)).0, "0");
        fs::remove_file(p).unwrap();
    }
}
