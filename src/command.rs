//! What a command prints while a program runs it for the model.
//!
//! It does not go through the server before the command is done, so it is looked up on this machine:
//! some programs write it to a file, others pass it on with an add-on of llamatop. A pipe is never
//! read, as that would take the text away from the program.

use crate::tap::{End, Kind, Talk, clean};
use crate::who::Who;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// lines that are kept of each command
const LINES: usize = 200;
/// bytes of a line
const WIDTH: usize = 2000;
/// a file is read in pieces of this size, and what is further back is left out
const PIECE: u64 = 1 << 18;
/// commands that are kept
const KEPT: usize = 200;
/// a command nobody has heard of for this long is given up
const LOST: f64 = 1800.0;

/// The server, the request, and the number of the command in it.
pub type Key = (u64, u64, usize);

/// A command that the model asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub key: Key,
    pub who: Who,
    pub command: String,
    /// when the model began to write it, and when it was done
    pub from: f64,
    pub at: f64,
    /// when the result came back
    pub answered: Option<f64>,
}

/// What is known about a command.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub command: String,
    pub harness: String,
    pub start: f64,
    pub end: Option<f64>,
    /// how it went, if somebody told
    pub ok: Option<bool>,
    /// it was seen at work, not only asked for
    pub seen: bool,
    /// its output can be read
    pub open: bool,
    /// the last lines, and how many came before them
    pub lines: Vec<String>,
    pub before: usize,
}

/// The commands of a server that may still run, or did a moment ago.
pub fn calls<'a>(server: u64, talks: impl Iterator<Item = &'a Arc<Talk>> + Clone) -> Vec<Call> {
    let shell = |n: &str| ["bash", "shell", "sh", "zsh", "exec", "terminal", "command", "cmd", "powershell"].iter().any(|s| n.split('_').any(|p| p == *s));
    let mut v = vec![];
    for t in talks.clone().filter(|t| t.state == End::Done) {
        let Some(end) = t.end else { continue };
        let mut n = 0;
        for (i, o) in t.out.iter().enumerate().filter(|o| o.1.0 == Kind::Tool) {
            for a in crate::who::calls_to(&o.1, shell) {
                let Some(command) = command_of(&a) else { continue };
                // the next request of the same session has the result
                let answered = talks.clone().filter(|x| x.who.id == t.who.id && x.start >= end - 0.5 && x.id != t.id && x.all.len() > t.all.len());
                let answered = answered.map(|x| x.start).min_by(f64::total_cmp);
                let from = t.when.get(i).map_or(t.start, |w| w.0);
                v.push(Call { key: (server, t.id, n), who: t.who.clone(), command, from, at: end, answered });
                n += 1;
            }
        }
    }
    v
}

fn command_of(a: &Value) -> Option<String> {
    let c = a.get("command").or(a.get("cmd")).or(a.get("script"))?;
    // ["bash", "-lc", "the command"]
    let s = c.as_str().or_else(|| c.as_array()?.last()?.as_str())?;
    (!s.trim().is_empty()).then(|| s.trim().to_string())
}

/// The text without what a shell needs to quote it.
fn bare(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && !matches!(c, '\'' | '"' | '\\')).collect()
}

// ---------------------------------------------------------------- lines

/// Output as a terminal would show it, line by line.
#[derive(Default)]
struct Lines {
    done: VecDeque<String>,
    line: Vec<u8>,
    /// the next text writes over the line
    back: bool,
    before: usize,
}

impl Lines {
    fn push(&mut self, s: &[u8]) {
        for &b in s {
            match b {
                b'\n' => {
                    let l = std::mem::take(&mut self.line);
                    self.done.push_back(clean(&String::from_utf8_lossy(&l)));
                    self.back = false;
                    if self.done.len() > LINES {
                        self.done.pop_front();
                        self.before += 1;
                    }
                }
                b'\r' => self.back = true,
                _ => {
                    if std::mem::take(&mut self.back) {
                        self.line.clear();
                    }
                    if self.line.len() < WIDTH {
                        self.line.push(b);
                    }
                }
            }
        }
    }

