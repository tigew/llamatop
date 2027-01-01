//! The text that goes through a server: packets -> TCP streams -> HTTP -> prompt, thinking, answer.
//!
//! All of it is a pure function of the packets, which come from the helper llamatop-tap.
//! Everything here is untrusted and may start in the middle or have holes.

use crate::cache::{self, Change};
use crate::packet::{self, Segment};
use crate::template::{Cutter, Named};
use crate::who::{self, Who};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// a request or answer above this size is not kept
const MAX_BODY: usize = 96 << 20;
const MAX_HEAD: usize = 64 << 10;
/// packets that wait for a missing one: after this many bytes or seconds it counts as lost
const MAX_HELD: usize = 4 << 20;
const MAX_WAIT: f64 = 1.0;
/// finished requests stay for looking back, up to this many and this much text
const KEEP_DONE: usize = 200;
const KEEP_TEXT: usize = 8 << 20;
const MAX_CONNS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Thinking,
    Answer,
    Tool,
    /// the model went on with the turn of somebody else
    Turn(&'static str),
}

impl Named for Kind {
    fn named(role: &str) -> Kind {
        match role {
            "assistant" => Kind::Answer,
            "thinking" => Kind::Thinking,
            "tool call" => Kind::Tool,
            r => Kind::Turn(["user", "system", "developer", "tool", "tools"].into_iter().find(|x| *x == r).unwrap_or("other")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum End {
    Running,
    Done,
    /// the connection closed before the end
    Cut,
    Error(String),
}

/// A message: (role, text). Requests that have the same one share it.
pub type Msg = Arc<(String, String)>;

/// Token counts and times, from the end of the answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    /// tokens of the prompt that came from the cache, and that had to be read
    pub cached: u64,
    pub read: u64,
    pub read_ms: f64,
    pub wrote: u64,
    pub wrote_ms: f64,
}

/// One request and what came back.
#[derive(Clone, Debug)]
pub struct Talk {
    pub id: u64,
    /// the program that asked, from its User-Agent
    pub from: String,
    pub who: Who,
    /// what a subagent was asked to do, in the words of the call that made it
    pub task: Option<String>,
    pub start: f64,
    pub first: Option<f64>,
    pub end: Option<f64>,
    pub state: End,
    /// (role, text), without what an earlier request already had. None if the request was not
    /// seen or not readable.
    pub prompt: Option<Arc<Vec<Msg>>>,
    /// messages left out of `prompt` at its start, and their length
    pub known: (usize, usize),
    /// the whole prompt
    pub all: Arc<Vec<Msg>>,
    /// how it differs from the earlier request that is most like it
    pub change: Option<Change>,
    pub usage: Option<Usage>,
    /// one number for each message, the left out ones included
    keys: Arc<Vec<u64>>,
    pub streams: bool,
    pub out: Vec<(Kind, String)>,
    /// first and last moment of each part of `out`
    pub when: Vec<(f64, f64)>,
    /// finds the marks of a chat template in the text of this kind
    cutter: Option<(Kind, Cutter)>,
}

/// Whether the traffic can be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Note {
    #[default]
    Starting,
    On,
    /// the helper is there but may not read packets yet
    NeedsGrant(PathBuf),
    /// its text goes another way, so there is nothing to read here and nothing to repair
    Elsewhere,
    Off(String),
}

#[derive(Default)]
pub struct Tap {
    place: String,
    pub note: Note,
    pub ports: Vec<u16>,
    pub talks: VecDeque<Arc<Talk>>,
    conns: HashMap<(IpAddr, u16), Conn>,
    next_id: u64,
}

struct Conn {
    up: Flow,
    down: Flow,
    req: Http,
    res: Http,
    talk: Option<u64>,
    /// the last request seen does not write text (`GET /slots` and so on)
    skip: bool,
    last: f64,
}

impl Conn {
    fn new(now: f64) -> Self {
        Conn { up: Flow::default(), down: Flow::default(), req: Http::new(true), res: Http::new(false), talk: None, skip: false, last: now }
    }
}

/// each server counts its requests from another number, so that no two are the same
static SERVERS: AtomicU64 = AtomicU64::new(1);

impl Tap {
    pub fn new(place: String) -> Self {
        Tap { place, next_id: SERVERS.fetch_add(1, Relaxed) << 32, ..Default::default() }
    }

    pub fn packet(&mut self, p: &[u8], now: f64) {
        let Some(s) = packet::parse(p) else { return };
        let up = self.ports.contains(&s.dst.1);
        if !up && !self.ports.contains(&s.src.1) {
            return;
        }
        let key = if up { s.src } else { s.dst };
        if up && s.syn {
            // the client's port is used again
            self.close(key, now);
        }
        if !self.conns.contains_key(&key) {
            if s.data.is_empty() && !s.syn {
                return;
            }
            if self.conns.len() >= MAX_CONNS
                && let Some(old) = self.conns.iter().min_by(|a, b| a.1.last.total_cmp(&b.1.last)).map(|c| *c.0)
            {
                self.close(old, now);
            }
        }
        let c = self.conns.entry(key).or_insert_with(|| Conn::new(now));
        c.last = now;
        let bits = if up { c.up.push(&s, now) } else { c.down.push(&s, now) };
        let mut events = vec![];
        for b in bits {
            if up {
                c.req.feed(b, &mut events)
            } else {
                c.res.feed(b, &mut events)
            };
        }
        for e in events {
            self.event(key, up, e, now);
        }
        if s.rst || s.fin {
            if let Some(c) = self.conns.get_mut(&key)
                && s.fin
                && !up
                && c.res.until_close()
            {
                let mut events = vec![];
                c.res.finish(&mut events);
                events.into_iter().for_each(|e| self.event(key, up, e, now));
            }
            self.close(key, now);
        }
    }

    /// Nothing more comes on this connection.
    fn close(&mut self, key: (IpAddr, u16), now: f64) {
        if let Some(id) = self.conns.remove(&key).and_then(|c| c.talk) {
            self.end(id, End::Cut, now);
        }
    }

    /// The helper stopped or lost its place: what runs now cannot be followed any more.
    pub fn reset(&mut self, now: f64) {
        for k in self.conns.keys().copied().collect::<Vec<_>>() {
            self.close(k, now);
        }
    }

    fn end(&mut self, id: u64, state: End, now: f64) {
        if let Some(a) = self.talks.iter_mut().find(|t| t.id == id && t.state == End::Running) {
            let t = Arc::make_mut(a);
            t.flush();
            t.state = state;
            t.end = Some(now);
            crate::textlog::give(a);
        }
        let mut size: usize = self.talks.iter().map(|t| t.size()).sum();
        let mut done = self.talks.iter().filter(|t| t.end.is_some()).count();
        while done > KEEP_DONE || done > 1 && size > KEEP_TEXT {
            let old = self.talks.iter().position(|t| t.end.is_some()).unwrap();
            size -= self.talks.remove(old).map_or(0, |t| t.size());
            done -= 1;
        }
    }

    /// A server that starts again on the same address goes on with the text of the one before.
    pub fn inherit(&mut self, old: &Tap) {
        for t in old.talks.iter().rev().filter(|t| t.end.is_some()) {
            self.talks.push_front(t.clone());
        }
    }

    fn begin(&mut self, head: &Head, body: Option<&Value>, streams: bool, now: f64) -> u64 {
        let seen = body.is_some();
        crate::textlog::works(now);
        let prompt = body.map(prompt_of).unwrap_or_default();
        let keys: Vec<u64> = prompt.iter().map(key_of).collect();
        let (who, task) = self.sender(head, body.unwrap_or(&Value::Null), &prompt, &keys, now);
        let n = self.seen_before(&prompt, &keys);
        // what an earlier request has too is kept only once
        let old: HashMap<u64, &Msg> = self.talks.iter().flat_map(|t| t.keys.iter().copied().zip(t.all.iter())).collect();
        let share = |(m, k): ((String, String), &u64)| match old.get(k) {
            Some(o) if *o.as_ref() == m => Arc::clone(o),
            _ => Arc::new(m),
        };
        let all: Vec<Msg> = prompt.into_iter().zip(&keys).map(share).collect();
        self.next_id += 1;
        self.talks.push_back(Arc::new(Talk {
            id: self.next_id,
            from: head.agent.clone(),
            who,
            task,
            start: now,
            first: None,
            end: None,
            state: End::Running,
            prompt: seen.then(|| Arc::new(all[n..].to_vec())),
            streams,
            out: vec![],
            when: vec![],
            cutter: None,
            known: (n, all[..n].iter().map(|m| m.1.len()).sum()),
            change: self.nearest(&all).map(|t| cache::compare(t, &all)),
            usage: None,
            keys: Arc::new(keys),
            all: Arc::new(all),
        }));
        self.next_id
    }

    fn sender(&self, head: &Head, body: &Value, prompt: &[(String, String)], keys: &[u64], now: f64) -> (Who, Option<String>) {
        let system = prompt.iter().find(|m| m.0 == "system" || m.0 == "developer").map_or("", |m| &m.1);
        let title = head.sender.iter().find(|h| h.0 == "x-title").map(|h| h.1.as_str());
        // without a head it was on its way before anybody listened
        let harness = if head.path.is_empty() { "began earlier".into() } else { who::harness(&head.agent, title, system) };
        let (id, mut parent) = who::named(&head.sender, body);
        let talks = || self.talks.iter().map(|t| &**t);
        let id = id.unwrap_or_else(|| who::guess(&harness, keys, talks(), now));
        let mut task = None;
        if let Some(t) = talks().rev().find(|t| t.who.id == id && t.task.is_some()) {
            (parent, task) = (parent.or(t.who.parent.clone()), t.task.clone());
        } else if parent.is_some() || talks().filter(|t| t.who.id == id).count() < 5 {
            let text = prompt.iter().filter(|m| m.0 == "user").map(|m| m.1.as_str()).collect::<Vec<_>>().join("\n");
            if let Some((p, t)) = who::spawner(&harness, &id, &text, talks()) {
                (parent, task) = (parent.or(Some(p)), Some(t));
            }
        }
        (Who { place: self.place.clone(), harness, id, parent }, task)
    }

    /// The earlier request that has the longest beginning in common with this prompt. The last one
    /// if there are several.
    fn nearest(&self, new: &[Msg]) -> Option<&Talk> {
        let common = |t: &Talk| {
            let n = t.all.iter().zip(new).take_while(|(a, b)| a == b).count();
            let more =
                t.all.get(n).zip(new.get(n)).filter(|(a, b)| a.0 == b.0).map_or(0, |(a, b)| a.1.bytes().zip(b.1.bytes()).take_while(|(a, b)| a == b).count());
            (new[..n].iter().map(|m| m.1.len()).sum::<usize>() + more, t.id)
        };
        self.talks.iter().filter(|t| !t.all.is_empty() && !new.is_empty()).max_by_key(|t| common(t)).map(|t| &**t)
    }

    /// Programs send the whole conversation each time. This counts the messages at the start that
    /// an earlier request had, and the answer to it, which is on the screen as its output.
    fn seen_before(&self, p: &[(String, String)], keys: &[u64]) -> usize {
        let same = |t: &Talk| t.keys.iter().zip(keys).take_while(|(a, b)| a == b).count();
        let Some(best) = self.talks.iter().max_by_key(|t| same(t)) else { return 0 };
        let mut n = same(best);
        if n > 0 && n == best.keys.len() && !best.out.is_empty() {
            n += p[n..].iter().take_while(|m| ["assistant", "thinking", "tool call"].contains(&m.0.as_str())).count();
        }
        // something new is always shown, also when a request is just sent again
        n.min(p.len().saturating_sub(1))
    }

    fn event(&mut self, key: (IpAddr, u16), up: bool, e: Event, now: f64) {
        let Some(c) = self.conns.get_mut(&key) else { return };
        match (up, e) {
            (true, Event::Head(h)) => {
                c.skip = !h.writes_text();
                c.req.keep = !c.skip;
            }
            (true, Event::End(body)) => {
                let (skip, head, old) = (c.skip, c.req.head.clone(), c.talk.take());
                if let Some(id) = old {
                    self.end(id, End::Cut, now);
                }
                if !skip {
                    let v = body.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
                    let streams = v.as_ref().is_none_or(|v| v["stream"] == true);
                    let id = self.begin(&head, v.as_ref(), streams, now);
                    self.conns.get_mut(&key).unwrap().talk = Some(id);
                }
            }
            (false, Event::Head(h)) => c.res.keep = !c.skip && !h.stream,
            (false, Event::Line(l)) if !c.skip => {
                let done = l == b"[DONE]";
                let v: Value = if done { Value::Null } else { serde_json::from_slice(&l).unwrap_or(Value::Null) };
                let mut parts = vec![];
                let last = done | output_of(&v, &mut parts);
                let id = match c.talk {
                    Some(id) => id,
                    None if parts.is_empty() => return,
                    None => {
                        let id = self.begin(&Head::default(), None, true, now);
                        self.conns.get_mut(&key).unwrap().talk = Some(id);
                        id
                    }
                };
                self.write(id, parts, now);
                self.count(id, &v);
                match v["error"]["message"].as_str() {
                    Some(m) => self.finish(key, End::Error(crate::logs::sanitize(m)), now),
                    None if last => self.finish(key, End::Done, now),
                    None => {}
                }
            }
            (false, Event::Hole) => {
                if let Some(t) = c.talk.and_then(|id| self.talks.iter_mut().find(|t| t.id == id)) {
                    let t = Arc::make_mut(t);
                    match (&mut t.cutter, t.out.last_mut()) {
                        (Some(c), Some(_)) => c.1.push(" […] ", &mut t.out),
                        (None, Some(o)) => o.1.push_str(" […] "),
                        _ => {}
                    }
                }
            }
            (false, Event::End(body)) => {
                let Some(id) = c.talk else { return };
                let ok = c.res.head.status < 400;
                let v: Value = body.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
                let mut parts = vec![];
                output_of(&v, &mut parts);
                self.write(id, parts, now);
                self.count(id, &v);
                let msg = v["error"]["message"].as_str().or(v["error"].as_str()).unwrap_or("the server refused the request");
                self.finish(key, if ok { End::Done } else { End::Error(crate::logs::sanitize(msg)) }, now);
            }
            _ => {}
        }
    }

    fn finish(&mut self, key: (IpAddr, u16), state: End, now: f64) {
        if let Some(id) = self.conns.get_mut(&key).and_then(|c| c.talk.take()) {
            self.end(id, state, now);
        }
    }

    fn count(&mut self, id: u64, v: &Value) {
        let Some(mut u) = usage_of(v) else { return };
        let Some(t) = self.talks.iter_mut().find(|t| t.id == id).map(Arc::make_mut) else { return };
        if let Some(old) = t.usage.take().filter(|_| u.cached + u.read == 0) {
            // the Anthropic form tells one half at the start and the other at the end
            u = Usage { wrote: u.wrote, ..old };
        }
        t.usage = Some(u);
    }

    fn write(&mut self, id: u64, parts: Vec<(Kind, String)>, now: f64) {
        if parts.is_empty() {
            return;
        }
        let Some(t) = self.talks.iter_mut().find(|t| t.id == id).map(Arc::make_mut) else { return };
        crate::textlog::works(now);
        for (k, s) in parts.into_iter().filter(|p| !p.1.is_empty()) {
            t.first.get_or_insert(now);
            t.write(k, &clean(&s));
            t.when.resize(t.out.len(), (now, now));
            if let Some(w) = t.when.last_mut() {
                w.1 = now;
            }
        }
    }
}

pub fn key_of(m: &(String, String)) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    m.hash(&mut h);
    h.finish()
}

impl Talk {
    pub fn keys(&self) -> &[u64] {
        &self.keys
    }

