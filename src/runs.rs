//! The Runs tab: all requests that a program needed for one task, and when each of them waited,
//! read, thought and wrote.

use crate::context::from_row;
use crate::live::program;
use crate::logs::Req;
use crate::tap::{End, Kind, Talk, Usage};
use crate::tree::{Item, Pick, State, Tree};
use crate::ui::{BAD, Bar, DIM, GEN, PROMPT, WARN, clock, count, draw_bar, dur, fitted, panel, position, table_row, widths};
use crate::who::{Who, title};
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

/// requests that are kept, as numbers and names
const KEEP: usize = 3000;
/// without the text, requests with a shorter pause between them count as one run
const PAUSE: f64 = 60.0;
/// log times and the times of packets differ by up to this, once the clock of the log is known
const SLOP: f64 = 1.0;
/// the clock of a log starts with its server, and that moment is only known to a few seconds
const CLOCK: f64 = 4.0;
/// a run whose last request asked for a tool goes on for this long, as far as anybody knows
const TOOL: f64 = 3600.0;
/// the tree says for this long that a session runs its tools
const BUSY: f64 = 600.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    Wait,
    Read,
    Think,
    Write,
    Call,
    /// between two requests: the program runs its tools
    Outside,
}

const WHATS: [(What, &str, Color); 6] = [
    (What::Wait, "waited", BAD),
    (What::Read, "read", PROMPT),
    (What::Think, "thought", Color::Blue),
    (What::Write, "wrote", GEN),
    (What::Call, "called tools", WARN),
    (What::Outside, "in between", DIM),
];

/// One request.
#[derive(Clone, Debug, Default)]
pub struct Step {
    pub id: u64,
    pub run: u64,
    /// its number on the Live tab
    pub talk: Option<u64>,
    /// its request in the log
    task: Option<i64>,
    from: String,
    who: Who,
    /// the server, see `Info::place`
    pub place: String,
    title: String,
    /// for the tree: what the session or subagent is about, and how many tools the model was offered
    about: String,
    tools: usize,
    /// the history knows whose request this is
    told: bool,
    /// left out of the lists, as something else is chosen in the tree
    hidden: bool,
    pub start: f64,
    /// when a slot took it
    launch: Option<f64>,
    /// it has no slot yet
    queued: bool,
    first: Option<f64>,
    pub end: Option<f64>,
    failed: bool,
    error: bool,
    /// the log has told all of it
    settled: bool,
    pub usage: Usage,
    /// what came back, with the time it began
    parts: Vec<(What, f64)>,
    pub calls: Vec<String>,
    /// for telling which run it belongs to
    msgs: usize,
    key: u64,
    grew_from: Option<f64>,
}

fn hash(x: impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    x.hash(&mut h);
    h.finish()
}

impl Step {
    fn of(t: &Talk) -> Self {
        let mut users = t.all.iter().filter(|m| m.0 == "user" || m.0 == "prompt");
        let (first, last) = (users.clone().next(), users.next_back());
        let mut s = Step {
            talk: Some(t.id),
            place: t.who.place.clone(),
            from: t.from.clone(),
            who: t.who.clone(),
            about: t.task.clone().unwrap_or_else(|| {
                let mut words = t.all.iter().filter(|m| m.0 == "user" || m.0 == "prompt").map(|m| title(&m.1));
                words.find(|w| !w.is_empty()).unwrap_or_default()
            }),
            tools: t.all.iter().find(|m| m.0 == "tools").map_or(0, |m| m.1.lines().count()),
            title: last.map_or(String::new(), |m| title(&m.1)),
            start: t.start,
            msgs: t.all.len(),
            // the number of messages of the user is in it, as somebody may say "go on" twice
            key: hash((&t.from, first.map(|m| &m.1), last.map(|m| &m.1), users.count())),
            grew_from: t.change.as_ref().map(|c| c.since),
            ..Default::default()
        };
        s.follow(t);
        s
    }

    /// What can change while it runs.
    fn follow(&mut self, t: &Talk) {
        (self.first, self.end) = (t.first, t.end);
        self.failed = !matches!(t.state, End::Running | End::Done);
        self.error = matches!(t.state, End::Error(_));
        if let Some(u) = &t.usage {
            self.usage = u.clone();
        }
        let what = |k: &Kind| match k {
            Kind::Thinking => What::Think,
            Kind::Tool => What::Call,
            Kind::Answer | Kind::Turn(_) => What::Write,
        };
        self.parts = t.out.iter().zip(&t.when).map(|(o, w)| (what(&o.0), w.0)).collect();
        let name = |s: &str| s.split(|c: char| c.is_whitespace() || "{(<".contains(c)).find(|w| !w.is_empty()).unwrap_or("?").chars().take(40).collect();
        self.calls = t.out.iter().filter(|o| o.0 == Kind::Tool).map(|o| name(&o.1)).collect();
    }

    /// What the log knows of it.
    fn log(&mut self, r: &Req) {
        self.task = Some(r.task);
        self.launch = Some(r.start);
        self.queued = false;
        self.settled = r.end.is_some() && (self.talk.is_none() || self.end.is_some());
        if self.talk.is_none() {
            (self.start, self.end, self.failed) = (r.start, r.end, r.cancelled || r.truncated);
        }
        if self.usage.read_ms + self.usage.wrote_ms == 0.0 && r.prompt_ms + r.gen_ms > 0.0 {
            self.usage = Usage { cached: r.cached.unwrap_or(0), read: r.prompt_tok, read_ms: r.prompt_ms, wrote: r.gen_tok, wrote_ms: r.gen_ms };
        }
        if self.talk.is_none() && r.gen_ms > 0.0 {
            let begin = r.start + r.prompt_ms / 1000.0;
            self.parts = vec![(What::Write, begin)];
            if let Some(n) = r.thinking.filter(|&n| n > 0 && r.gen_tok > 0) {
                let share = (n as f64 / r.gen_tok as f64).min(1.0);
                self.parts = vec![(What::Think, begin), (What::Write, begin + share * r.gen_ms / 1000.0)];
            }
        }
    }