    fn all(&self) -> Vec<String> {
        let last = (!self.line.is_empty()).then(|| clean(&String::from_utf8_lossy(&self.line)));
        self.done.iter().cloned().chain(last).collect()
    }
}

// ---------------------------------------------------------------- where the text is

enum Source {
    Nowhere,
    /// a file that the output is written to, and how far it is read
    File(File, u64, Lines),
    /// what an add-on writes, and when it did so
    Addon(PathBuf, Option<SystemTime>),
}

/// A process: its number and when it began, in ticks since the machine was started.
type Process = (u32, u64);

struct Entry {
    call: Call,
    run: Run,
    process: Option<Process>,
    source: Source,
}

/// Parent and start of a process.
fn stat(pid: u32) -> Option<(u32, u64)> {
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let v: Vec<&str> = s[s.rfind(')')? + 1..].split_ascii_whitespace().collect();
    // it is over, and only waits for somebody to ask how it went
    if matches!(*v.first()?, "Z" | "X") {
        return None;
    }
    Some((v.get(1)?.parse().ok()?, v.get(19)?.parse().ok()?))
}

fn name_of(pid: u32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string()
}

/// Opens it only if it is a file. Reading from anything else could take text away from others.
fn open_file(p: impl AsRef<Path>) -> Option<File> {
    fs::metadata(&p).ok().filter(|m| m.is_file())?;
    let f = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(p).ok()?;
    // once more, as it may have changed in between
    f.metadata().ok()?.is_file().then_some(f)
}

fn seconds(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Does this process run the command? Claude Code has it inside of more text, and a shell
/// makes way for the command itself if it is a simple one.
fn is_it(args: &[String], bare_command: &str) -> bool {
    let shell = args.iter().skip(1).any(|a| a.len() < 5 && a.starts_with('-') && a.ends_with('c'));
    if shell {
        return args.last().is_some_and(|a| {
            let a = bare(a);
            a == bare_command || a.contains(&format!("eval{bare_command}"))
        });
    }
    bare(&args.concat()) == bare_command
}

/// Can it be a part of the command? OpenCode may start a shell of its own for it, or the program
/// takes the place of the shell.
fn may_be(args: &[String], bare_command: &str) -> bool {
    let program = args.first().map_or("", |a| a.rsplit('/').next().unwrap_or(a));
    let start: String = bare_command.chars().take(30).collect();
    args.len() > 1 && (!program.is_empty() && bare_command.contains(&bare(program)) || args.last().is_some_and(|a| bare(a).contains(&start)))
}

pub fn folder() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())?).join("llamatop"))
}

#[derive(Default)]
struct Finder {
    entries: Vec<Entry>,
    /// processes that are none of ours
    seen: HashSet<u32>,
    folder: Option<PathBuf>,
}

impl Finder {
    /// Takes over what is asked for.
    fn ask(&mut self, calls: Vec<Call>, now: f64) {
        for c in calls {
            if let Some(e) = self.entries.iter_mut().find(|e| e.call.key == c.key) {
                e.call = c;
            } else if c.answered.is_none() && now - c.at < LOST {
                let run = Run { command: c.command.clone(), harness: c.who.harness.clone(), start: c.at, ..Default::default() };
                self.entries.push(Entry { call: c, run, process: None, source: Source::Nowhere });
            }
        }
        let n = self.entries.len().saturating_sub(KEPT);
        self.entries.drain(..n);
    }

    fn look(&mut self, now: f64) {
        let open = |e: &&Entry| e.run.end.is_none();
        // also if the process is known: that alone does not give the text
        if self.entries.iter().filter(open).any(|e| matches!(e.source, Source::Nowhere)) {
            self.addons();
        }
        if self.entries.iter().filter(open).any(|e| !e.run.seen) {
            self.processes(now);
        }
        for i in 0..self.entries.len() {
            if self.entries[i].run.end.is_none() {
                self.read(i, now);
            }
        }
    }