    fn size(&self) -> usize {
        let p: usize = self.prompt.iter().flat_map(|p| p.iter()).map(|p| p.1.len()).sum();
        p + self.out.iter().map(|o| o.1.len()).sum::<usize>()
    }

    /// Appends to the last part if it is of the same kind. Marks of a template inside the text, such
    /// as <think> with `--reasoning-format none`, begin parts of their own.
    fn write(&mut self, kind: Kind, s: &str) {
        if kind == Kind::Tool {
            self.flush();
            match self.out.last_mut() {
                Some(l) if l.0 == kind => l.1.push_str(s),
                _ => self.out.push((kind, s.trim_start_matches('\n').to_string())),
            }
            return;
        }
        if self.cutter.as_ref().is_none_or(|c| c.0 != kind) {
            self.flush();
            let role = if kind == Kind::Thinking { "thinking" } else { "assistant" };
            self.cutter = Some((kind, Cutter::answer(role, !self.out.is_empty())));
        }
        self.cutter.as_mut().unwrap().1.push(s, &mut self.out);
    }

    /// Writes what was held back because it could be the start of a mark.
    fn flush(&mut self) {
        if let Some((_, mut c)) = self.cutter.take() {
            c.finish(&mut self.out);
            let now = self.when.last().map_or(self.start, |w| w.1);
            self.when.resize(self.out.len(), (now, now));
        }
    }
}

/// Untrusted text for the terminal: keeps line breaks, drops escape sequences and control characters.
pub fn clean(s: &str) -> String {
    if !s.contains(|c: char| c.is_control() && c != '\n') {
        return s.to_string();
    }
    s.replace('\t', "    ").split('\n').map(crate::logs::sanitize).collect::<Vec<_>>().join("\n")
}

// ---------------------------------------------------------------- TCP

enum Bit {
    Data(Vec<u8>),
    Lost(u32),
}

/// One direction of a connection, put in order.
#[derive(Default)]
struct Flow {
    next: Option<u32>,
    held: Vec<(u32, Vec<u8>)>,
    since: f64,
}

impl Flow {
    fn push(&mut self, s: &Segment, now: f64) -> Vec<Bit> {
        if s.syn {
            self.next = Some(s.seq.wrapping_add(1));
            self.held.clear();
        }
        let mut out = vec![];
        if !s.data.is_empty() && !s.syn {
            self.next.get_or_insert(s.seq);
            if self.held.is_empty() {
                self.since = now;
            }
            self.held.push((s.seq, s.data.to_vec()));
        }
        // on one machine nothing overtakes, so a missing packet will not come
        let local = s.src.0.to_canonical() == s.dst.0.to_canonical() || s.src.0.to_canonical().is_loopback();
        while let Some(next) = self.next {
            let ahead = |seq: u32| seq.wrapping_sub(next) as i32;
            let Some(i) = (0..self.held.len()).min_by_key(|&i| ahead(self.held[i].0)) else { break };
            let gap = ahead(self.held[i].0);
            if gap > 0 {
                let full = self.held.iter().map(|h| h.1.len()).sum::<usize>() > MAX_HELD;
                if !(local || full || s.fin || s.rst || now - self.since > MAX_WAIT) {
                    break;
                }
                out.push(Bit::Lost(gap as u32));
                self.next = Some(self.held[i].0);
                continue;
            }
            let (_, mut d) = self.held.remove(i);
            self.since = now;
            // the start may have come before (sent twice)
            let old = (-(gap as i64)) as usize;
            if old < d.len() {
                d.drain(..old);
                self.next = Some(next.wrapping_add(d.len() as u32));
                out.push(Bit::Data(d));
            }
        }
        out
    }
}

// ---------------------------------------------------------------- HTTP/1.1

#[derive(Default, Clone, Debug)]
struct Head {
    path: String,
    post: bool,
    status: u16,
    agent: String,
    /// headers that tell whose request it is
    sender: Vec<(String, String)>,
    length: Option<u64>,
    chunked: bool,
    stream: bool,
}

impl Head {
    fn parse(raw: &[u8], request: bool) -> Head {
        let text = String::from_utf8_lossy(raw);
        let mut lines = text.split("\r\n");
        let first: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
        let word = |i: usize| first.get(i).copied().unwrap_or("");
        let mut h = Head::default();
        if request {
            h.post = word(0) == "POST";
            h.path = word(1).split('?').next().unwrap_or("").to_string();
        } else {
            h.status = word(1).parse().unwrap_or(0);
        }
        for (k, v) in lines.filter_map(|l| l.split_once(':')) {
            let v = v.trim();
            match k.to_ascii_lowercase().as_str() {
                "content-length" => h.length = v.parse().ok(),
                "transfer-encoding" => h.chunked = v.to_ascii_lowercase().contains("chunked"),
                "content-type" => h.stream = v.to_ascii_lowercase().starts_with("text/event-stream"),
                "user-agent" => h.agent = crate::logs::sanitize(v).chars().take(40).collect(),
                k if request && who::is_header(k) => h.sender.push((k.to_string(), v.to_string())),
                _ => {}
            }
        }
        h
    }