    /// The answer told the same counts and times as the log, which no two requests share.
    fn is_same(&self, r: &Req) -> bool {
        let u = &self.usage;
        let near = |a: f64, b: f64| (a - b).abs() < 0.1;
        let told = self.talk.is_some() && self.end.is_some() && r.end.is_some() && u.read_ms > 0.0 && u.wrote_ms > 0.0;
        told && (u.read, u.wrote) == (r.prompt_tok, r.gen_tok) && near(u.read_ms, r.prompt_ms) && near(u.wrote_ms, r.gen_ms)
    }

    /// Both are done, and the numbers of tokens are not the same.
    fn is_other(&self, r: &Req) -> bool {
        let u = &self.usage;
        self.talk.is_some() && self.end.is_some() && r.end.is_some() && u.wrote > 0 && r.gen_tok > 0 && (u.read, u.wrote) != (r.prompt_tok, r.gen_tok)
    }

    /// What it did and when, without holes.
    pub fn spans(&self, now: f64) -> Vec<(What, f64, f64)> {
        let end = self.end.unwrap_or(now).max(self.start);
        let clip = |t: f64| t.clamp(self.start, end);
        // an answer that was not streamed came in one piece at the end
        let wrote = self.usage.wrote_ms / 1000.0;
        let at_once = self.end.is_some() && wrote > 0.5 && self.first.is_none_or(|f| end - f < wrote / 4.0);
        let mut parts = self.parts.clone();
        if at_once {
            let what = if parts.len() == 1 { parts[0].0 } else { What::Write };
            parts = vec![(what, end - wrote)];
        }
        let first = clip(parts.first().map_or(end, |p| p.1));
        let read = self.launch.or((self.usage.read_ms > 0.0).then(|| first - self.usage.read_ms / 1000.0));
        let read = read.unwrap_or(if self.queued { end } else { self.start }).clamp(self.start, first);
        let mut v = vec![(What::Wait, self.start, read), (What::Read, read, first)];
        for (i, p) in parts.iter().enumerate() {
            let to = clip(parts.get(i + 1).map_or(end, |n| n.1));
            v.push((p.0, clip(p.1).min(to), to));
        }
        // the clocks differ, so a very short wait is none
        if v[0].2 - v[0].1 < 0.1 {
            v[1].1 = v[0].1;
            v[0].2 = v[0].1;
        }
        v.retain(|s| s.2 > s.1);
        v
    }

    fn state(&self, now: f64) -> State {
        if self.end.is_some() {
            // most tools are done long before, and a session that waits for its user is idle
            let tools = self.parts.last().is_some_and(|p| p.0 == What::Call) && now - self.end.unwrap_or(now) < BUSY;
            return match (self.error, self.failed) {
                (true, _) => State::Error,
                (_, true) => State::Stopped,
                _ if tools => State::Tools,
                _ => State::Idle,
            };
        }
        match self.parts.last() {
            Some((What::Think, _)) => State::Think,
            Some((What::Call, _)) => State::Call,
            Some(_) => State::Write,
            None if self.queued => State::Wait,
            None => State::Read,
        }
    }

    pub fn waited(&self, now: f64) -> f64 {
        self.spans(now).iter().filter(|s| s.0 == What::Wait).map(|s| s.2 - s.1).sum()
    }
}

/// All requests of all servers.
#[derive(Default)]
pub struct Book {
    steps: Vec<Step>,
    last_id: u64,
    talks: HashMap<u64, u64>,
    /// (server, task) -> step
    tasks: HashMap<(String, i64), u64>,
    /// seconds to add to the times in the log of a server
    clocks: HashMap<String, f64>,
}

impl Book {
    fn step(&mut self, id: u64) -> Option<&mut Step> {
        // the numbers only grow
        self.steps.binary_search_by_key(&id, |s| s.id).ok().map(|i| &mut self.steps[i])
    }

    fn push(&mut self, mut s: Step) -> u64 {
        self.last_id += 1;
        s.id = self.last_id;
        s.run = self.run_for(&s).unwrap_or(s.id);
        self.steps.push(s);
        self.last_id
    }

    /// The run that a new request goes on with.
    fn run_for(&self, s: &Step) -> Option<u64> {
        if s.talk.is_none() {
            let last = self.steps.iter().rev().find(|o| o.talk.is_none() && o.place == s.place)?;
            return (s.start - last.end.unwrap_or(s.start) < PAUSE).then_some(last.run);
        }
        let same = |o: &&Step| {
            if o.talk.is_none() || o.place != s.place || o.from != s.from || o.msgs == 0 {
                return false;
            }
            // the same question with more behind it, or once more after it failed
            let again = o.key == s.key && (s.msgs > o.msgs || o.failed);
            // the result of a tool can come as a message of the user
            again || !o.calls.is_empty() && s.grew_from == Some(o.start) && s.msgs > o.msgs && s.start - o.end.unwrap_or(s.start) < TOOL
        };
        self.steps.iter().rev().find(same).map(|o| o.run)
    }