    /// Commands that an add-on tells about.
    fn addons(&mut self) {
        let Some(dir) = &self.folder else { return };
        let taken: HashSet<&PathBuf> = self.entries.iter().filter_map(|e| if let Source::Addon(p, _) = &e.source { Some(p) } else { None }).collect();
        let files = fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.extension() == Some(OsStr::new("json")));
        let new: Vec<(PathBuf, Value)> = files.filter(|p| !taken.contains(p)).filter_map(|p| Some((p.clone(), read_addon(&p)?))).collect();
        for (p, v) in new {
            let (c, start) = (bare(v["command"].as_str().unwrap_or("")), v["start"].as_f64().unwrap_or(0.0) / 1000.0);
            let fits = |e: &&mut Entry| {
                let of = e.run.harness.is_empty() || v["harness"] == e.run.harness.as_str();
                of && e.run.end.is_none() && matches!(e.source, Source::Nowhere) && bare(&e.call.command) == c && start > e.call.from - 1.0
            };
            // the same command in two sessions
            let own = |e: &Entry| v["session"] == e.call.who.id.as_str();
            if let Some(e) = self.entries.iter_mut().filter(fits).max_by_key(|e| own(e)) {
                (e.run.seen, e.run.open, e.run.start) = (true, true, start);
                (e.source, e.process) = (Source::Addon(p, None), None);
            }
        }
    }

    fn processes(&mut self, now: f64) {
        let up = fs::read_to_string("/proc/uptime").ok().and_then(|s| s.split(' ').next()?.parse::<f64>().ok());
        let Some(up) = up else { return };
        let tick = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let pids: Vec<u32> = fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|f| f.file_name().to_str()?.parse().ok()).collect();
        let mut taken: HashSet<Process> = self.entries.iter().filter_map(|e| e.process).collect();
        let mut old = HashSet::with_capacity(pids.len());
        let mut found = vec![];
        for pid in pids {
            if self.seen.contains(&pid) {
                old.insert(pid);
                continue;
            }
            let Some((parent, ticks)) = stat(pid) else { continue };
            let start = now - (up - ticks as f64 / tick);
            // a new one may still become another program
            if now - start > 2.0 && self.entries.iter().all(|e| e.run.seen || e.run.end.is_some() || start < e.call.from - 1.0) {
                old.insert(pid);
                continue;
            }
            let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let args: Vec<String> = line.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
            if !args.is_empty() {
                found.push((start, pid, parent, ticks, args));
            }
        }
        self.seen = old;
        // the one that was there first is the outer one
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        let all: Vec<String> = self.entries.iter().filter(|e| e.run.end.is_none()).map(|e| bare(&e.call.command)).collect();
        for e in self.entries.iter_mut().filter(|e| e.run.end.is_none() && !e.run.seen) {
            let c = bare(&e.call.command);
            let f = found.iter().find(|(start, pid, parent, ticks, args)| {
                *start > e.call.from - 1.0
                    && !taken.contains(&(*pid, *ticks))
                    && (is_it(args, &c)
                        // several at once: one that is surely another command is not this one
                        || e.run.harness == "OpenCode"
                            && may_be(args, &c)
                            && !all.iter().any(|o| *o != c && is_it(args, o))
                            && name_of(*parent).starts_with("opencode-pty"))
                    // Claude Code has the session in the name of the file
                    && fs::read_link(format!("/proc/{pid}/fd/1")).map_or(true, |p| {
                        let p = p.to_string_lossy();
                        !(p.contains("/tasks/") && p.ends_with(".output")) || e.call.who.parent.is_some() || p.contains(e.call.who.id.as_str())
                    })
            });
            if let Some((start, pid, _, ticks, _)) = f {
                taken.insert((*pid, *ticks));
                (e.process, e.run.seen, e.run.start) = (Some((*pid, *ticks)), true, *start);
            }
        }
    }

    fn read(&mut self, i: usize, now: f64) {
        let used: Vec<(u64, u64)> = self
            .entries
            .iter()
            .filter_map(|e| if let Source::File(f, ..) = &e.source { f.metadata().ok() } else { None })
            .map(|m| (m.dev(), m.ino()))
            .collect();
        let e = &mut self.entries[i];
        // before the text is read, so that its end is not missed
        let gone = e.process.is_some_and(|(pid, t)| stat(pid).is_none_or(|s| s.1 != t));
        if let (Some((pid, _)), Source::Nowhere) = (e.process, &e.source)
            && let Some((f, from)) = output_file(pid, e.run.start, &used)
        {
            e.source = Source::File(f, from, Lines::default());
            e.run.open = true;
        }
        match &mut e.source {
            Source::Nowhere => {}
            Source::File(f, at, lines) => {
                let len = f.metadata().map_or(0, |m| m.len());
                if len < *at {
                    (*at, *lines) = (0, Lines::default());
                }
                if len > *at {
                    *at = (*at).max(len.saturating_sub(PIECE));
                    let mut b = vec![];
                    if f.seek(SeekFrom::Start(*at)).is_ok() && f.take(PIECE).read_to_end(&mut b).is_ok() {
                        *at += b.len() as u64;
                        lines.push(&b);
                        (e.run.lines, e.run.before) = (lines.all(), lines.before);
                    }
                }
            }
            Source::Addon(p, last) => {
                let t = fs::metadata(&*p).and_then(|m| m.modified()).ok();
                if t.is_none() {
                    e.run.end = Some(now);
                } else if t != *last
                    && let Some(v) = read_addon(p)
                {
                    *last = t;
                    let mut l = Lines { before: v["cut"].as_u64().unwrap_or(0) as usize, ..Default::default() };
                    l.push(v["text"].as_str().unwrap_or("").as_bytes());
                    (e.run.lines, e.run.before) = (l.all(), l.before);
                    e.run.ok = v["failed"].as_bool().map(|f| !f);
                    e.run.end = v["end"].as_f64().map(|t| t / 1000.0);
                }
            }
        }
        if gone {
            e.run.end = Some(now);
        } else if e.process.is_none() && e.run.end.is_none() {
            // a process that goes on after the answer works in the background
            e.run.end = e.call.answered.or((!e.run.seen && now - e.call.at > LOST).then_some(now));
        }
    }
}