    fn writes_text(&self) -> bool {
        let ends = ["/completion", "/completions", "/responses", "/messages", "/infill"];
        self.post && ends.iter().any(|e| self.path.trim_end_matches('/').ends_with(e))
    }
}

enum Event {
    Head(Head),
    /// one `data:` line of an event stream
    Line(Vec<u8>),
    /// a piece of the stream is missing
    Hole,
    /// the message is complete; None: too big, incomplete, or not wanted
    End(Option<Vec<u8>>),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Head,
    Length(u64),
    ChunkSize,
    Chunk(u64),
    ChunkEnd,
    Trailer,
    UntilClose,
    /// no idea where we are: joined in the middle, or a piece is missing
    Lost,
}

struct Http {
    request: bool,
    mode: Mode,
    head: Head,
    /// not used yet
    buf: Vec<u8>,
    /// keep the body for the end. Set after the head.
    keep: bool,
    body: Vec<u8>,
    whole: bool,
    line: Vec<u8>,
    /// ignore everything up to the next line break
    broken_line: bool,
}

impl Http {
    fn new(request: bool) -> Self {
        Http { request, mode: Mode::Head, head: Head::default(), buf: vec![], keep: true, body: vec![], whole: true, line: vec![], broken_line: false }
    }

    fn until_close(&self) -> bool {
        self.mode == Mode::UntilClose
    }