    /// How far the clock of a log is behind, from a request that was seen on both ways.
    fn clock(&self, place: &str, reqs: &[&&Req]) -> Option<f64> {
        let steps = || self.steps.iter().filter(|s| s.place == place);
        let sure = steps().rev().find_map(|s| Some(s.end? - reqs.iter().find(|r| s.is_same(r))?.end?));
        if sure.is_some_and(|d| d.abs() < 60.0) {
            return sure;
        }
        let ended = steps().filter(|s| s.talk.is_some() && s.usage.read > 0 && s.usage.wrote > 1);
        let pairs = ended.flat_map(|s| reqs.iter().map(move |r| (s, r))).filter(|(s, r)| (s.usage.read, s.usage.wrote) == (r.prompt_tok, r.gen_tok));
        let apart = pairs.filter_map(|(s, r)| Some(s.end? - r.end?)).filter(|d| d.abs() < CLOCK);
        apart.min_by(|a, b| a.abs().total_cmp(&b.abs()))
    }

    /// This request of the log is that step for sure: undoes what was guessed.
    fn assign(&mut self, key: (String, i64), id: u64, r: &Req) {
        let free = |s: &mut Step| (s.task, s.launch, s.settled) = (None, None, false);
        if let Some(old) = self.tasks.insert(key.clone(), id) {
            // made for it, as it seemed to have no text
            self.steps.retain(|s| s.id != old || s.talk.is_some());
            self.step(old).map(free);
        }
        self.tasks.retain(|k, i| *i != id || *k == key);
        if let Some(s) = self.step(id) {
            free(s);
            s.log(r);
        }
    }

    /// `listens`: the text of the server is read, so its requests are known without the log.
    /// `server` is one process, `place` where it is.
    pub fn update<'a>(&mut self, server: &str, place: &str, talks: impl Iterator<Item = &'a Arc<Talk>>, reqs: &[&Req], listens: bool, now: f64) {
        for t in talks {
            match self.talks.get(&t.id).copied() {
                None => {
                    let id = self.push(Step::of(t));
                    self.talks.insert(t.id, id);
                }
                Some(id) => {
                    if let Some(s) = self.step(id).filter(|s| s.end.is_none()) {
                        s.follow(t);
                    }
                }
            }
        }
        let mut reqs: Vec<&&Req> = reqs.iter().collect();
        reqs.sort_by(|a, b| a.start.total_cmp(&b.start));
        let logged = !reqs.is_empty() || !self.tasks.is_empty();
        if !self.clocks.contains_key(server)
            && let Some(d) = self.clock(place, &reqs)
        {
            self.clocks.insert(server.to_string(), d);
        }
        let clock = self.clocks.get(server).copied();
        for r in reqs {
            let d = clock.unwrap_or(0.0);
            let r = &Req { start: r.start + d, end: r.end.map(|e| e + d), ..(*r).clone() };
            let key = (server.to_string(), r.task);
            let has = self.tasks.get(&key).copied();
            if has.and_then(|id| self.step(id)).is_none_or(|s| !s.settled || s.talk.is_none())
                && let Some(id) = self.steps.iter().rev().find(|s| s.place == place && s.is_same(r)).map(|s| s.id)
                && has != Some(id)
            {
                self.assign(key, id, r);
                continue;
            }
            if let Some(id) = has {
                let Some(s) = self.step(id).filter(|s| !s.settled) else { continue };
                if !s.is_other(r) {
                    s.log(r);
                    continue;
                }
                // the end tells that it was the wrong one
                (s.task, s.launch) = (None, None);
                self.tasks.remove(&key);
            }
            let slop = if clock.is_some() { SLOP } else { CLOCK };
            // the first one that waits for a slot
            let fits = |s: &&mut Step| {
                s.talk.is_some()
                    && s.place == place
                    && s.task.is_none()
                    && !s.is_other(r)
                    && r.start > s.start - slop
                    && r.start < s.end.unwrap_or(now) + slop
                    && match (r.end, s.end) {
                        (Some(a), Some(b)) => (a - b).abs() < slop,
                        (Some(a), None) => now - a < slop,
                        // it can only be told by the time
                        (None, _) => clock.is_some(),
                    }
            };
            let id = if let Some(s) = self.steps.iter_mut().find(fits) {
                s.log(r);
                s.id
            } else if listens && r.end.is_none_or(|e| now - e < 2.0 * CLOCK) {
                // its packets may still come
                continue;
            } else {
                let mut s = Step { place: place.to_string(), ..Default::default() };
                s.log(r);
                self.push(s)
            };
            self.tasks.insert(key, id);
        }
        for s in self.steps.iter_mut().rev().filter(|s| s.place == place).take(50) {
            s.queued = logged && clock.is_some() && s.end.is_none() && s.launch.is_none() && s.first.is_none() && now - s.start > 1.0;
        }
        if self.steps.len() > KEEP {
            self.steps.drain(..self.steps.len() - KEEP);
            let oldest = self.steps[0].id;
            self.tasks.retain(|_, id| *id >= oldest);
        }
    }

    /// The server is gone: what it was doing has ended.
    pub fn stopped(&mut self, place: &str, now: f64) {
        for s in self.steps.iter_mut().filter(|s| s.place == place && s.end.is_none()) {
            (s.end, s.failed) = (Some(now), true);
        }
    }

    /// Programs, sessions and subagents. What is only known from the log belongs to nobody.
    pub fn tree(&self, now: f64) -> Tree {
        Tree::new(self.steps.iter().filter(|s| s.talk.is_some()).map(|s| Item {
            who: &s.who,
            title: &s.about,
            rank: s.tools,
            start: s.start,
            end: s.end.unwrap_or(now),
            state: s.state(now),
        }))
    }

    /// Leaves out all others from the runs.
    pub fn show(&mut self, tree: &Tree, pick: &Pick) {
        for s in &mut self.steps {
            s.hidden = match pick {
                Pick::All => false,
                Pick::Server(p) => *p != s.place,
                _ => s.talk.is_none() || !tree.covers(pick, &s.who),
            };
        }
    }

    /// Whose requests those in the log were: (server, task). Each of them once.
    pub fn senders(&mut self) -> Vec<(String, i64, Who)> {
        let mut v = vec![];
        for ((server, task), id) in &self.tasks {
            if let Ok(i) = self.steps.binary_search_by_key(id, |s| s.id)
                && let s = &mut self.steps[i]
                && s.settled
                && s.talk.is_some()
                && !s.told
            {
                s.told = true;
                v.push((server.clone(), *task, s.who.clone()));
            }
        }
        v
    }

    /// The last one first.
    pub fn runs(&self) -> Vec<Run<'_>> {
        self.put_together(|s| !s.hidden)
    }

    fn put_together(&self, shown: impl Fn(&Step) -> bool) -> Vec<Run<'_>> {
        let mut at: HashMap<u64, usize> = HashMap::new();
        let mut v: Vec<Run> = vec![];
        for s in self.steps.iter().filter(|s| shown(s)) {
            let i = *at.entry(s.run).or_insert_with(|| {
                v.push(Run { id: s.run, steps: vec![] });
                v.len() - 1
            });
            v[i].steps.push(s);
        }
        v.iter_mut().for_each(|r| r.steps.sort_by(|a, b| a.start.total_cmp(&b.start)));
        v.sort_by(|a, b| b.start().total_cmp(&a.start()));
        v
    }

    /// Requests that waited a second or more for a slot, and how long in all.
    pub fn waits(&self, place: &str, now: f64) -> (usize, f64) {
        let w = self.steps.iter().filter(|s| s.place == place).map(|s| s.waited(now)).filter(|&w| w >= 1.0);
        (w.clone().count(), w.sum())
    }

    /// Who had the slot while this one waited.
    fn blocker(&self, s: &Step, now: f64) -> Option<&Step> {
        let w = s.spans(now).into_iter().find(|x| x.0 == What::Wait && x.2 - x.1 >= 1.0)?;
        let busy = |o: &&Step| {
            let v = o.spans(now).into_iter().filter(|x| x.0 != What::Wait);
            v.map(|x| (x.2.min(w.2) - x.1.max(w.1)).max(0.0)).sum::<f64>()
        };
        let others = self.steps.iter().filter(|o| o.id != s.id && o.place == s.place && o.start < w.2 && o.end.unwrap_or(now) > w.1);
        others.max_by(|a, b| busy(a).total_cmp(&busy(b))).filter(|o| busy(o) > 0.5)
    }
}

