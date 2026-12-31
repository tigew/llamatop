//! Finding llama-server processes and collecting everything about one server.
//!
//! Only GET requests are ever sent. `/slots` counts as activity in llama-server: it restarts the
//! idle timer (`--sleep-idle-seconds` and the like) and wakes a sleeping server. So it is polled
//! only while something else (log, CPU use, metrics) says that the server works.

use crate::far::Far;
use crate::history::Setup;
use crate::logs::{LogState, Req};
use crate::system::{self, Proc, ProcSampler};
use crate::tap::{Note, Tap};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const HISTORY: usize = 4 * 3600;
/// how much of an existing log file is read at the start
const LOG_TAIL: u64 = 8 << 20;
/// without any sign of activity, `/slots` is asked this rarely
const BLIND_POLL: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Health {
    #[default]
    Connecting,
    Ok,
    Loading,
    Sleeping,
    /// the process runs, but nothing answers
    Unreachable(String),
    Stopped,
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub key: String,
    pub pid: Option<u32>,
    pub base: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub start: Option<f64>,
    pub unit: Option<String>,
    pub api_key: Option<String>,
    /// it is on another machine, behind a tunnel, and there it is this process
    pub far: Option<Arc<Far>>,
    pub far_pid: Option<u32>,
}

impl Info {
    /// The same for servers that start again on the same address.
    pub fn place(&self) -> String {
        match &self.far {
            Some(f) => f.place.clone(),
            None => self.base.clone().unwrap_or(self.key.clone()),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Slot {
    pub id: i64,
    pub task: i64,
    pub busy: bool,
    pub n_ctx: u64,
    pub tokens: u64,
    pub processed: u64,
    pub cached: u64,
    pub decoded: u64,
    pub remain: i64,
    pub gen_tps: Option<f64>,
    pub prompt_tps: Option<f64>,
}

#[derive(Default)]
pub struct Live {
    pub health: Health,
    pub since: Option<Instant>,
    pub props: Value,
    pub models: Vec<(String, String)>,
    pub slots: Vec<Slot>,
    pub slots_note: Option<String>,
    pub metrics: Option<HashMap<String, f64>>,
    pub log: LogState,
    pub log_source: String,
    pub proc: Option<Proc>,
    pub gen_hist: VecDeque<f32>,
    pub prompt_hist: VecDeque<f32>,
    pub last_tick: f64,
    last_count: u64,
    /// finished requests that `finished` gave away
    recorded: u64,
}

pub struct Server {
    pub info: Info,
    pub live: Mutex<Live>,
    pub refresh: AtomicBool,
    /// the text that goes through the server
    pub tap: Mutex<Tap>,
    pub(crate) stop: AtomicBool,
    journal: Mutex<Option<Child>>,
    pub(crate) helper: Mutex<Option<Child>>,
}

/// GET of a path: (status, body)
type Get<'a> = &'a dyn Fn(&str) -> Result<(u16, String), String>;

enum LogSource {
    File(PathBuf),
    Journal { pid: u32, user: bool },
    None(&'static str),
}

impl Server {
    pub fn start(info: Info, interval: Duration, listen: bool) -> Arc<Self> {
        let live = Live { log: LogState::new(info.start), props: Value::Null, ..Default::default() };
        let tap = Tap::new(info.place());
        let s = Arc::new(Server {
            info,
            live: Mutex::new(live),
            refresh: AtomicBool::new(false),
            tap: Mutex::new(tap),
            stop: AtomicBool::new(false),
            journal: Mutex::new(None),
            helper: Mutex::new(None),
        });
        let (a, b) = (s.clone(), s.clone());
        thread::spawn(move || a.http_loop(interval));
        thread::spawn(move || b.log_loop());
        if listen {
            let c = s.clone();
            thread::spawn(move || c.listen_loop());
        } else {
            s.tap.lock().unwrap().note = Note::Off("Switched off with --no-live.".into());
        }
        s
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
        for child in [&self.journal, &self.helper] {
            if let Some(mut c) = child.lock().unwrap().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.live.lock().unwrap().health == Health::Stopped
    }

    pub fn mark_stopped(&self) {
        let mut l = self.live.lock().unwrap();
        l.set_health(Health::Stopped);
        l.proc = None;
        l.slots.iter_mut().for_each(|s| s.busy = false);
        l.log.active.clear();
    }

    /// Once per tick: process numbers and one point of the speed history.
    pub fn tick(&self, ps: &mut ProcSampler, now: f64) {
        let proc = match &self.info.far {
            Some(f) => self.info.far_pid.and_then(|p| f.proc(p)),
            None => self.info.pid.and_then(|p| ps.sample(p)),
        };
        let mut l = self.live.lock().unwrap();
        l.proc = proc;
        let l = &mut *l;
        let last = std::mem::replace(&mut l.last_tick, now);
        let count = l.log.totals.requests;
        let new = count.saturating_sub(std::mem::replace(&mut l.last_count, count)) as usize;
        // Counted, not chosen by time: log times can be a second off. The time only keeps out
        // the old requests of a log that was just opened.
        let ended: Vec<Req> = l.log.done.iter().rev().take(new).filter(|r| last > 0.0 && r.end.is_some_and(|e| e > last - 3.0)).cloned().collect();
        let (g, p) = l.rates(&ended);
        push(&mut l.gen_hist, g as f32);
        push(&mut l.prompt_hist, p as f32);
        for r in &ended {
            if let Some(tps) = r.prompt_tps() {
                fill_back(&mut l.prompt_hist, (now - r.start) / (now - last), r.prompt_ms / 1000.0 / (now - last), tps as f32);
            }
        }
    }

    /// The requests that ended since the last call, with what the server is, for the history.
    pub fn finished(&self) -> Option<(Setup, Vec<Req>)> {
        let mut l = self.live.lock().unwrap();
        let l = &mut *l;
        // the model and the build are not known yet
        if l.props.is_null() {
            return None;
        }
        let count = l.log.totals.requests;
        if count < l.recorded {
            // the log began anew
            l.recorded = 0;
        }
        let mut new: Vec<Req> = l.log.done.iter().rev().take(count.saturating_sub(l.recorded) as usize).rev().cloned().collect();
        l.recorded = count;
        if l.log_source.starts_with("none") {
            // without a log there are the numbers at the end of the answers
            new.extend(self.tap.lock().unwrap().talks.iter().filter_map(|t| {
                let u = t.usage.as_ref().filter(|u| u.read_ms + u.wrote_ms > 0.0)?;
                Some(Req {
                    // unlike the number of any task
                    task: -(t.start * 1000.0) as i64,
                    start: t.start,
                    end: Some(t.end?),
                    cached: Some(u.cached),
                    prompt_tok: u.read,
                    prompt_ms: u.read_ms,
                    gen_tok: u.wrote,
                    gen_ms: u.wrote_ms,
                    ..Default::default()
                })
            }));
        }
        (!new.is_empty()).then(|| (Setup::of(&self.info, &l.props, crate::ui::model_name(&self.info, &l.props)), new))
    }

    fn http_loop(&self, interval: Duration) {
        let Some(base) = &self.info.base else {
            let mut l = self.live.lock().unwrap();
            l.set_health(Health::Unreachable("listens on a unix socket, HTTP data is off".into()));
            return;
        };
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .timeout_connect(Some(Duration::from_secs(3)))
            .http_status_as_error(false)
            .build()
            .into();
        let get = |path: &str| -> Result<(u16, String), String> {
            let mut r = agent.get(format!("{base}{path}"));
            if let Some(k) = &self.info.api_key {
                r = r.header("Authorization", format!("Bearer {k}"));
            }
            let mut r = r.call().map_err(|e| e.to_string())?;
            Ok((r.status().as_u16(), r.body_mut().read_to_string().map_err(|e| e.to_string())?))
        };

        let mut tracks: HashMap<i64, Track> = HashMap::new();
        let mut last_slots: Option<Instant> = None;
        let mut last_busy: Option<Instant> = None;
        while !self.stop.load(Relaxed) {
            let t = Instant::now();
            let up = match get("/health") {
                Err(e) => {
                    self.health(Health::Unreachable(e));
                    false
                }
                Ok((503, _)) => {
                    self.health(Health::Loading);
                    false
                }
                Ok((200, _)) => true,
                Ok((c, _)) => {
                    self.health(Health::Unreachable(format!("/health answers with HTTP {c}")));
                    false
                }
            };
            if !up {
                last_slots = None;
            } else if let Some((asleep, router)) = self.read_props(&get) {
                let polled = !asleep && !router && self.should_poll(last_slots, last_busy);
                if polled {
                    last_slots = Some(Instant::now());
                    if self.read_slots(&get, &mut tracks) {
                        last_busy = Some(Instant::now());
                    }
                }
                if !polled {
                    // the log or CPU says idle: do not leave a slot shown as busy
                    let mut l = self.live.lock().unwrap();
                    l.slots.iter_mut().for_each(|s| s.busy = false);
                }
                if !router && !asleep {
                    self.read_metrics(&get);
                }
            }
            // also when the server could not be asked, or the wait below would end at once
            self.refresh.store(false, Relaxed);
            let rest = interval.saturating_sub(t.elapsed()).max(Duration::from_millis(100));
            let end = Instant::now() + rest;
            while Instant::now() < end && !self.stop.load(Relaxed) && !self.refresh.load(Relaxed) {
                thread::sleep(Duration::from_millis(50).min(rest));
            }
        }
    }

    fn health(&self, h: Health) {
        let mut l = self.live.lock().unwrap();
        // the sampler may have seen the process end already
        if l.health != Health::Stopped {
            l.set_health(h);
        }
    }

    /// /props is answered without the task queue: it neither wakes the server nor counts as activity.
    /// Returns (asleep, router).
    fn read_props(&self, get: Get) -> Option<(bool, bool)> {
        match get("/props") {
            Ok((200, body)) => {
                let v: Value = serde_json::from_str(&body).ok()?;
                let asleep = v["is_sleeping"] == true;
                let router = v["role"] == "router";
                self.health(if asleep { Health::Sleeping } else { Health::Ok });
                let models = if router { get("/v1/models").ok().map(|(_, b)| parse_models(&b)).unwrap_or_default() } else { vec![] };
                let mut l = self.live.lock().unwrap();
                l.props = v;
                l.models = models;
                Some((asleep, router))
            }
            Ok((401 | 403, _)) => {
                self.health(Health::Ok);
                self.live.lock().unwrap().slots_note = Some("the server wants an API key: use --api-key or LLAMA_API_KEY".into());
                None
            }
            Ok((503, _)) => {
                self.health(Health::Loading);
                None
            }
            // the sleep state is unknown, so stay away from /slots
            Ok((c, _)) => {
                self.health(Health::Ok);
                self.live.lock().unwrap().slots_note = Some(format!("/props answers with HTTP {c}"));
                None
            }
            Err(e) => {
                self.health(Health::Unreachable(e));
                None
            }
        }
    }

    fn should_poll(&self, last_slots: Option<Instant>, last_busy: Option<Instant>) -> bool {
        if self.refresh.swap(false, Relaxed) {
            return true;
        }
        let Some(last) = last_slots else { return true };
        let l = self.live.lock().unwrap();
        let metrics_busy = l.metrics.as_ref().map(|m| m.get("requests_processing").copied().unwrap_or(0.0) > 0.0);
        let cpu_busy = l.proc.as_ref().map(|p| p.cpu_pct > 25.0);
        if !l.log.active.is_empty() || metrics_busy == Some(true) || cpu_busy == Some(true) {
            return true;
        }
        if last_busy.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            return true;
        }
        let blind = !l.log.tracks_requests && metrics_busy.is_none() && cpu_busy.is_none();
        blind && last.elapsed() > BLIND_POLL
    }

    /// Returns whether a slot is busy.
    fn read_slots(&self, get: Get, tracks: &mut HashMap<i64, Track>) -> bool {
        let (code, body) = match get("/slots") {
            Ok(x) => x,
            Err(e) => {
                self.live.lock().unwrap().slots_note = Some(format!("/slots: {e}"));
                return false;
            }
        };
        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let Some(arr) = v.as_array().filter(|_| code == 200) else {
            let msg = v["error"]["message"].as_str().map_or(format!("/slots answers with HTTP {code}"), crate::logs::sanitize);
            self.live.lock().unwrap().slots_note = Some(msg);
            return false;
        };
        let now = Instant::now();
        let slots: Vec<Slot> = arr
            .iter()
            .map(|s| {
                let mut s = parse_slot(s);
                tracks.entry(s.id).or_default().update(&mut s, now);
                s
            })
            .collect();
        let busy = slots.iter().any(|s| s.busy);
        let mut l = self.live.lock().unwrap();
        for s in slots.iter().filter(|s| s.busy) {
            // stock servers do not log the cache hits
            if let Some(r) = l.log.active.get_mut(&s.id).filter(|r| r.task == s.task) {
                r.cached = Some(r.cached.unwrap_or(0).max(s.cached));
            }
        }
        l.slots = slots;
        l.slots_note = None;
        busy
    }

    fn read_metrics(&self, get: Get) {
        if self.live.lock().unwrap().props["endpoint_metrics"] != true {
            return;
        }
        if let Ok((200, body)) = get("/metrics") {
            self.live.lock().unwrap().metrics = Some(parse_metrics(&body));
        }
    }

    fn log_loop(&self) {
        if let Some(far) = &self.info.far {
            return self.follow_far(far);
        }
        let src = match self.info.pid {
            Some(pid) => find_log(pid, &self.info),
            None => LogSource::None("a server given by URL has none in reach"),
        };
        let name = match &src {
            LogSource::File(p) => p.display().to_string(),
            LogSource::Journal { pid, .. } => format!("journal of pid {pid}"),
            LogSource::None(why) => format!("none: {why}"),
        };
        self.live.lock().unwrap().log_source = name;
        match src {
            LogSource::File(p) => self.follow_file(&p),
            LogSource::Journal { pid, user } => self.follow_journal(pid, user),
            LogSource::None(_) => {}
        }
    }

    fn feed(&self, lines: &[String]) {
        let now = crate::now();
        let mut l = self.live.lock().unwrap();
        lines.iter().for_each(|x| l.log.feed(x, now));
    }

    fn follow_file(&self, path: &PathBuf) {
        // a server that has just started may not have made its log yet
        let mut f = loop {
            match fs::File::open(path) {
                Ok(f) => break f,
                Err(_) if self.stop.load(Relaxed) => return,
                Err(_) => thread::sleep(Duration::from_millis(200)),
            }
        };
        let len = f.metadata().map_or(0, |m| m.len());
        let mut pos = len.saturating_sub(LOG_TAIL);
        let mut skip_first = pos > 0;
        let mut rest: Vec<u8> = vec![];
        while !self.stop.load(Relaxed) {
            let len = f.metadata().map_or(0, |m| m.len());
            if len < pos {
                pos = 0;
                rest.clear();
            }
            let mut buf = vec![];
            if len > pos
                && f.seek(SeekFrom::Start(pos)).is_ok()
                && let Ok(n) = (&mut f).take(LOG_TAIL).read_to_end(&mut buf)
            {
                pos += n as u64;
            }
            if buf.is_empty() {
                thread::sleep(Duration::from_millis(200));
                continue;
            }
            rest.extend(buf);
            let Some(end) = rest.iter().rposition(|&b| b == b'\n') else { continue };
            let tail = rest.split_off(end + 1);
            let mut lines: Vec<String> = String::from_utf8_lossy(&rest).lines().map(String::from).collect();
            rest = tail;
            if std::mem::take(&mut skip_first) {
                lines.remove(0);
            }
            self.feed(&lines);
        }
    }

    fn follow_far(&self, far: &Far) {
        let name = |n: String| self.live.lock().unwrap().log_source = n;
        if self.info.far_pid.is_none() {
            return name("none: its process was not found on the other machine".into());
        }
        name(format!("the log on {}", far.name));
        let mut pos = None;
        while !self.stop.load(Relaxed) {
            far.follow(&self.info, &mut pos, &self.journal, name, |l| self.feed(&[String::from_utf8_lossy(&l).trim_end().to_string()]));
            if let Some(mut c) = self.journal.lock().unwrap().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            for _ in 0..50 {
                if self.stop.load(Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    fn follow_journal(&self, pid: u32, user: bool) {
        let mut c = Command::new("journalctl");
        if user {
            c.arg("--user");
        }
        c.args([&format!("_PID={pid}"), "-b", "-q", "-f", "-n", "20000", "-o", "cat"]);
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let Ok(mut child) = c.spawn() else {
            self.live.lock().unwrap().log_source = "none: journalctl does not start".into();
            return;
        };
        let out = child.stdout.take().unwrap();
        *self.journal.lock().unwrap() = Some(child);
        if self.stop.load(Relaxed) {
            return self.stop();
        }
        let mut r = BufReader::new(out);
        let mut raw = vec![];
        let mut lines = vec![];
        while let Ok(n) = r.read_until(b'\n', &mut raw) {
            if n == 0 {
                break;
            }
            lines.push(String::from_utf8_lossy(&raw).into_owned());
            raw.clear();
            if r.buffer().is_empty() || lines.len() > 1000 {
                self.feed(&std::mem::take(&mut lines));
            }
        }
    }
}

impl Live {
    fn set_health(&mut self, h: Health) {
        if self.health != h {
            self.health = h;
            self.since = Some(Instant::now());
        }
    }

    /// Tokens per second right now: (generation, prompt), all slots together. A request that began
    /// and ended since the last reading counts with its average, or short requests would leave no trace.
    fn rates(&self, ended: &[Req]) -> (f64, f64) {
        let (mut g, mut p) = (0.0, 0.0);
        let mut seen = false;
        for s in self.slots.iter().filter(|s| s.busy) {
            seen = true;
            let r = self.log.active.get(&s.id).filter(|r| r.task == s.task);
            if s.decoded > 0 {
                g += s.gen_tps.or(r.and_then(|r| r.live_gen_tps)).unwrap_or(0.0);
            } else {
                p += s.prompt_tps.filter(|&x| x > 0.0).or(r.and_then(|r| r.live_prompt_tps)).unwrap_or(0.0);
            }
        }
        if !seen {
            for r in self.log.active.values() {
                g += r.live_gen_tps.unwrap_or(0.0);
                p += r.live_prompt_tps.unwrap_or(0.0);
            }
        }
        if g == 0.0 {
            g = mean(ended.iter().filter_map(|r| r.gen_tps()));
        }
        (g, p)
    }
}

fn mean(it: impl Iterator<Item = f64>) -> f64 {
    let (s, n) = it.fold((0.0, 0), |(s, n), x| (s + x, n + 1));
    if n == 0 { 0.0 } else { s / n as f64 }
}

/// The log tells the speed of a prompt only when the whole request is done, and a short prompt is
/// over between two readings. So its speed is written into the past, where nothing was seen.
/// `ago` and `len` are counted in readings.
fn fill_back(h: &mut VecDeque<f32>, ago: f64, len: f64, v: f32) {
    let first = h.len() as f64 - 1.0 - ago;
    for i in first.round() as i64..=(first + len).round() as i64 {
        if let Some(x) = usize::try_from(i).ok().and_then(|i| h.get_mut(i)).filter(|x| **x == 0.0) {
            *x = v;
        }
    }
}

pub fn push(h: &mut VecDeque<f32>, v: f32) {
    h.push_back(v);
    if h.len() > HISTORY {
        h.pop_front();
    }
}

/// Counter readings of one slot, to get speeds from their differences.
#[derive(Default)]
struct Track {
    task: i64,
    seen: VecDeque<(Instant, u64, u64)>,
}

impl Track {
    fn update(&mut self, s: &mut Slot, now: Instant) {
        if !s.busy || s.task != self.task || self.seen.back().is_some_and(|b| s.decoded < b.1 || s.processed < b.2) {
            self.seen.clear();
        }
        self.task = s.task;
        if !s.busy {
            return;
        }
        self.seen.push_back((now, s.decoded, s.processed));
        while self.seen.front().is_some_and(|f| now - f.0 > Duration::from_secs(15)) {
            self.seen.pop_front();
        }
        // prompts move in steps of a whole batch, so they need a longer window
        s.gen_tps = self.rate(now, 4.0, |x| x.1);
        s.prompt_tps = self.rate(now, 15.0, |x| x.2);
    }

    fn rate(&self, now: Instant, window: f64, val: impl Fn(&(Instant, u64, u64)) -> u64) -> Option<f64> {
        let last = self.seen.back()?;
        // generation starts in the middle of the window: leave out the readings before it
        let first = self.seen.iter().find(|x| (now - x.0).as_secs_f64() <= window && val(x) > 0)?;
        let dt = (last.0 - first.0).as_secs_f64();
        (dt > 0.2).then(|| (val(last) - val(first)) as f64 / dt)
    }
}

fn parse_slot(v: &Value) -> Slot {
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    // an object in older servers, an array in newer ones
    let next = if v["next_token"].is_array() { &v["next_token"][0] } else { &v["next_token"] };
    Slot {
        id: v["id"].as_i64().unwrap_or(0),
        task: v["id_task"].as_i64().unwrap_or(-1),
        busy: v["is_processing"] == true,
        n_ctx: n("n_ctx"),
        tokens: n("n_prompt_tokens"),
        processed: n("n_prompt_tokens_processed"),
        cached: n("n_prompt_tokens_cache"),
        decoded: next["n_decoded"].as_u64().unwrap_or(0),
        remain: next["n_remain"].as_i64().unwrap_or(-1),
        ..Default::default()
    }
}

fn parse_metrics(text: &str) -> HashMap<String, f64> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.contains('{'))
        .filter_map(|l| {
            let (k, v) = l.split_once(' ')?;
            Some((k.strip_prefix("llamacpp:")?.to_string(), v.trim().parse().ok()?))
        })
        .collect()
}

fn parse_models(text: &str) -> Vec<(String, String)> {
    let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let list = v["data"].as_array().cloned().unwrap_or_default();
    list.iter().map(|m| (m["id"].as_str().unwrap_or("?").to_string(), m["status"]["value"].as_str().unwrap_or("").to_string())).collect()
}

/// The value of a command line flag ("--port 1" or "--port=1").
pub fn arg<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
    args.iter().enumerate().rev().find_map(|(i, a)| {
        if names.contains(&a.as_str()) {
            return args.get(i + 1).map(String::as_str);
        }
        let (k, v) = a.split_once('=')?;
        names.contains(&k).then_some(v)
    })
}

pub fn is_secret(name: &str) -> bool {
    let n = name.trim_start_matches('-').to_uppercase().replace('-', "_");
    n.ends_with("API_KEY") || n.ends_with("_TOKEN") || n.contains("SECRET") || n.contains("PASSWORD")
}

/// All llama-server processes: (pid, start ticks).
pub fn scan() -> Vec<(u32, u64)> {
    let Ok(dir) = fs::read_dir("/proc") else { return vec![] };
    let mut v: Vec<_> = dir
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| match fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim() {
            "llama-server" => true,
            // the all-in-one binary
            "llama" => read_nul(pid, "cmdline").get(1).is_some_and(|a| a == "serve" || a == "server"),
            _ => false,
        })
        .filter_map(|pid| Some((pid, system::start_ticks(pid)?)))
        .collect();
    v.sort();
    v
}

fn read_nul(pid: u32, file: &str) -> Vec<String> {
    let raw = fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
    raw.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

pub fn key_of(pid: u32, ticks: u64) -> String {
    format!("{pid}@{ticks}")
}

/// None while the process is not ready to be read (it is between fork and exec, or gone).
pub fn inspect(pid: u32, ticks: u64, api_key: Option<&str>) -> Option<Info> {
    let args = read_nul(pid, "cmdline");
    if args.is_empty() {
        return None;
    }
    let env: Vec<(String, String)> = read_nul(pid, "environ").iter().filter_map(|e| e.split_once('=').map(|(a, b)| (a.into(), b.into()))).collect();
    let var = |k: &str| env.iter().find(|e| e.0 == k).map(|e| e.1.as_str());
    let host = arg(&args, &["--host"]).or(var("LLAMA_ARG_HOST")).unwrap_or("127.0.0.1");
    let port = arg(&args, &["--port"]).or(var("LLAMA_ARG_PORT")).unwrap_or("8080");
    let tls = arg(&args, &["--ssl-cert-file"]).or(var("LLAMA_ARG_SSL_CERT_FILE")).is_some();
    let key = key_in(&args, &env).or(api_key);
    let unit = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok().and_then(|c| {
        let last = c.lines().find_map(|l| l.strip_prefix("0::"))?.rsplit('/').next()?.to_string();
        (last.ends_with(".service") || last.ends_with(".scope")).then_some(last)
    });
    let shown = ["LLAMA_", "LLM_", "GGML_", "CUDA_", "HF_", "OMP_"];
    Some(Info {
        key: key_of(pid, ticks),
        pid: Some(pid),
        base: base_url(host, port, tls),
        start: system::start_epoch(ticks),
        unit,
        api_key: key.map(String::from),
        far: None,
        far_pid: None,
        env: {
            let mut e: Vec<_> = env.iter().filter(|e| shown.iter().any(|p| e.0.starts_with(p))).cloned().collect();
            e.sort();
            e
        },
        args,
    })
}

/// The first API key that the server takes.
pub fn key_in<'a>(args: &'a [String], env: &'a [(String, String)]) -> Option<&'a str> {
    let var = env.iter().find(|e| e.0 == "LLAMA_API_KEY").map(|e| e.1.as_str());
    arg(args, &["--api-key"]).or(var).and_then(|k| k.split(',').next())
}

fn base_url(host: &str, port: &str, tls: bool) -> Option<String> {
    if host.ends_with(".sock") {
        return None;
    }
    let host = match host.split(',').next().unwrap_or(host) {
        "0.0.0.0" | "" => "127.0.0.1".to_string(),
        "::" => "[::1]".to_string(),
        h if h.contains(':') && !h.starts_with('[') => format!("[{h}]"),
        h => h.to_string(),
    };
    Some(format!("{}://{host}:{port}", if tls { "https" } else { "http" }))
}

pub fn remote(url: &str, api_key: Option<&str>) -> Info {
    let url = url.trim_end_matches('/');
    let url = if url.contains("://") { url.to_string() } else { format!("http://{url}") };
    Info { key: url.clone(), base: Some(url), api_key: api_key.map(String::from), ..Default::default() }
}

pub fn log_file(info: &Info) -> Option<&str> {
    let var = |k: &str| info.env.iter().find(|e| e.0 == k).map(|e| e.1.as_str());
    arg(&info.args, &["--log-file"]).or(var("LLAMA_LOG_FILE")).or(var("LLAMA_ARG_LOG_FILE"))
}

fn find_log(pid: u32, info: &Info) -> LogSource {
    if let Some(f) = log_file(info) {
        let cwd = fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_default();
        return LogSource::File(cwd.join(f));
    }
    for fd in [2, 1] {
        let Ok(p) = fs::read_link(format!("/proc/{pid}/fd/{fd}")) else {
            return LogSource::None("the process belongs to another user");
        };
        if p.to_string_lossy().starts_with("socket:") {
            let cg = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
            return LogSource::Journal { pid, user: cg.contains("/user@") };
        }
        if p.is_file() {
            return LogSource::File(p);
        }
    }
    LogSource::None("the server writes to a terminal or a pipe (start it with --log-file)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_args() {
        let a: Vec<String> = ["x", "--port", "1", "--host=::", "--api-key", "k"].map(String::from).to_vec();
        assert_eq!(arg(&a, &["--port"]), Some("1"));
        assert_eq!(arg(&a, &["--host"]), Some("::"));
        assert_eq!(base_url("0.0.0.0", "8080", false).unwrap(), "http://127.0.0.1:8080");
        assert_eq!(base_url("::", "1", true).unwrap(), "https://[::1]:1");
        assert_eq!(base_url("/tmp/a.sock", "1", false), None);
        assert_eq!(remote("box:80/", None).base.unwrap(), "http://box:80");
        assert!(is_secret("--api-key") && is_secret("HF_TOKEN") && !is_secret("LLAMA_TOKEN_CACHE"));
    }

    #[test]
    fn a_log_that_comes_later() {
        let path = std::env::temp_dir().join(format!("llamatop-late-{}.log", std::process::id()));
        let _ = fs::remove_file(&path);
        let s = Arc::new(Server {
            info: Info::default(),
            live: Mutex::default(),
            refresh: false.into(),
            stop: false.into(),
            journal: Mutex::new(None),
            helper: Mutex::new(None),
            tap: Mutex::default(),
        });
        let (a, p) = (s.clone(), path.clone());
        let t = thread::spawn(move || a.follow_file(&p));
        thread::sleep(Duration::from_millis(100));
        fs::write(&path, crate::logs::tests::FULL).unwrap();
        for _ in 0..50 {
            thread::sleep(Duration::from_millis(50));
            if s.live.lock().unwrap().log.totals.requests > 0 {
                break;
            }
        }
        s.stop();
        t.join().unwrap();
        fs::remove_file(&path).unwrap();
        assert!(s.live.lock().unwrap().log.totals.requests > 0);
    }

    #[test]
    fn slot_forms() {
        let new = r#"{"id":0,"n_ctx":140032,"is_processing":true,"id_task":7,"n_prompt_tokens":28685,"n_prompt_tokens_processed":26637,"n_prompt_tokens_cache":5,"next_token":[{"n_remain":512,"n_decoded":3}]}"#;
        let s = parse_slot(&serde_json::from_str(new).unwrap());
        assert_eq!((s.task, s.tokens, s.processed, s.cached, s.decoded, s.busy), (7, 28685, 26637, 5, 3, true));
        let old = r#"{"id":1,"is_processing":false,"next_token":{"n_decoded":9}}"#;
        assert_eq!(parse_slot(&serde_json::from_str(old).unwrap()).decoded, 9);
        assert_eq!(parse_slot(&Value::Null).task, -1);
    }

    #[test]
    fn speed_from_two_readings() {
        let t0 = Instant::now();
        let mut t = Track::default();
        let mut s = Slot { busy: true, task: 1, ..Default::default() };
        t.update(&mut s, t0);
        s.decoded = 100;
        t.update(&mut s, t0 + Duration::from_secs(1));
        assert_eq!(s.gen_tps, None);
        s.decoded = 150;
        t.update(&mut s, t0 + Duration::from_secs(2));
        assert_eq!(s.gen_tps, Some(50.0));
        // a new request starts from zero again
        let mut s = Slot { busy: true, task: 2, decoded: 5, ..Default::default() };
        t.update(&mut s, t0 + Duration::from_secs(3));
        assert_eq!(s.gen_tps, None);
    }

    #[test]
    fn a_short_request_reaches_the_charts() {
        let info = Info { start: Some(1000.0), ..Default::default() };
        let live = Live { log: LogState::new(info.start), ..Default::default() };
        let s = Server {
            info,
            live: Mutex::new(live),
            refresh: false.into(),
            stop: false.into(),
            journal: Mutex::new(None),
            helper: Mutex::new(None),
            tap: Mutex::default(),
        };
        let mut ps = ProcSampler::default();
        // the request in FULL ends at 1000 + 2793.77, which is before the reading at 3794.5
        for t in 0..15 {
            s.tick(&mut ps, 3780.5 + t as f64);
        }
        crate::logs::tests::FULL.lines().for_each(|x| s.live.lock().unwrap().log.feed(x, 0.0));
        s.tick(&mut ps, 3795.5);
        s.tick(&mut ps, 3796.5);
        let l = s.live.lock().unwrap();
        let shown = |h: &VecDeque<f32>| h.iter().filter(|x| **x > 0.0).map(|x| x.round()).collect::<Vec<_>>();
        assert_eq!((shown(&l.gen_hist), shown(&l.prompt_hist)), (vec![60.0], vec![191.0]));
        assert_eq!(l.prompt_hist.iter().position(|x| *x > 0.0), Some(1), "at the start of the request");
    }

    #[test]
    fn short_prompts_show_in_the_past() {
        let mut h: VecDeque<f32> = [0.0, 0.0, 7.0, 0.0, 0.0, 0.0].into();
        fill_back(&mut h, 4.0, 2.1, 50.0);
        assert_eq!(h, [0.0, 50.0, 7.0, 50.0, 0.0, 0.0]);
        fill_back(&mut h, 900.0, 0.1, 9.0); // older than the chart
        fill_back(&mut h, -3.0, 0.1, 9.0); // clocks that disagree
        assert_eq!(h, [0.0, 50.0, 7.0, 50.0, 0.0, 0.0]);
    }

    #[test]
    fn metrics_text() {
        let m = parse_metrics("# HELP a b\nllamacpp:requests_deferred 2\nllamacpp:x{a=\"1\"} 3\nllamacpp:p 1.5e+3\n");
        assert_eq!((m["requests_deferred"], m["p"], m.len()), (2.0, 1500.0, 2));
    }

    fn poll(s: &Server) -> bool {
        s.should_poll(Some(Instant::now()), None)
    }

    #[test]
    fn slots_are_left_alone_when_idle() {
        let mk = || Server {
            info: Info::default(),
            live: Mutex::new(Live::default()),
            refresh: false.into(),
            stop: false.into(),
            journal: Mutex::new(None),
            helper: Mutex::new(None),
            tap: Mutex::default(),
        };
        let s = mk();
        assert!(s.should_poll(None, None), "the first look");
        s.live.lock().unwrap().proc = Some(Proc::default());
        assert!(!poll(&s), "idle");
        s.live.lock().unwrap().log.feed("slot launch_slot_: id  0 | task 1 | processing task, is_child = 0", 0.0);
        assert!(poll(&s), "the log shows a request");
        let s = mk();
        s.live.lock().unwrap().proc = Some(Proc { cpu_pct: 300.0, ..Default::default() });
        assert!(poll(&s), "CPU use, no log");
        let s = mk();
        s.refresh.store(true, Relaxed);
        assert!(poll(&s) && !poll(&s), "one look on request");
    }
}