    fn starts_message(&self, d: &[u8]) -> bool {
        let words: &[&[u8]] = if self.request { &[b"POST /", b"GET /", b"OPTIONS /", b"DELETE /", b"HEAD /", b"PUT /"] } else { &[b"HTTP/1."] };
        words.iter().any(|w| d.starts_with(w))
    }

    fn feed(&mut self, b: Bit, out: &mut Vec<Event>) {
        let d = match b {
            Bit::Data(d) => d,
            Bit::Lost(n) => return self.lost(n as u64, out),
        };
        if self.mode == Mode::Lost && self.starts_message(&d) {
            self.restart();
        }
        self.buf.extend(d);
        while self.step(out) {}
    }

    fn restart(&mut self) {
        self.mode = Mode::Head;
        self.buf.clear();
        self.line.clear();
        self.body = vec![];
        self.whole = true;
        self.broken_line = false;
    }

    fn lost(&mut self, n: u64, out: &mut Vec<Event>) {
        self.whole = false;
        self.line.clear();
        self.broken_line = true;
        out.push(Event::Hole);
        self.mode = match self.mode {
            // the hole is inside the body, so the end is still known
            Mode::Length(left) if n < left => Mode::Length(left - n),
            Mode::Chunk(left) if n < left => Mode::Chunk(left - n),
            Mode::UntilClose => Mode::UntilClose,
            _ => {
                self.buf.clear();
                Mode::Lost
            }
        };
    }

    /// Uses up a piece of `buf`; false when it needs more.
    fn step(&mut self, out: &mut Vec<Event>) -> bool {
        match self.mode {
            Mode::Head => {
                if self.buf.is_empty() {
                    return false;
                }
                if self.buf.len() >= 10 && !self.starts_message(&self.buf) {
                    self.mode = Mode::Lost;
                    self.broken_line = true;
                    return true;
                }
                let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                    if self.buf.len() > MAX_HEAD {
                        self.mode = Mode::Lost;
                    }
                    return false;
                };
                let head: Vec<u8> = self.buf.drain(..end + 4).collect();
                self.head = Head::parse(&head[..end], self.request);
                if !self.request && (100..200).contains(&self.head.status) {
                    return true;
                }
                self.restart_body();
                out.push(Event::Head(self.head.clone()));
                self.mode = match (self.head.chunked, self.head.length) {
                    (true, _) => Mode::ChunkSize,
                    (_, Some(n)) => Mode::Length(n),
                    _ if self.request || [204, 304].contains(&self.head.status) => Mode::Length(0),
                    _ => Mode::UntilClose,
                };
                if self.mode == Mode::Length(0) {
                    self.finish(out);
                }
                true
            }
            Mode::Length(left) | Mode::Chunk(left) => {
                let n = left.min(self.buf.len() as u64);
                if n == 0 {
                    return false;
                }
                let d: Vec<u8> = self.buf.drain(..n as usize).collect();
                self.take(&d, out);
                match self.mode {
                    Mode::Length(_) if n == left => self.finish(out),
                    Mode::Length(_) => self.mode = Mode::Length(left - n),
                    _ if n == left => self.mode = Mode::ChunkEnd,
                    _ => self.mode = Mode::Chunk(left - n),
                }
                true
            }
            Mode::ChunkSize | Mode::ChunkEnd | Mode::Trailer => {
                let Some(end) = self.buf.windows(2).position(|w| w == b"\r\n") else {
                    if self.buf.len() > MAX_HEAD {
                        self.mode = Mode::Lost;
                    }
                    return false;
                };
                let l: Vec<u8> = self.buf.drain(..end + 2).collect();
                let l = &l[..end];
                match self.mode {
                    Mode::ChunkEnd if l.is_empty() => self.mode = Mode::ChunkSize,
                    Mode::Trailer if l.is_empty() => self.finish(out),
                    Mode::Trailer => {}
                    _ => {
                        let size = std::str::from_utf8(l).ok().and_then(|l| u64::from_str_radix(l.split(';').next()?.trim(), 16).ok());
                        self.mode = match size.filter(|_| self.mode == Mode::ChunkSize) {
                            Some(0) => Mode::Trailer,
                            Some(n) => Mode::Chunk(n),
                            None => Mode::Lost,
                        };
                    }
                }
                true
            }
            Mode::UntilClose | Mode::Lost => {
                let d = std::mem::take(&mut self.buf);
                if self.mode == Mode::UntilClose {
                    self.take(&d, out);
                } else if !self.request {
                    // the sizes of chunks are between the lines and look like nothing
                    self.lines(&d, out);
                }
                false
            }
        }
    }

    fn restart_body(&mut self) {
        self.body = vec![];
        self.line.clear();
        self.whole = true;
        self.broken_line = false;
        // until the owner of this says otherwise
        self.keep = self.request || !self.head.stream;
    }

    fn take(&mut self, d: &[u8], out: &mut Vec<Event>) {
        if !self.request && self.head.stream {
            self.lines(d, out);
        } else if self.keep && self.body.len() + d.len() <= MAX_BODY {
            self.body.extend(d);
        } else {
            self.whole = false;
            self.body = vec![];
            self.keep = false;
        }
    }

    fn lines(&mut self, d: &[u8], out: &mut Vec<Event>) {
        for part in d.split_inclusive(|&b| b == b'\n') {
            if self.line.len() + part.len() > MAX_BODY {
                self.broken_line = true;
                self.line.clear();
            }
            if !self.broken_line {
                self.line.extend(part);
            }
            if part.ends_with(b"\n") {
                let l = std::mem::take(&mut self.line);
                if !std::mem::take(&mut self.broken_line)
                    && let Some(l) = l.strip_prefix(b"data:")
                {
                    out.push(Event::Line(l.trim_ascii().to_vec()));
                }
            }
        }
    }

    fn finish(&mut self, out: &mut Vec<Event>) {
        let b = std::mem::take(&mut self.body);
        out.push(Event::End((self.whole && self.keep).then_some(b)));
        self.mode = Mode::Head;
    }
}

// ---------------------------------------------------------------- what the JSON says