pub struct Run<'a> {
    pub id: u64,
    pub steps: Vec<&'a Step>,
}

impl Run<'_> {
    pub fn start(&self) -> f64 {
        self.steps[0].start
    }

    fn end(&self, now: f64) -> f64 {
        self.steps.iter().map(|s| s.end.unwrap_or(now)).fold(self.start(), f64::max)
    }

    pub fn running(&self) -> bool {
        self.steps.iter().any(|s| s.end.is_none())
    }

    pub fn title(&self) -> String {
        match &self.steps[0] {
            s if s.talk.is_none() => "(only in the log)".into(),
            s if s.msgs == 0 => "(began earlier)".into(),
            s if s.title.is_empty() => "without words".into(),
            s => s.title.clone(),
        }
    }

    /// Seconds for each of `WHATS`.
    pub fn spent(&self, now: f64) -> [f64; 6] {
        let mut v = [0.0; 6];
        let mut until = self.start();
        for s in &self.steps {
            // requests can run side by side
            v[5] += (s.start - until).max(0.0);
            until = until.max(s.end.unwrap_or(now));
            for (w, a, b) in s.spans(now) {
                v[w as usize] += b - a;
            }
        }
        v
    }

    fn calls(&self) -> usize {
        self.steps.iter().map(|s| s.calls.len()).sum()
    }

    /// "edit ×12  bash ×3", the most used first
    fn tools(&self) -> String {
        let mut n: Vec<(&str, usize)> = vec![];
        for c in self.steps.iter().flat_map(|s| &s.calls) {
            match n.iter_mut().find(|x| x.0 == c) {
                Some(x) => x.1 += 1,
                None => n.push((c, 1)),
            }
        }
        n.sort_by_key(|x| std::cmp::Reverse(x.1));
        n.iter().map(|(c, n)| format!("{c} ×{n}")).collect::<Vec<_>>().join("  ")
    }
}

/// A bar of `w` cells for the time from `a` to `b`: in each cell what took most of it.
fn bar(spans: &[(What, f64, f64)], a: f64, b: f64, w: usize) -> Vec<Span<'static>> {
    let cell = (b - a).max(0.001) / w.max(1) as f64;
    let mut v: Vec<Option<What>> = (0..w)
        .map(|i| {
            let (x, y) = (a + i as f64 * cell, a + (i + 1) as f64 * cell);
            let part = |s: &(What, f64, f64)| s.2.min(y) - s.1.max(x);
            let mut sums = [0.0f64; 6];
            spans.iter().for_each(|s| sums[s.0 as usize] += part(s).max(0.0));
            let (i, most) = sums.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1))?;
            (most > cell / 2.0).then_some(WHATS[i].0)
        })
        .collect();
    // too short to be seen, but it was there
    if v.iter().all(Option::is_none)
        && let Some(s) = spans.iter().filter(|s| s.2 >= a && s.1 <= b).max_by(|a, b| (a.2 - a.1).total_cmp(&(b.2 - b.1)))
        && w > 0
    {
        v[(((s.1 - a) / cell).max(0.0) as usize).min(w - 1)] = Some(s.0);
    }
    v.chunk_by(|a, b| a == b)
        .map(|c| match c[0] {
            None => " ".repeat(c.len()).into(),
            Some(What::Outside) => "·".repeat(c.len()).fg(DIM),
            Some(What::Wait) => "░".repeat(c.len()).fg(BAD),
            Some(w) => "█".repeat(c.len()).fg(WHATS[w as usize].2),
        })
        .collect()
}