fn read_addon(p: &Path) -> Option<Value> {
    let mut s = String::new();
    open_file(p)?.take(1 << 20).read_to_string(&mut s).ok()?;
    serde_json::from_str(&s).ok()
}

/// The file that the output of this process goes to, and where the output begins in it.
fn output_file(pid: u32, start: f64, used: &[(u64, u64)]) -> Option<(File, u64)> {
    if let Some(f) = open_file(format!("/proc/{pid}/fd/1")) {
        let m = f.metadata().ok()?;
        // a file that was there before has the text of others in it
        let from = if m.created().is_ok_and(|t| seconds(t) < start - 2.0) { m.len() } else { 0 };
        return Some((f, from));
    }
    // OpenCode has a process that reads the pipe and writes the file
    let parent = stat(pid)?.0;
    if !name_of(parent).starts_with("opencode-pty") {
        return None;
    }
    let mut best: Option<(f64, File)> = None;
    for l in fs::read_dir(format!("/proc/{parent}/fd")).ok()?.flatten() {
        if !fs::read_link(l.path()).is_ok_and(|p| p.extension() == Some(OsStr::new("out"))) {
            continue;
        }
        let Some(f) = open_file(l.path()) else { continue };
        let Ok(m) = f.metadata() else { continue };
        let off = (m.created().or(m.modified()).map_or(0.0, seconds) - start).abs();
        if off < 3.0 && !used.contains(&(m.dev(), m.ino())) && best.as_ref().is_none_or(|b| off < b.0) {
            best = Some((off, f));
        }
    }
    best.map(|b| (b.1, 0))
}

// ---------------------------------------------------------------- in the background

/// Follows the commands on a thread of its own.
#[derive(Default)]
pub struct Watcher {
    asked: Mutex<Option<Vec<Call>>>,
    runs: Mutex<HashMap<Key, Run>>,
    on: OnceLock<()>,
}

impl Watcher {
    pub fn ask(self: &Arc<Self>, calls: Vec<Call>) {
        *self.asked.lock().unwrap() = Some(calls);
        self.on.get_or_init(|| {
            let me = self.clone();
            std::thread::spawn(move || me.work());
        });
    }