/// The prompt as (role, text), in the order in which the model reads it (tools come first in the
/// usual templates). Knows the OpenAI chat, completion and responses forms, the Anthropic form and
/// those of llama-server itself.
fn prompt_of(v: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut add = |role: &str, text: String| {
        if !text.is_empty() {
            out.push((crate::logs::sanitize(role), clean(&text)));
        }
    };
    if let Some(t) = v["tools"].as_array().filter(|t| !t.is_empty()) {
        add("tools", t.iter().map(Value::to_string).collect::<Vec<_>>().join("\n"));
    }
    add("system", text_of(&v["system"]));
    add("system", text_of(&v["instructions"]));
    let list = v["messages"].as_array().or(v["input"].as_array());
    for m in list.into_iter().flatten() {
        let role = m["role"].as_str().unwrap_or(match m["type"].as_str() {
            Some("function_call_output") => "tool",
            _ => "assistant",
        });
        add("thinking", text_of(&m["reasoning_content"]));
        let t = if m["content"].is_null() && m["role"].is_null() { text_of(m) } else { text_of(&m["content"]) };
        if role == "assistant" {
            // some programs send the marks back
            let mut parts: Vec<(String, String)> = vec![];
            let mut c = Cutter::answer("assistant", false);
            c.push(&t, &mut parts);
            c.finish(&mut parts);
            parts.into_iter().for_each(|p| add(&p.0, p.1));
        } else {
            add(role, t);
        }
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            add("tool call", text_of(&c["function"]));
        }
    }
    if v["input"].is_string() {
        add("user", text_of(&v["input"]));
    }
    add("before", text_of(&v["input_prefix"]));
    add("after", text_of(&v["input_suffix"]));
    let t = text_of(&v["prompt"]);
    match crate::template::split(&t) {
        Some(parts) => parts.into_iter().for_each(|p| add(&p.0, p.1)),
        None => add("prompt", t),
    }
    out
}