/// The shares of the whole time, as one bar.
fn shares(spent: &[f64; 6], w: usize) -> Line<'static> {
    let mut at = 0.0;
    let spans: Vec<_> = spent
        .iter()
        .enumerate()
        .map(|(i, s)| {
            at += s;
            (WHATS[i].0, at - s, at)
        })
        .collect();
    if at <= 0.0 { "".into() } else { bar(&spans, 0.0, at, w).into() }
}

/// What is chosen, and where things are on the screen.
#[derive(Default)]
pub struct Places {
    pub bar: Option<Bar>,
    /// the rows of runs, with the number of the first one
    pub runs: (Rect, usize),
    /// the rows of requests: the numbers of their steps
    pub steps: Vec<(Rect, u64)>,
    pub lower: Rect,
}

/// The request that is chosen, or else the last one.
pub fn chosen_step<'a>(r: &Run<'a>, step: Option<u64>) -> (usize, &'a Step) {
    let i = step.and_then(|id| r.steps.iter().position(|s| s.id == id)).unwrap_or(r.steps.len() - 1);
    (i, r.steps[i])
}

/// `chosen` counts from the newest run. `names`: of the servers by place, if there are several.
#[allow(clippy::too_many_arguments)]
pub fn draw(f: &mut Frame, a: Rect, book: &Book, names: &HashMap<String, String>, chosen: usize, step: Option<u64>, listens: bool, now: f64) -> Places {
    let runs = book.runs();
    let Some(r) = runs.get(chosen.min(runs.len().saturating_sub(1))) else {
        let t = if !book.steps.is_empty() {
            "\n No request of this part of the tree."
        } else {
            "\n No request yet. The requests that a program makes for one task are put together here."
        };
        f.render_widget(Paragraph::new(t).fg(DIM).block(panel("Runs".bold(), a.width)), a);
        return Places::default();
    };
    let top = (runs.len() as u16 + 3).min((a.height * 2 / 5).max(5));
    let [top, low] = Layout::vertical([Constraint::Length(top), Constraint::Min(0)]).areas(a);
    let mut out = Places { lower: low, ..Default::default() };

    let vis = top.height.saturating_sub(3) as usize;
    let from = from_row(chosen, vis, runs.len());
    // what the task is called needs room, so the others go if there is little
    let server = if a.width >= 75 { names.values().map(|n| n.width() as u16).max().unwrap_or(0).min(16) } else { 0 };
    let spare = a.width - if server > 0 { server + 2 } else { 0 };
    let time: u16 = match spare {
        130.. => 20,
        100.. => 12,
        _ => 0,
    };
    let all: [(&str, u16); 11] = [
        ("start", 8),
        ("task", 1),
        ("server", server),
        ("program", if spare >= 130 { 12 } else { 0 }),
        ("requests", 8),
        ("tools", if a.width >= 100 { 5 } else { 0 }),
        ("read", if a.width >= 65 { 7 } else { 0 }),
        ("cached", if a.width >= 100 { 6 } else { 0 }),
        ("written", if a.width >= 65 { 7 } else { 0 }),
        ("took", 8),
        (if time >= 19 { "where the time went" } else { "time" }, time),
    ];
    let there = |i: usize| all[i].1 > 0;
    let w: Vec<Constraint> =
        all.iter().enumerate().filter(|c| there(c.0)).map(|(i, c)| if i == 1 { Constraint::Fill(1) } else { Constraint::Length(c.1) }).collect();
    let room = widths(&w, 2, a.width.saturating_sub(2))[1];
    let rows = runs.iter().enumerate().skip(from).take(vis).map(|(i, r)| {
        let sum = |g: fn(&Usage) -> u64| r.steps.iter().map(|s| g(&s.usage)).sum::<u64>();
        let (cached, read) = (sum(|u| u.cached), sum(|u| u.read));
        let dash = |n: usize| if n == 0 { "–".to_string() } else { n.to_string() };
        let bad = r.steps.last().is_some_and(|s| s.failed);
        // a server tells the numbers at the end of an answer
        let known = read + cached > 0 || !r.running();
        let num = |n: u64| if known { count(n) } else { "–".into() };
        let cells = vec![
            Line::from(clock(r.start())),
            fitted(if r.steps[0].msgs > 0 && !r.steps[0].title.is_empty() { r.title().into() } else { r.title().fg(DIM) }, room),
            names.get(&r.steps[0].place).cloned().unwrap_or_default().fg(DIM).into(),
            fitted(program(&r.steps[0].who, &r.steps[0].from).to_string().fg(DIM), 12),
            r.steps.len().to_string().into(),
            dash(r.calls()).into(),
            num(read).into(),
            (if cached + read > 0 { format!("{:.0}%", cached as f64 * 100.0 / (cached + read) as f64) } else { "–".into() }).into(),
            num(sum(|u| u.wrote)).into(),
            Line::from(match (r.running(), bad) {
                (true, _) => dur(now - r.start()).fg(GEN).bold(),
                (_, true) => format!("{} ✖", dur(r.end(now) - r.start())).fg(BAD),
                _ => dur(r.end(now) - r.start()).into(),
            }),
            Line::from(shares(&r.spent(now), time as usize).into_iter().map(|s| s.not_reversed()).collect::<Vec<_>>()),
        ];
        table_row(cells.into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1).collect(), i == chosen)
    });
    let head = Row::new(all.iter().enumerate().filter(|c| there(c.0)).map(|c| c.1.0)).fg(DIM);
    let mut t = vec!["Runs".bold(), "  the requests of one task together".fg(DIM), position(from, vis, runs.len())];
    if !listens {
        t.push("  without the text of the Live tab: put together by time only".fg(WARN));
    }
    f.render_widget(Table::new(rows, w).header(head).column_spacing(2).block(panel(t, top.width)), top);
    out.bar = draw_bar(f, top, 1, from, vis, runs.len());
    out.runs = (Rect::new(top.x, top.y + 2, top.width, vis as u16).intersection(top), from);

    // the chosen one
    let name = fitted(r.title(), (low.width as usize).saturating_sub(24)).to_string();
    let b = panel(vec!["Timeline".bold(), "  ".into(), name.into(), format!("  {}", clock(r.start())).fg(DIM)], low.width);
    let inner = b.inner(low);
    f.render_widget(b, low);
    if inner.height < 4 || inner.width < 30 {
        return out;
    }
    let spent = r.spent(now);
    let mut l: Vec<Span> = vec![" ".into()];
    for (i, (w, name, c)) in WHATS.iter().enumerate().filter(|(i, _)| spent[*i] >= 0.05) {
        l.push(if *w == What::Outside { "· ".fg(*c) } else { "■ ".fg(*c) });
        l.push(format!("{name} ").fg(DIM));
        l.push(dur(spent[i]).bold());
        l.push("   ".into());
    }
    let mut lines: Vec<Line> = vec![l.into()];
    if r.calls() > 0 {
        lines.push(fitted(vec![" tools  ".fg(DIM), r.tools().into()], inner.width as usize));
    }

    let (from_t, to_t) = (r.start(), r.end(now).max(r.start() + 0.1));
    let (nth, at) = chosen_step(r, step);
    let label = if inner.width >= 110 { 48 } else { 26 }.min(inner.width as usize / 2);
    let w = inner.width as usize - label - 2;
    let mut scale = format!("{:label$} 0s", "");
    let end = dur(to_t - from_t);
    let gap = (label + 1 + w).saturating_sub(scale.chars().count() + end.chars().count());
    scale.push_str(&" ".repeat(gap));
    scale.push_str(&end);
    lines.push(Line::from(scale).fg(DIM));
    // what the server did for others at that time
    let others: Vec<(What, f64, f64)> = book
        .steps
        .iter()
        .filter(|s| s.run != r.id && s.place == r.steps[0].place && s.start < to_t && s.end.unwrap_or(now) > from_t)
        .flat_map(|s| s.spans(now))
        .filter(|s| s.0 != What::Wait)
        .collect();
    if others.iter().any(|s| s.2 > from_t && s.1 < to_t) {
        let mut v = vec![format!("{:<label$} ", " other runs").fg(DIM)];
        v.extend(bar(&others, from_t, to_t, w).into_iter().map(|s| s.content.replace(['█', '·'], "▒").fg(s.style.fg.unwrap_or(DIM))));
        lines.push(v.into());
    }
    // the line about the chosen one is the last
    let vis = (inner.height as usize).saturating_sub(lines.len() + 2);
    let first = from_row(nth, vis, r.steps.len());
    let y = inner.y + lines.len() as u16;
    for (i, s) in r.steps.iter().enumerate().skip(first).take(vis) {
        out.steps.push((Rect::new(inner.x, y + (i - first) as u16, inner.width, 1), s.id));
        let took = s.end.unwrap_or(now) - s.start;
        let does = match (&s.calls[..], s.end) {
            _ if s.failed => "failed".into(),
            ([], None) => "working".into(),
            ([], _) if s.talk.is_none() => format!("task {}", s.task.unwrap_or(0)),
            ([], _) => "answer".into(),
            (c, _) => c.join(" "),
        };
        let text = if label > 40 {
            format!(
                " {:>3} {} {:>7} {:>6} {}",
                i + 1,
                clock(s.start),
                dur(took),
                if s.end.is_none() && s.usage.wrote == 0 { "–".into() } else { count(s.usage.wrote) },
                does
            )
        } else {
            format!(" {:>3} {:>7} {}", i + 1, dur(took), does)
        };
        let text = format!("{:<label$}", fitted(text, label).to_string());
        let mut v = vec![if i == nth { text.reversed() } else { text.fg(if s.failed { BAD } else { Color::Reset }) }, " ".into()];
        v.extend(bar(&s.spans(now), from_t, to_t, w));
        lines.push(v.into());
    }
    if first + vis < r.steps.len() || first > 0 {
        lines.push(position(first, vis, r.steps.len()).into());
    } else {
        lines.push("".into());
    }
    let mut l: Vec<Span> = vec![format!(" request {}  ", nth + 1).bold()];
    for (w, x, y) in at.spans(now) {
        l.push(format!("{} ", WHATS[w as usize].1).fg(WHATS[w as usize].2));
        l.push(format!("{}  ", dur(y - x)).into());
    }
    let u = &at.usage;
    if u.read + u.cached + u.wrote > 0 {
        l.push(format!("{} from the cache, {} read, {} written", count(u.cached), count(u.read), count(u.wrote)).fg(DIM));
    }
    if let Some(o) = book.blocker(at, now) {
        let who = book.put_together(|s| s.run == o.run).first().map_or(String::new(), |x| x.title());
        // without the gap that the last one leaves
        l.push(format!("waited for {who}").fg(BAD));
    }
    lines.push(fitted(l, inner.width as usize));
    f.render_widget(Paragraph::new(lines), inner);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{Answer, Change, Why};
    use crate::tap::tests::talk;

    /// Asked at `start`, first words after 2 s, done after 10 s.
    fn ask(id: u64, start: f64, prompt: Vec<(&str, String)>, tool: bool) -> Arc<Talk> {
        let mut out = vec![(Kind::Thinking, "hm".into())];
        out.push(if tool { (Kind::Tool, "edit {\"a\": 1}".into()) } else { (Kind::Answer, "done".into()) });
        let mut t = (*talk(id, out, prompt, End::Done)).clone();
        (t.start, t.first, t.end) = (start, Some(start + 2.0), Some(start + 10.0));
        t.when = vec![(start + 2.0, start + 6.0), (start + 6.0, start + 10.0)];
        t.usage = Some(Usage { cached: 10, read: 5, read_ms: 500.0, wrote: id, wrote_ms: 8000.0 });
        Arc::new(t)
    }

    fn p(user: &[&str], tools: usize) -> Vec<(&'static str, String)> {
        let mut v: Vec<_> = user.iter().map(|u| ("user", u.to_string())).collect();
        v.extend((0..tools).flat_map(|i| [("tool call", "edit".to_string()), ("tool", format!("ok {i}"))]));
        v
    }

    #[test]
    fn one_task_is_one_run() {
        let mut b = Book::default();
        let mut grew = (*ask(5, 60.0, [p(&["<x>\nfix it"], 2), vec![("user", "[image] of the tool".into())]].concat(), false)).clone();
        grew.change = Some(Change { since: 20.0, why: Why::Grew(Answer::Same), same: 1, all: 1 });
        let v = [
            ask(1, 0.0, p(&["<x>\nfix it"], 0), true),
            ask(2, 12.0, p(&["something else"], 0), false),
            ask(3, 20.0, p(&["<x>\nfix it"], 1), true),
            // the same words again are a new task
            ask(4, 40.0, p(&["something else"], 0), false),
            Arc::new(grew),
            ask(6, 80.0, p(&["<x>\nfix it", "now the next"], 2), false),
        ];
        b.update("s", "", v.iter(), &[], true, 100.0);
        b.update("s", "", v.iter(), &[], true, 101.0);
        let runs = b.runs();
        let got: Vec<_> = runs.iter().map(|r| (r.title(), r.steps.iter().map(|s| s.talk.unwrap()).collect::<Vec<_>>())).collect();
        let t = |s: &str| s.to_string();
        assert_eq!(got, [(t("now the next"), vec![6]), (t("something else"), vec![4]), (t("something else"), vec![2]), (t("fix it"), vec![1, 3, 5])]);
        assert_eq!((runs[3].tools().as_str(), runs[3].calls()), ("edit ×2", 2));
        let s = runs[3].spent(101.0).map(|x| (x * 10.0).round() / 10.0);
        // waited 1.5 s before 0.5 s of reading, each time
        assert_eq!(s, [4.5, 1.5, 12.0, 4.0, 8.0, 40.0]);
    }

    fn req(task: i64, start: f64, end: Option<f64>) -> Req {
        let ms = |x: f64| if end.is_some() { x } else { 0.0 };
        Req { task, start, end, prompt_tok: 5, prompt_ms: ms(1000.0), gen_tok: 0, gen_ms: ms(3000.0), thinking: None, ..Default::default() }
    }

    #[test]
    fn the_log_tells_who_waited_for_whom() {
        let mut b = Book::default();
        let mut second = (*ask(3, 1.0, p(&["b"], 0), false)).clone();
        (second.first, second.end, second.state) = (None, None, End::Running);
        (second.out, second.when, second.usage) = (vec![], vec![], None);
        let v = [ask(2, 0.0, p(&["a"], 0), false), Arc::new(second)];
        // the clock of the log is 2 s behind
        let a = Req { gen_tok: 2, ..req(7, -2.0, Some(8.0)) };
        b.update("s", "", v.iter(), &[&a], true, 11.0);
        assert_eq!((b.steps.len(), b.steps[0].task, b.steps[1].queued), (2, Some(7), true));
        assert_eq!(b.steps[0].spans(11.0)[0], (What::Read, 0.0, 2.0));
        assert_eq!(b.steps[1].spans(11.0), [(What::Wait, 1.0, 11.0)]);
        assert_eq!(b.blocker(&b.steps[1], 11.0).map(|s| s.id), Some(1));
        let c = req(8, 8.2, None);
        b.update("s", "", v.iter(), &[&c, &a], true, 14.0);
        assert_eq!(b.steps[1].spans(14.0), [(What::Wait, 1.0, 10.2), (What::Read, 10.2, 14.0)]);
        assert_eq!(b.waits("", 14.0).0, 1);
        b.stopped("", 15.0);
        assert!(b.runs().iter().all(|r| !r.running()));
    }

    #[test]
    fn a_wrong_guess_is_taken_back() {
        let mut b = Book::default();
        let run = |id| {
            let mut t = (*ask(id, 20.0, p(&["x"], id as usize), false)).clone();
            (t.first, t.end, t.state, t.usage, t.out, t.when) = (None, None, End::Running, None, vec![], vec![]);
            Arc::new(t)
        };
        let first = ask(2, 0.0, p(&["a"], 0), false);
        let logged = |task, n: u64| Req { gen_tok: n, ..req(task, 20.0, Some(30.0)) };
        let a = Req { gen_tok: 2, ..req(1, 0.0, Some(10.0)) };
        // two at the same moment: the slot takes the later one first
        b.update("s", "", [first.clone(), run(5), run(6)].iter(), &[&a, &req(2, 20.0, None)], true, 21.0);
        assert_eq!(b.steps[1].task, Some(2));
        let done = [first, ask(5, 20.0, p(&["x"], 5), false), ask(6, 20.0, p(&["x"], 6), false)];
        for _ in 0..2 {
            b.update("s", "", done.iter(), &[&a, &logged(2, 6), &logged(3, 5)], true, 31.0);
        }
        assert_eq!((b.steps.len(), b.steps[1].task, b.steps[2].task), (3, Some(3), Some(2)));
    }

    #[test]
    fn counts_and_times_are_a_fingerprint() {
        let mut b = Book::default();
        let v = [ask(1, 0.0, p(&["a"], 0), false), ask(2, 9.8, p(&["b"], 0), false), ask(3, 20.0, p(&["c"], 0), false)];
        let r = |task: i64, start: f64, wrote: u64| Req { gen_tok: wrote, prompt_ms: 500.04, gen_ms: 7999.96, ..req(task, start, Some(start + 10.0)) };
        // the next one begins as this one ends, and is taken for it while it runs
        b.update("s", "", v[..1].iter(), &[&req(12, 9.9, None)], true, 10.1);
        b.clocks.insert("s".into(), 0.0);
        b.update("s", "", v[..1].iter(), &[&req(12, 9.9, None)], true, 10.2);
        assert_eq!(b.steps[0].task, Some(12));
        b.update("s", "", v[..2].iter(), &[&r(11, 0.0, 1), &req(12, 9.9, None)], true, 19.0);
        assert_eq!(b.steps[0].task, Some(11));
        let all = [r(11, 0.0, 1), r(12, 9.9, 2), r(13, 20.0, 3)];
        for t in [31.0, 50.0] {
            b.update("s", "", v.iter(), &all.iter().collect::<Vec<_>>(), true, t);
        }
        assert_eq!(b.steps.iter().map(|s| (s.task, s.settled)).collect::<Vec<_>>(), [(Some(11), true), (Some(12), true), (Some(13), true)]);
        // a clock that is far off
        let mut b = Book::default();
        let late: Vec<Req> = all.iter().map(|r| Req { start: r.start - 20.0, end: r.end.map(|e| e - 20.0), ..r.clone() }).collect();
        b.update("s", "", v.iter(), &late.iter().collect::<Vec<_>>(), true, 31.0);
        assert!(b.steps.len() == 3 && b.steps.iter().all(|s| s.settled) && b.clocks["s"] == 20.0);
    }

    #[test]
    fn without_text_the_pauses_tell() {
        let mut b = Book::default();
        let r = [req(1, 0.0, Some(4.0)), req(2, 5.0, Some(9.0)), req(3, 200.0, None)];
        b.update("s", "", [].iter(), &r.iter().collect::<Vec<_>>(), false, 203.0);
        let done = req(3, 200.0, Some(204.0));
        b.update("s", "", [].iter(), &[&done], false, 205.0);
        // another server has the same numbers
        b.update("t", "", [].iter(), &[&req(3, 500.0, Some(504.0))], false, 505.0);
        let n: Vec<_> = b.runs().iter().map(|r| r.steps.len()).collect();
        assert_eq!((n, b.steps[2].spans(205.0)), (vec![1, 1, 2], vec![(What::Read, 200.0, 201.0), (What::Write, 201.0, 204.0)]));
        // while the packets are read too, a request of the log is one of theirs that is late
        let mut b = Book::default();
        b.update("s", "", [].iter(), &[&done], true, 205.0);
        assert!(b.steps.is_empty());
        b.update("s", "", [].iter(), &[&done], true, 213.0);
        assert_eq!(b.steps.len(), 1);
    }

    #[test]
    fn an_answer_in_one_piece_took_its_time_too() {
        let mut t = (*ask(1, 0.0, p(&["a"], 0), false)).clone();
        (t.first, t.out, t.when) = (Some(10.0), vec![(Kind::Answer, "x".into())], vec![(10.0, 10.0)]);
        assert_eq!(Step::of(&t).spans(20.0), [(What::Wait, 0.0, 1.5), (What::Read, 1.5, 2.0), (What::Write, 2.0, 10.0)]);
    }

    #[test]
    fn one_part_of_the_tree() {
        let mut b = Book::default();
        let who = |id: &str, parent: Option<&str>| Who { harness: "X".into(), id: id.into(), parent: parent.map(String::from), ..Default::default() };
        let by = |mut t: Arc<Talk>, w: Who| {
            Arc::make_mut(&mut t).who = w;
            t
        };
        let v = [
            by(ask(1, 0.0, p(&["a"], 0), true), who("s", None)),
            by(ask(2, 20.0, p(&["b"], 0), false), who("c", Some("s"))),
            by(ask(3, 40.0, p(&["d"], 0), false), who("t", None)),
        ];
        let logged = Req { gen_tok: 3, ..req(9, 40.0, Some(50.0)) };
        b.update("s", "", v.iter(), &[&logged], true, 51.0);
        let t = b.tree(51.0);
        let mut n = |p: Pick| {
            b.show(&t, &p);
            b.runs().iter().map(|r| r.title()).collect::<Vec<_>>()
        };
        assert_eq!(n(Pick::Node("".into(), "s".into())), ["b", "a"]);
        assert_eq!((n(Pick::Only("".into(), "s".into())), n(Pick::All).len()), (vec!["a".to_string()], 3));
        let got = |b: &mut Book| b.senders().into_iter().map(|s| (s.1, s.2.id)).collect::<Vec<_>>();
        b.update("s", "", v.iter(), &[&logged], true, 52.0);
        assert_eq!((got(&mut b), got(&mut b)), (vec![(9, "t".to_string())], vec![]));
    }

    #[test]
    fn bars() {
        let text = |v: Vec<Span>| v.iter().map(|s| s.content.to_string()).collect::<String>();
        let v = [(What::Wait, 0.0, 2.0), (What::Read, 2.0, 5.0), (What::Outside, 5.0, 6.0)];
        assert_eq!(text(bar(&v, 0.0, 10.0, 10)), "░░███·    ");
        assert_eq!(text(bar(&[(What::Write, 5.0, 5.01)], 0.0, 10.0, 10)), "     █    ");
        assert_eq!(text(bar(&v, 0.0, 10.0, 0)), "");
    }
}