    /// The commands of a server, by request.
    pub fn runs(&self, server: u64) -> HashMap<u64, Vec<Run>> {
        let mut v: Vec<(Key, Run)> = self.runs.lock().unwrap().iter().filter(|r| r.0.0 == server).map(|(k, r)| (*k, r.clone())).collect();
        v.sort_by_key(|r| r.0);
        let mut out: HashMap<u64, Vec<Run>> = HashMap::new();
        v.into_iter().for_each(|(k, r)| out.entry(k.1).or_default().push(r));
        out
    }

    fn work(&self) {
        let mut f = Finder { folder: folder(), ..Default::default() };
        loop {
            if let Some(c) = self.asked.lock().unwrap().take() {
                f.ask(c, crate::now());
            }
            if f.entries.iter().any(|e| e.run.end.is_none()) {
                f.look(crate::now());
                *self.runs.lock().unwrap() = f.entries.iter().map(|e| (e.call.key, e.run.clone())).collect();
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }
}

/// Tells the add-ons that somebody watches, and clears away what is left of programs that are gone.
pub fn announce() {
    let Some(dir) = folder() else { return };
    let _ = fs::DirBuilder::new().mode(0o700).create(&dir);
    loop {
        let _ = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(dir.join("watching"))
            .and_then(|f| f.set_modified(SystemTime::now()));
        for p in fs::read_dir(&dir).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.extension() == Some(OsStr::new("json"))) {
            let pid = p.file_stem().and_then(|s| s.to_str()?.split('-').next()?.parse::<u32>().ok());
            if pid.is_some_and(|p| stat(p).is_none()) {
                let _ = fs::remove_file(p);
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tap::tests::talk;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn call(command: &str, from: f64) -> Call {
        Call { key: (1, 1, 0), who: Who::default(), command: command.into(), from, at: from, answered: None }
    }

    fn until(f: &mut Finder, ok: impl Fn(&Run) -> bool) -> Run {
        for _ in 0..100 {
            f.look(crate::now());
            if ok(&f.entries[0].run) {
                return f.entries[0].run.clone();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{:?}", f.entries[0].run);
    }

    #[test]
    fn commands_in_an_answer() {
        let who = |t: Arc<Talk>, start: f64, end: f64, all: usize| {
            let mut t = (*t).clone();
            (t.who.id, t.start, t.end) = ("s".into(), start, Some(end));
            t.all = Arc::new((0..all).map(|_| Arc::new(("user".to_string(), "x".to_string()))).collect());
            Arc::new(t)
        };
        let out = "Bash {\"command\": \"make\\n\", \"n\": 1}\nread {\"command\": \"no\"}\nexec_command {\"cmd\": \"ls -l\"}\nshell {\"command\": [\"bash\", \"-lc\", \"pwd\"]}\nbash {\"command\": \"cut";
        let a = who(talk(1, vec![(Kind::Answer, "I run it".into()), (Kind::Tool, out.into())], vec![], End::Done), 1.0, 5.0, 2);
        let title = who(talk(2, vec![], vec![], End::Done), 6.0, 7.0, 1);
        let next = who(talk(3, vec![], vec![], End::Done), 9.0, 10.0, 4);
        let v = calls(7, [&a, &title].into_iter());
        assert_eq!(v.iter().map(|c| (c.key, c.command.as_str())).collect::<Vec<_>>(), [((7, 1, 0), "make"), ((7, 1, 1), "ls -l"), ((7, 1, 2), "pwd")]);
        assert_eq!((v[0].at, v[0].answered), (5.0, None));
        assert_eq!(calls(7, [&a, &title, &next].into_iter())[0].answered, Some(9.0));
    }

    #[test]
    fn lines_like_a_terminal() {
        let mut l = Lines::default();
        l.push(b"one\r\n 10%\r 50%\r100%\n\x1b[31mred\x1b[0m\ttab");
        assert_eq!(l.all(), ["one", "100%", "red    tab"]);
        l.push("é".repeat(5000).as_bytes());
        l.push("\nx".repeat(300).as_bytes());
        assert_eq!((l.all().len(), l.before, l.all().last().unwrap().as_str()), (LINES + 1, 102, "x"));
    }

    #[test]
    fn knows_the_process() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let c = bare("echo 'it is' \"$x\"");
        assert!(is_it(&a(&["/usr/bin/zsh", "-c", "source /x.sh && eval 'echo '\"'\"'it is'\"'\"' \"$x\"' < /dev/null && pwd"]), &c));
        assert!(is_it(&a(&["bash", "-lc", "echo 'it is' \"$x\""]), &c) && is_it(&a(&["ls", "-l", "/tmp"]), &bare("ls -l /tmp")));
        assert!(!is_it(&a(&["bash", "-c", "ls; echo 'it is' \"$x\""]), &c) && !is_it(&a(&["ls", "-l", "/tmp/a"]), &bare("ls -l /tmp")));
        let c = bare("ls -la /x; for f in /x/*; do cat $f; done");
        assert!(may_be(&a(&["/usr/bin/ls", "-la", "/x"]), &c) && !may_be(&a(&["ssh", "-n", "host", "ls /y"]), &c) && !may_be(&a(&["ls"]), &c));
    }

    #[test]
    fn follows_a_file_but_never_a_pipe() {
        let p = std::env::temp_dir().join(format!("llamatop-out-{}", std::process::id()));
        let command = "echo first; sleep 1; echo second; sleep 0.31";
        let run = |out: Stdio| Command::new("sh").args(["-c", command]).stdout(out).stdin(Stdio::null()).spawn().unwrap();
        let mut f = Finder::default();
        let now = crate::now();
        let mut child = run(File::create(&p).unwrap().into());
        f.ask(vec![call(command, now)], now);
        let r = until(&mut f, |r| !r.lines.is_empty());
        assert!(r.open && r.end.is_none() && r.lines == ["first"] && (r.start - now).abs() < 1.0, "{r:?}");
        // it is over although nobody has asked for its result yet
        let r = until(&mut f, |r| r.end.is_some());
        assert_eq!(r.lines, ["first", "second"]);
        child.wait().unwrap();
        fs::remove_file(p).unwrap();

        let mut f = Finder::default();
        let now = crate::now();
        let child = run(Stdio::piped());
        f.ask(vec![call(command, now)], now);
        let r = until(&mut f, |r| r.seen);
        assert!(!r.open);
        until(&mut f, |r| r.end.is_some());
        assert_eq!(child.wait_with_output().unwrap().stdout, b"first\nsecond\n");
    }

    #[test]
    fn listens_to_an_addon() {
        let dir = std::env::temp_dir().join(format!("llamatop-addon-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut f = Finder { folder: Some(dir.clone()), ..Default::default() };
        let (mut a, mut b) = (call("make all", 100.0), call("make all", 100.0));
        (a.key.2, a.who.id, b.who.id) = (1, "a".into(), "b".into());
        f.ask(vec![b, a], 100.0);
        let say = |s: &str| File::create(dir.join("1-1.json")).unwrap().write_all(s.as_bytes()).unwrap();
        say(r#"{"harness":"Pi","session":"a","command":"make all","start":101000,"cut":3,"text":"x\ny"}"#);
        f.look(102.0);
        let r = &f.entries[1].run;
        assert_eq!((r.open, r.start, r.lines.join(" "), r.before, r.end), (true, 101.0, "x y".into(), 3, None));
        assert!(!f.entries[0].run.seen);
        std::thread::sleep(Duration::from_millis(20));
        say(r#"{"harness":"Pi","session":"a","command":"make all","start":101000,"end":105500,"failed":true,"cut":3,"text":"x\nyz\n"}"#);
        f.look(106.0);
        let r = &f.entries[1].run;
        assert_eq!((r.end, r.ok, r.lines.join(" ")), (Some(105.5), Some(false), "x yz".into()));
        fs::remove_dir_all(dir).unwrap();
        // the other one ends with the next request
        f.entries[0].call.answered = Some(107.0);
        f.look(108.0);
        assert_eq!(f.entries[0].run.end, Some(107.0));
    }
}