pub fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => {
            // a prompt can be a list of token numbers
            let n = a.iter().filter(|x| x.is_number()).count();
            let mut t: Vec<String> = a.iter().map(text_of).filter(|t| !t.is_empty()).collect();
            if n > 0 {
                t.push(format!("[{n} tokens, sent as numbers]"));
            }
            t.join("\n")
        }
        Value::Object(o) => {
            let kind = v["type"].as_str().unwrap_or("");
            if kind.contains("image") {
                return picture_of(v).unwrap_or("[image]".into());
            }
            if kind.contains("audio") {
                return "[audio]".into();
            }
            if let Some(name) = v["name"].as_str() {
                let args = ["arguments", "input"].iter().find_map(|k| o.get(*k));
                return format!("{name} {}", args.map_or(String::new(), |a| a.as_str().map_or_else(|| a.to_string(), String::from)));
            }
            // llama-server: the pictures of a prompt, as plain base64
            if let Some(m) = v["multimodal_data"].as_array() {
                let mut t = vec![text_of(&v["prompt_string"])];
                t.extend(m.iter().filter_map(|m| m.as_str()).map(crate::pics::add));
                return t.join("\n");
            }
            let keys = ["text", "thinking", "content", "output", "summary", "prompt_string", "prompt"];
            keys.iter().filter_map(|k| o.get(*k)).map(text_of).find(|t| !t.is_empty()).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// OpenAI (chat, responses), Anthropic, and the results of MCP tools.
fn picture_of(v: &Value) -> Option<String> {
    let url = [&v["image_url"]["url"], &v["image_url"], &v["source"]["url"], &v["url"]];
    let data = [&v["source"]["data"], &v["data"]];
    let url = url.iter().find_map(|u| u.as_str()).map(crate::pics::add_url);
    url.or_else(|| data.iter().find_map(|d| d.as_str()).map(crate::pics::add))
}

/// The token counts in an event or an answer: those of llama-server itself, or the usual ones.
fn usage_of(v: &Value) -> Option<Usage> {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let t = &v["timings"];
    if t["prompt_n"].is_u64() {
        let ms = |v: &Value| v.as_f64().unwrap_or(0.0).max(0.0);
        return Some(Usage {
            cached: n(&t["cache_n"]),
            read: n(&t["prompt_n"]),
            read_ms: ms(&t["prompt_ms"]),
            wrote: n(&t["predicted_n"]),
            wrote_ms: ms(&t["predicted_ms"]),
        });
    }
    let u = [&v["usage"], &v["response"]["usage"], &v["message"]["usage"]].into_iter().find(|u| u.is_object())?;
    let wrote = n(&u["completion_tokens"]).max(n(&u["output_tokens"]));
    let part = n(&u["prompt_tokens_details"]["cached_tokens"]).max(n(&u["input_tokens_details"]["cached_tokens"]));
    let (cached, read) = match u["cache_read_input_tokens"].as_u64() {
        Some(c) => (c, n(&u["input_tokens"])),
        None => (part, n(&u["prompt_tokens"]).max(n(&u["input_tokens"])).saturating_sub(part)),
    };
    Some(Usage { cached, read, wrote, ..Default::default() })
}

/// New text in one event of a stream, or in a whole answer. True if nothing follows.
fn output_of(v: &Value, out: &mut Vec<(Kind, String)>) -> bool {
    let mut add = |k: Kind, t: &Value| {
        if let Some(t) = t.as_str().filter(|t| !t.is_empty()) {
            out.push((k, t.to_string()));
        }
    };
    let name = |n: &Value| Value::String(n.as_str().map_or(String::new(), |n| format!("\n{n} ")));
    // OpenAI chat and completions
    if let Some(c) = v["choices"].get(0) {
        for m in [&c["delta"], &c["message"]] {
            add(Kind::Thinking, if m["reasoning_content"].is_string() { &m["reasoning_content"] } else { &m["reasoning"] });
            add(Kind::Answer, &m["content"]);
            for t in m["tool_calls"].as_array().into_iter().flatten() {
                add(Kind::Tool, &name(&t["function"]["name"]));
                add(Kind::Tool, &t["function"]["arguments"]);
            }
        }
        add(Kind::Answer, &c["text"]);
        return false; // [DONE] or the end of the body follows
    }
    // OpenAI responses and Anthropic, streamed
    if let Some(t) = v["type"].as_str() {
        match t {
            "response.output_text.delta" => add(Kind::Answer, &v["delta"]),
            "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => add(Kind::Thinking, &v["delta"]),
            "response.function_call_arguments.delta" => add(Kind::Tool, &v["delta"]),
            "response.output_item.added" if v["item"]["type"] == "function_call" => add(Kind::Tool, &name(&v["item"]["name"])),
            "content_block_start" if v["content_block"]["type"] == "tool_use" => add(Kind::Tool, &name(&v["content_block"]["name"])),
            "content_block_delta" => {
                add(Kind::Answer, &v["delta"]["text"]);
                add(Kind::Thinking, &v["delta"]["thinking"]);
                add(Kind::Tool, &v["delta"]["partial_json"]);
            }
            "message_stop" | "response.completed" | "response.failed" | "response.incomplete" => return true,
            _ => {}
        }
        if t != "message" {
            return false;
        }
    }
    // the same, in one piece
    for b in v["content"].as_array().or(v["output"].as_array()).into_iter().flatten() {
        let k = match b["type"].as_str() {
            Some("thinking" | "reasoning") => Kind::Thinking,
            Some("tool_use" | "function_call") => Kind::Tool,
            _ => Kind::Answer,
        };
        add(k, &Value::String(text_of(b)));
    }
    // llama-server's own /completion
    add(Kind::Answer, &v["content"]);
    v["stop"] == true
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    const C: ([u8; 4], u16) = ([127, 0, 0, 1], 5000);
    const S: ([u8; 4], u16) = ([127, 0, 0, 1], 8080);

    pub fn talk(id: u64, out: Vec<(Kind, String)>, prompt: Vec<(&str, String)>, state: End) -> Arc<Talk> {
        let end = (state != End::Running).then_some(2.0);
        let prompt: Arc<Vec<Msg>> = Arc::new(prompt.into_iter().map(|p| Arc::new((p.0.to_string(), p.1))).collect());
        Arc::new(Talk {
            id,
            from: "omp/1".into(),
            who: Who { harness: "oh-my-pi".into(), id: "s".into(), ..Default::default() },
            task: None,
            start: 1.0,
            first: (!out.is_empty()).then_some(1.5),
            end,
            state,
            all: prompt.clone(),
            prompt: Some(prompt),
            change: None,
            usage: None,
            streams: true,
            when: out.iter().enumerate().map(|(i, _)| (1.5 + i as f64, 2.5 + i as f64)).collect(),
            out,
            cutter: None,
            known: (0, 0),
            keys: Arc::default(),
        })
    }

    struct Wire {
        tap: Tap,
        up: u32,
        down: u32,
        now: f64,
    }

    impl Wire {
        fn new() -> Self {
            Wire { tap: Tap { ports: vec![8080], ..Default::default() }, up: 100, down: u32::MAX - 50, now: 0.0 }
        }
        fn ask(&mut self, d: &[u8]) {
            for p in d.chunks(700) {
                self.tap.packet(&packet::build(C, S, self.up, 0, p), self.now);
                self.up = self.up.wrapping_add(p.len() as u32);
            }
        }
        fn answer(&mut self, d: &[u8]) {
            self.tap.packet(&packet::build(S, C, self.down, 0, d), self.now);
            self.down = self.down.wrapping_add(d.len() as u32);
        }
        fn post(&mut self, path: &str, v: Value) {
            let b = v.to_string();
            self.ask(format!("POST {path} HTTP/1.1\r\nHost: x\r\nUser-Agent: omp/18\r\ncontent-length: {}\r\n\r\n{b}", b.len()).as_bytes());
        }
        fn sse_head(&mut self) {
            self.answer(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n");
        }
        fn event(&mut self, d: &str) {
            let e = format!("data: {d}\n\n");
            self.answer(format!("{:x}\r\n{e}\r\n", e.len()).as_bytes());
        }
        fn delta(&mut self, v: Value) {
            self.event(&json!({"choices": [{"index": 0, "delta": v}]}).to_string());
        }
        fn last(&self) -> &Talk {
            self.tap.talks.back().unwrap()
        }
        fn out(&self) -> Vec<(Kind, &str)> {
            self.last().out.iter().map(|o| (o.0, o.1.as_str())).collect()
        }
    }

    fn chat() -> Value {
        json!({"stream": true, "tools": [{"name": "ls"}], "messages": [
            {"role": "system", "content": "Be\tbrief\u{1b}[31m."},
            {"role": "user", "content": [{"type": "text", "text": "hi ".repeat(900)}, {"type": "image_url", "image_url": {"url": "data:..."}}]},
            {"role": "assistant", "content": null, "tool_calls": [{"function": {"name": "ls", "arguments": "{}"}}]},
        ]})
    }

    #[test]
    fn a_streamed_chat() {
        let mut w = Wire::new();
        w.post("/v1/chat/completions", chat());
        let p = w.last().prompt.clone().unwrap();
        assert_eq!(p.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["tools", "system", "user", "tool call"]);
        assert_eq!(p[1].1, "Be    brief.");
        assert!(p[2].1.rsplit('\n').next().unwrap().starts_with(crate::pics::MARK) && p[3].1 == "ls {}");
        assert_eq!((w.last().from.as_str(), w.last().first), ("omp/18", None));
        w.now = 5.0;
        w.sse_head();
        w.delta(json!({"role": "assistant", "content": null}));
        assert_eq!(w.last().first, None);
        w.delta(json!({"reasoning_content": "Hm"}));
        w.delta(json!({"reasoning_content": "m"}));
        w.delta(json!({"content": "Grüße"}));
        w.delta(json!({"tool_calls": [{"function": {"name": "ls", "arguments": "{\"a\""}}]}));
        w.delta(json!({"tool_calls": [{"function": {"arguments": ":1}"}}]}));
        assert_eq!(w.out(), [(Kind::Thinking, "Hmm"), (Kind::Answer, "Grüße"), (Kind::Tool, "ls {\"a\":1}")]);
        assert_eq!((w.last().first, w.last().state.clone()), (Some(5.0), End::Running));
        w.event("[DONE]");
        w.answer(b"0\r\n\r\n");
        assert_eq!(w.last().state, End::Done);
        // the same connection is used again, and a GET on it is nobody's business
        w.ask(b"GET /slots HTTP/1.1\r\n\r\n");
        w.answer(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]");
        w.post("/completion", json!({"prompt": "one two"}));
        assert_eq!((w.tap.talks.len(), w.last().streams), (2, false));
        let b = r#"{"content":" three","stop":true}"#;
        w.answer(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{b}", b.len()).as_bytes());
        assert_eq!((w.out(), w.last().state.clone()), (vec![(Kind::Answer, " three")], End::Done));
    }

    #[test]
    fn sessions_and_subagents() {
        let mut w = Wire::new();
        let post = |w: &mut Wire, head: &str, m: &[(&str, &str)]| {
            let m: Vec<Value> = m.iter().map(|m| json!({"role": m.0, "content": m.1})).collect();
            let b = json!({"stream": true, "messages": m}).to_string();
            w.ask(format!("POST /v1/chat/completions HTTP/1.1\r\n{head}content-length: {}\r\n\r\n{b}", b.len()).as_bytes());
        };
        let done = |w: &mut Wire, v: Value| {
            w.sse_head();
            w.delta(v);
            w.event("[DONE]");
            w.answer(b"0\r\n\r\n");
        };
        let who = |w: &Wire| (w.last().who.id.clone(), w.last().who.parent.clone());
        // oh-my-pi names the session, but not whose subagent it is
        let (a, b) = ("User-Agent: omp/19\r\nX-Session-Id: A\r\n", "User-Agent: omp/19\r\nX-Session-Id: B\r\n");
        post(&mut w, a, &[("user", "start one")]);
        done(&mut w, json!({"tool_calls": [{"function": {"name": "task", "arguments": "{\"tasks\":[{\"task\":\"count the files\"}]}"}}]}));
        assert_eq!(who(&w), ("A".into(), None));
        post(&mut w, b, &[("user", "<system-reminder>x</system-reminder> count the files")]);
        done(&mut w, json!({"content": "3"}));
        assert_eq!((who(&w), w.last().task.as_deref()), (("B".into(), Some("A".into())), Some("count the files")));
        post(&mut w, b, &[("user", "now without these words")]);
        assert_eq!(who(&w).1.as_deref(), Some("A"));
        done(&mut w, json!({"content": "3"}));
        // Pi names nothing: two conversations that begin with the same words
        let pi = "User-Agent: pi (linux)\r\n";
        let mut ids = vec![];
        for m in [
            &[("user", "hi")][..],
            &[("user", "hi"), ("assistant", "one"), ("user", "more")],
            &[("user", "ho")],
            &[("user", "hi"), ("assistant", "one"), ("user", "more"), ("assistant", "x"), ("user", "y")],
        ] {
            w.now += 1.0;
            post(&mut w, pi, m);
            done(&mut w, json!({"content": "one"}));
            ids.push(who(&w).0);
        }
        assert!(ids[0] == ids[1] && ids[1] == ids[3] && ids[0] != ids[2], "{ids:?}");
        assert_eq!(w.last().who.harness, "Pi");
    }

    #[test]
    fn a_conversation_is_not_repeated() {
        let mut w = Wire::new();
        let m = |r: &str, c: &str| json!({"role": r, "content": c});
        let ask = |l: &[Value]| json!({"stream": true, "messages": l});
        let mut l = vec![m("system", "s"), m("user", "one")];
        w.post("/v1/chat/completions", ask(&l));
        w.sse_head();
        w.delta(json!({"content": "first"}));
        w.event("[DONE]");
        w.answer(b"0\r\n\r\n");
        l.extend([m("assistant", "first"), m("user", "two")]);
        w.post("/v1/chat/completions", ask(&l));
        assert_eq!((w.last().prompt.as_ref().unwrap().to_vec(), w.last().known), (vec![Arc::new(("user".into(), "two".into()))], (3, 9)));
        let (a, b) = (&w.tap.talks[0], w.last());
        assert!(b.all.len() == 4 && Arc::ptr_eq(&a.all[1], &b.all[1]));
        assert_eq!(b.change.as_ref().unwrap().why, cache::Why::Grew(cache::Answer::Same));
        // sent again: the last message still shows
        w.post("/v1/chat/completions", ask(&l));
        assert_eq!((w.last().prompt.as_ref().unwrap().len(), w.last().known.0), (1, 3));
        // another conversation
        w.post("/v1/chat/completions", ask(&[m("system", "t"), m("user", "one")]));
        assert_eq!((w.last().prompt.as_ref().unwrap().len(), w.last().known.0), (2, 0));
        // no number comes twice, also after a new start
        let mut next = Tap::new("p".into());
        next.inherit(&w.tap);
        let id = next.begin(&Head::default(), None, true, 0.0);
        assert_eq!((next.talks.len(), next.talks.iter().filter(|t| t.id == id).count()), (3 + 1, 1));
        assert!(next.talks.back().unwrap().who.place == "p" && Tap::new(String::new()).next_id > id);
    }

    #[test]
    fn token_counts() {
        let t = json!({"choices": [], "usage": {"prompt_tokens": 9}, "timings": {"cache_n": 5, "prompt_n": 4, "prompt_ms": 2.5, "predicted_n": 3, "predicted_ms": 6}});
        assert_eq!(usage_of(&t), Some(Usage { cached: 5, read: 4, read_ms: 2.5, wrote: 3, wrote_ms: 6.0 }));
        let u = |v: Value| usage_of(&v).map(|u| (u.cached, u.read, u.wrote));
        assert_eq!(u(json!({"usage": {"prompt_tokens": 9, "completion_tokens": 2, "prompt_tokens_details": {"cached_tokens": 5}}})), Some((5, 4, 2)));
        assert_eq!(u(json!({"response": {"usage": {"input_tokens": 9, "output_tokens": 2, "input_tokens_details": {"cached_tokens": 5}}}})), Some((5, 4, 2)));
        assert_eq!((u(json!({"content": "a"})), u(json!({"usage": null, "timings": 3}))), (None, None));
        let mut w = Wire::new();
        w.post("/v1/messages", json!({"messages": [{"role": "user", "content": "a"}]}));
        w.sse_head();
        w.event(r#"{"type":"message_start","message":{"usage":{"input_tokens":4,"cache_read_input_tokens":5,"output_tokens":0}}}"#);
        w.event(r#"{"type":"message_delta","delta":{},"usage":{"output_tokens":7}}"#);
        w.event(r#"{"type":"message_stop"}"#);
        assert_eq!(w.last().usage, Some(Usage { cached: 5, read: 4, wrote: 7, ..Default::default() }));
    }

    #[test]
    fn pictures_in_all_forms() {
        let line = crate::pics::add("AAAABBBB");
        for part in [
            json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAABBBB"}}),
            json!({"type": "input_image", "image_url": "data:image/png;base64,AAAABBBB"}),
            json!({"type": "image", "source": {"type": "base64", "data": "AAAABBBB"}}),
            json!({"type": "tool_result", "content": [{"type": "image", "data": "AAAABBBB"}]}),
        ] {
            let p = prompt_of(&json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "see"}, part]}]}));
            assert_eq!(p, vec![("user".to_string(), format!("see\n{line}"))]);
        }
        let p = prompt_of(&json!({"prompt": {"prompt_string": "see <__media__>", "multimodal_data": ["AAAABBBB"]}}));
        assert_eq!(p[0].1, format!("see <__media__>\n{line}"));
        let p = prompt_of(&json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "http://a/b c"}}]}]}));
        assert_eq!(p[0].1, format!("{}http://a/b%20c", crate::pics::MARK));
    }

    #[test]
    fn think_tags() {
        for opening in ["<think>", ""] {
            let mut w = Wire::new();
            w.post("/v1/chat/completions", chat());
            w.sse_head();
            for t in [opening, "\nlet me", " see</th", "ink>\n\nIt is", " <think> 4</think>"] {
                w.delta(json!({"content": t}));
            }
            assert_eq!(w.out(), [(Kind::Thinking, "let me see"), (Kind::Answer, "It is <think> 4</think>")], "{opening}");
        }
    }

    #[test]
    fn marks_of_templates() {
        let mut w = Wire::new();
        w.post("/completion", json!({"prompt": "<|im_start|>system\nS<|im_end|>\n<|im_start|>user\nU<|im_end|>\n<|im_start|>assistant\n", "stream": true}));
        let p: Vec<_> = w.last().prompt.as_ref().unwrap().iter().map(|p| format!("{}:{}", p.0, p.1)).collect();
        assert_eq!(p, ["system:S", "user:U"]);
        w.sse_head();
        for t in ["<|chan", "nel|>analysis<|mess", "age|>hm", "m<|end|><|start|>assistant<|channel|>final", "<|message|>yes", " <"] {
            w.event(&json!({"content": t, "stop": false}).to_string());
        }
        assert_eq!(w.out(), [(Kind::Thinking, "hmm"), (Kind::Answer, "yes ")]);
        w.event(&json!({"content": "", "stop": true}).to_string());
        // what looked like the start of a mark is not lost
        assert_eq!(w.out(), [(Kind::Thinking, "hmm"), (Kind::Answer, "yes <")]);
        assert_eq!(w.last().when.len(), 2);
    }

    #[test]
    fn other_api_forms() {
        let mut w = Wire::new();
        w.post(
            "/v1/messages",
            json!({"system": [{"type": "text", "text": "S"}], "messages": [{"role": "user", "content": [{"type": "tool_result", "content": "42"}]}]}),
        );
        assert_eq!(**w.last().prompt.as_ref().unwrap(), [Arc::new(("system".into(), "S".into())), Arc::new(("user".into(), "42".into()))]);
        w.sse_head();
        w.event(r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"a"}}"#);
        w.event(r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"b"}}"#);
        w.event(r#"{"type":"message_stop"}"#);
        assert_eq!((w.out(), w.last().state.clone()), (vec![(Kind::Thinking, "a"), (Kind::Answer, "b")], End::Done));
        w.answer(b"0\r\n\r\n");
        w.post("/v1/responses", json!({"instructions": "I", "input": [{"role": "user", "content": [{"type": "input_text", "text": "q"}]}, {"type": "function_call", "name": "f", "arguments": "{}"}, {"type": "function_call_output", "output": "r"}]}));
        let p: Vec<_> = w.last().prompt.as_ref().unwrap().iter().map(|p| format!("{}:{}", p.0, p.1)).collect();
        assert_eq!(p, ["system:I", "user:q", "assistant:f {}", "tool:r"]);
        w.sse_head();
        w.event(r#"{"type":"response.output_text.delta","delta":"x"}"#);
        w.event(r#"{"type":"response.completed","response":{}}"#);
        assert_eq!((w.out(), w.last().state.clone()), (vec![(Kind::Answer, "x")], End::Done));
        w.answer(b"0\r\n\r\n");
        w.post("/v1/messages", json!({"messages": []}));
        let b = r#"{"type":"message","content":[{"type":"thinking","thinking":"t"},{"type":"text","text":"u"}]}"#;
        w.answer(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{b}", b.len()).as_bytes());
        assert_eq!(w.out(), [(Kind::Thinking, "t"), (Kind::Answer, "u")]);
    }

    #[test]
    fn errors_and_hang_ups() {
        let mut w = Wire::new();
        w.post("/v1/chat/completions", chat());
        let b = r#"{"error":{"message":"too long"}}"#;
        w.answer(format!("HTTP/1.1 400 Bad\r\nContent-Length: {}\r\n\r\n{b}", b.len()).as_bytes());
        assert_eq!(w.last().state, End::Error("too long".into()));
        w.post("/v1/chat/completions", chat());
        w.sse_head();
        w.delta(json!({"content": "a"}));
        w.tap.packet(&packet::build(C, S, w.up, 1, b""), 9.0);
        assert_eq!((w.last().state.clone(), w.last().end), (End::Cut, Some(9.0)));
        assert!(w.tap.conns.is_empty());
        for _ in 0..9 {
            w.post("/v1/chat/completions", chat());
        }
        assert_eq!(w.tap.talks.len(), 11);
        for _ in 0..KEEP_DONE {
            w.post("/v1/chat/completions", chat());
        }
        assert_eq!(w.tap.talks.len(), KEEP_DONE + 1);
    }

    #[test]
    fn joined_in_the_middle() {
        let mut w = Wire::new();
        w.answer(b"tail of something\"}\n\n\r\n");
        w.delta(json!({"content": "and so"}));
        w.delta(json!({"content": " on"}));
        assert_eq!((w.out(), w.last().prompt.is_none()), (vec![(Kind::Answer, "and so on")], true));
        w.event("[DONE]");
        w.answer(b"0\r\n\r\n");
        assert_eq!(w.last().state, End::Done);
        w.post("/v1/chat/completions", chat());
        w.sse_head();
        w.delta(json!({"content": "new"}));
        assert_eq!((w.out(), w.last().prompt.is_some()), (vec![(Kind::Answer, "new")], true));
    }

    #[test]
    fn a_lost_packet_leaves_a_mark() {
        let mut w = Wire::new();
        w.post("/v1/chat/completions", chat());
        w.sse_head();
        w.delta(json!({"content": "a"}));
        w.down = w.down.wrapping_add(70);
        w.delta(json!({"content": "b"}));
        w.delta(json!({"content": "c"}));
        let o = &w.last().out[0].1;
        assert!(o.starts_with("a […] ") && o.ends_with('c'), "{o}");
        w.event("[DONE]");
        assert_eq!(w.last().state, End::Done);
    }

    #[test]
    fn order_of_packets_from_elsewhere() {
        let far = ([10, 0, 0, 9], 7000);
        let seg = |seq, d: &'static [u8]| packet::build(far, S, seq, 0, d);
        let run = |f: &mut Flow, p: &[u8], now| -> String {
            f.push(&packet::parse(p).unwrap(), now)
                .iter()
                .map(|b| if let Bit::Data(d) = b { String::from_utf8_lossy(d).into_owned() } else { "?".into() })
                .collect()
        };
        let mut f = Flow::default();
        assert_eq!(run(&mut f, &seg(10, b"ab"), 0.0), "ab");
        assert_eq!(run(&mut f, &seg(14, b"ef"), 0.0), "");
        assert_eq!(run(&mut f, &seg(10, b"abc"), 0.1), "c"); // sent again, with more
        assert_eq!(run(&mut f, &seg(13, b"d"), 0.2), "def");
        assert_eq!(run(&mut f, &seg(20, b"x"), 1.0), "");
        assert_eq!(run(&mut f, &seg(21, b"y"), 3.0), "?xy");
    }

    /// Any bytes, cut anywhere: no panic, no endless loop.
    #[test]
    fn hostile_bytes() {
        let mut w = Wire::new();
        w.post("/v1/chat/completions", chat());
        w.sse_head();
        w.delta(json!({"content": "x"}));
        let mut seed = 1u32;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize % n
        };
        let bits: [&[u8]; 9] = [
            b"HTTP/1.1 200 OK\r\n",
            b"\r\n\r\n",
            b"ffffffffffffffff\r\n",
            b"data: ",
            b"{\"choices\":[{}]}\n",
            b"POST /completion HTTP/1.1\r\n",
            b"\xff\xfe\n",
            b"Content-Length: 9\r\n",
            b"Transfer-Encoding: chunked\r\n",
        ];
        for _ in 0..20000 {
            let d: Vec<u8> = (0..1 + rnd(4)).flat_map(|_| bits[rnd(9)].to_vec()).collect();
            let seq = rnd(3000) as u32;
            let (a, b) = if rnd(2) == 0 { (C, S) } else { (S, C) };
            w.tap.packet(&packet::build(a, b, seq, if rnd(50) == 0 { 2 } else { 0 }, &d[..rnd(d.len() + 1)]), 0.0);
        }
    }
}
