//! The windows of the Live tab: one for each session or subagent that is at work, as many as there
//! is room for. The others have a line below them.
//!
//! If only one is at work on the only server there is one window, with the text of all requests.

use crate::command::Run;
use crate::live::{Feed, Move, Take, program, shorten};
use crate::sharp::Spot;
use crate::tap::{Kind, Note, Talk};
use crate::tree::{Pick, Tree};
use crate::ui::{Bar, DIM, GEN, OK, PROMPT, WARN, dur, fitted};
use crate::who::Who;
use ratatui::crossterm::event::KeyCode;
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use unicode_width::UnicodeWidthStr;

/// A window is not smaller than this, unless it is the only one.
const LEAST: (u16, u16) = (50, 9);
/// who pauses keeps a window only as long as all have this much, and gets a new one only with this
const SOME: (u16, u16) = (50, 11);
const EASY: (u16, u16) = (55, 14);
/// more than this does not make a window better to read
const ENOUGH: (u16, u16) = (100, 30);
/// A window stays for so many seconds after the last word, as a session goes on after its tools.
const STAY: f64 = 20.0;
/// it is not given to another one so soon, or if there are only few windows
const KEEP: (f64, f64) = (8.0, 3.0);
/// a short request for a title or the like gets no window
const BRIEF: f64 = 1.0;
/// a command whose end cannot be seen counts as running for so long
const COMMAND: f64 = 120.0;
/// after a longer break nobody has watched
const BREAK: f64 = 1.5;

/// A session or subagent on a server.
type Key = (String, String);

fn key(w: &Who) -> Key {
    (w.place.clone(), w.id.clone())
}

/// How much a session matters now. The order counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    /// it writes, or its prompt is read, or the user reads it
    Busy,
    /// between two requests
    Pause,
    /// its request waits for its turn
    Queue,
    /// nothing goes on, but it is the last one of a server
    Last,
}

struct Lane {
    key: Key,
    rank: Rank,
    talks: Vec<Arc<Talk>>,
    /// what it is about
    label: String,
}

/// What the windows have to know besides the text.
pub struct Around<'a> {
    pub tree: &'a Tree,
    /// the servers in their order, and how many requests each of them works on
    pub servers: Vec<(String, usize)>,
    /// how far the prompt of a request is read
    pub parts: HashMap<u64, f64>,
    pub now: f64,
}

#[derive(Default)]
pub struct Wall {
    /// the text of all requests
    main: Feed,
    panes: HashMap<Key, Feed>,
    /// all sessions, in the order in which they came
    known: Vec<Key>,
    /// those that may have a window or a line, in the order of the screen
    lanes: Vec<Lane>,
    servers: usize,
    /// those with a window, from the last plan: column by column
    shown: Vec<Vec<Key>>,
    focus: Option<Key>,
    /// this one has all the room
    big: Option<Key>,
    /// the user wants one text
    pub joined: bool,
    last: Option<Instant>,
    area: Rect,
    /// the plan does not hold any more
    again: bool,
    /// from the last drawing, for the mouse
    places: Vec<(Rect, Key)>,
    lines: Vec<(Rect, Key)>,
    pub search: String,
    pub sharp: bool,
    pub cell: Option<(u16, u16)>,
    pub only: Option<String>,
    pub loops: Arc<HashMap<u64, String>>,
    pub names: Arc<HashMap<String, String>>,
    pub runs: Arc<HashMap<u64, Vec<Run>>>,
    /// the keys go elsewhere, so no window is marked
    pub away: bool,
}

/// How good a window of this size is to read, 0 to 1.
fn good(w: u16, h: u16) -> f64 {
    let part = |x: u16, enough: u16| (x as f64 / enough as f64).min(1.0);
    part(w, ENOUGH.0) * part(h, ENOUGH.1)
}

/// How many windows each column has. `groups`: how many belong to each server.
fn columns(a: Rect, n: usize, groups: &[usize]) -> Vec<usize> {
    let mut best = (0.0, vec![n]);
    let mut look = |v: Vec<usize>, more: f64| {
        let w = a.width / v.len() as u16;
        let tall = v.iter().copied().max().unwrap_or(1).max(1) as u16;
        if v.len() > 1 && w < LEAST.0 || tall > 1 && a.height / tall < LEAST.1 {
            return;
        }
        let sum: f64 = v.iter().map(|&k| k as f64 * good(w, a.height / k as u16)).sum::<f64>() * more;
        if sum > best.0 {
            best = (sum, v);
        }
    };
    for c in 1..=n {
        // the first columns have fewer, and so larger ones
        look((0..c).map(|i| n / c + (i >= c - n % c) as usize).collect(), 1.0);
    }
    if groups.len() > 1 {
        // a column for each server is easier to understand
        look(groups.to_vec(), 1.2);
    }
    best.1
}

/// Divides the height of a column. `parts`: how much each window counts.
fn heights(h: u16, parts: &[u16]) -> Vec<u16> {
    let least = LEAST.1.min(h / parts.len().max(1) as u16);
    let free = h - least * parts.len() as u16;
    let all: u16 = parts.iter().sum();
    // rounded so that they add up
    let mut sum = 0;
    let mut upto = |p: u16| {
        let before = free as u32 * sum as u32 / all as u32;
        sum += p;
        (free as u32 * sum as u32 / all as u32 - before) as u16 + least
    };
    parts.iter().map(|&p| upto(p)).collect()
}

/// The most windows of this size that fit.
fn room(a: Rect, size: (u16, u16)) -> usize {
    ((a.width / size.0).max(1) * (a.height / size.1).max(1)) as usize
}

fn ended(l: &[Arc<Talk>]) -> f64 {
    l.iter().filter_map(|t| t.end).fold(0.0, f64::max)
}

impl Wall {
    fn feed(&self) -> &Feed {
        self.focus.as_ref().filter(|_| self.is_split()).and_then(|k| self.panes.get(k)).unwrap_or(&self.main)
    }

    fn talks<'a>(&'a self, all: &'a [Arc<Talk>]) -> &'a [Arc<Talk>] {
        let k = self.focus.as_ref().filter(|_| self.is_split());
        k.and_then(|k| self.lanes.iter().find(|l| l.key == *k)).map_or(all, |l| &l.talks)
    }

    /// There are windows of single sessions, not one with everything.
    pub fn is_split(&self) -> bool {
        !self.shown.is_empty()
    }

    pub fn is_big(&self) -> bool {
        self.big.is_some()
    }

    /// Other windows, or lines for them, are there too.
    pub fn has_more(&self) -> bool {
        self.is_split() && self.lanes.len() > 1
    }

    /// Lists the sessions that matter now.
    fn look(&mut self, all: &[Arc<Talk>], x: &Around) {
        let mut by: HashMap<Key, Vec<Arc<Talk>>> = HashMap::new();
        for t in all {
            let k = key(&t.who);
            if !self.known.contains(&k) {
                self.known.push(k.clone());
            }
            by.entry(k).or_default().push(t.clone());
        }
        self.known.retain(|k| by.contains_key(k));
        self.panes.retain(|k, _| by.contains_key(k));
        let place = |p: &str| x.servers.iter().position(|s| s.0 == p).unwrap_or(usize::MAX);
        self.known.sort_by_key(|k| place(&k.0));

        // the prompts that are read now: a server takes them in their order
        let mut turn: Vec<&Arc<Talk>> = all.iter().filter(|t| t.end.is_none() && t.first.is_none()).collect();
        turn.sort_by(|a, b| a.start.total_cmp(&b.start));
        let mut free: HashMap<&str, usize> = HashMap::new();
        for (p, busy) in &x.servers {
            let writing = all.iter().filter(|t| t.who.place == *p && t.end.is_none() && t.first.is_some()).count();
            // without a word about its slots it has at least one
            free.insert(p, (*busy).max(1).saturating_sub(writing));
        }
        turn.retain(|t| {
            let n = free.entry(&t.who.place).or_insert(1);
            let yes = *n > 0;
            *n = n.saturating_sub(1);
            yes
        });
        let mut lanes = vec![];
        for k in &self.known {
            let Some(talks) = by.remove(k) else { continue };
            let end = ended(&talks);
            let open = talks.iter().filter(|t| t.end.is_none());
            let since = open.clone().map(|t| t.start).fold(f64::MAX, f64::min);
            let young = x.now - since < BRIEF;
            let works = open.clone().any(|t| t.first.is_some()) || turn.iter().any(|t| key(&t.who) == *k);
            let command = || {
                let runs = talks.iter().rev().take(3).filter_map(|t| self.runs.get(&t.id)).flatten();
                runs.filter(|r| r.end.is_none()).any(|r| r.open || x.now - r.start < COMMAND)
            };
            // who was at work for a moment only does not keep a window for long
            let first = talks.iter().map(|t| t.start).fold(f64::MAX, f64::min);
            let stay = ((end - first) * 2.0).clamp(0.0, STAY);
            let held = self.panes.get(k).is_some_and(Feed::is_held);
            let rank = if held || self.big.as_ref() == Some(k) || works && (end > 0.0 || !young) {
                Rank::Busy
            } else if end > 0.0 && (x.now - end < stay || command()) {
                Rank::Pause
            } else if open.count() > 0 && !works && (end > 0.0 || !young) {
                Rank::Queue
            } else {
                Rank::Last
            };
            let label = x.tree.name(&Pick::Node(k.0.clone(), k.1.clone()), x.now);
            lanes.push(Lane { key: k.clone(), rank, talks, label });
        }
        // of a server without any work only the last session, and only among several servers
        let mut servers: Vec<&String> = lanes.iter().map(|l| &l.key.0).collect();
        servers.dedup();
        let several = self.names.len() > 1 && servers.len() > 1;
        let mut keep = vec![];
        for s in servers.iter().copied().filter(|_| several) {
            let own = || lanes.iter().filter(|l| l.key.0 == *s);
            if own().all(|l| l.rank == Rank::Last) {
                keep.extend(own().filter(|l| ended(&l.talks) > 0.0).max_by(|a, b| ended(&a.talks).total_cmp(&ended(&b.talks))).map(|l| l.key.clone()));
            }
        }
        self.servers = servers.len();
        lanes.retain(|l| l.rank != Rank::Last || keep.contains(&l.key));
        self.lanes = lanes;
        self.big = self.big.take().filter(|k| self.lanes.iter().any(|l| l.key == *k));
    }

    /// Decides who has a window, and where.
    fn plan(&mut self, now: f64) {
        let was: Vec<Key> = self.shown.drain(..).flatten().collect();
        let several = self.names.len() > 1 && self.servers > 1;
        let held = self.lanes.iter().any(|l| self.panes.get(&l.key).is_some_and(Feed::is_held));
        // one text is enough, or wanted, or being read
        if self.joined || self.main.is_held() || self.lanes.is_empty() || self.lanes.len() == 1 && !several && !held && self.big.is_none() {
            return;
        }
        let working = self.lanes.iter().any(|l| l.rank < Rank::Last);
        let keep = if room(self.area, LEAST) > 2 { KEEP.0 } else { KEEP.1 };
        // (least room, rank, number)
        let mut v: Vec<((u16, u16), Rank, usize)> = vec![];
        for (i, l) in self.lanes.iter().enumerate() {
            let on = was.contains(&l.key);
            // a line is enough for who only waits, and for a server that rests while another works
            if l.rank == Rank::Last && working || l.rank == Rank::Queue && !on && self.lanes.iter().any(|l| l.rank < Rank::Queue) {
                continue;
            }
            let (rank, least) = match l.rank {
                Rank::Busy => (Rank::Busy, LEAST),
                Rank::Pause if on && now - ended(&l.talks) < keep => (Rank::Busy, LEAST),
                _ if on => (Rank::Pause, SOME),
                _ => (Rank::Queue, EASY),
            };
            v.push((least, rank, if on { i } else { i + self.lanes.len() }));
        }
        v.sort_by_key(|x| (x.1, x.2));
        let (a, n) = (self.area, v.len());
        // the lines need room too
        let left = |n: usize| Rect { height: a.height.saturating_sub(strip(self.lanes.len() - n, a.height)), ..a };
        let fits = |n: usize| n <= room(left(n), v[n - 1].0);
        let n = (1..=n).rev().find(|&n| fits(n)).unwrap_or(1);
        let mut v: Vec<usize> = v.into_iter().take(n).map(|x| x.2 % self.lanes.len()).collect();
        v.sort();
        if let Some(b) = &self.big {
            v.retain(|&i| self.lanes[i].key == *b);
            if v.is_empty() {
                v.extend(self.lanes.iter().position(|l| l.key == *b));
            }
        }
        let a = Rect { height: a.height.saturating_sub(strip(self.lanes.len() - v.len(), a.height)), ..a };
        let mut groups: Vec<usize> = vec![];
        for (n, &i) in v.iter().enumerate() {
            match groups.last_mut().filter(|_| self.lanes[v[n - 1]].key.0 == self.lanes[i].key.0) {
                Some(g) => *g += 1,
                None => groups.push(1),
            }
        }
        let mut keys = v.iter().map(|&i| self.lanes[i].key.clone());
        self.shown = columns(a, v.len(), &groups).into_iter().map(|n| keys.by_ref().take(n).collect()).collect();
        let all: Vec<&Key> = self.shown.iter().flatten().collect();
        if self.focus.as_ref().is_none_or(|f| !all.contains(&f)) {
            self.focus = all.first().map(|k| (*k).clone());
        }
    }

    /// Moves the texts on. Called for each picture, but not while the screen is held still.
    pub fn advance(&mut self, all: &[Arc<Talk>], x: &Around, now: Instant) {
        let watched = self.last.replace(now).is_some_and(|l| now.duration_since(l).as_secs_f64() < BREAK);
        self.look(all, x);
        self.plan(x.now);
        // the one that is being read, if it is clear which it is
        let part = |v: &[Arc<Talk>]| {
            let mut r = v.iter().filter(|t| t.end.is_none() && t.first.is_none());
            r.next().filter(|_| r.next().is_none()).and_then(|t| x.parts.get(&t.id)).copied()
        };
        if !self.is_split() {
            self.panes.clear();
            return self.main.advance(all, part(all), now);
        }
        let keys: Vec<Key> = self.shown.iter().flatten().cloned().collect();
        self.panes.retain(|k, _| self.lanes.iter().any(|l| l.key == *k));
        for k in keys {
            let Some(l) = self.lanes.iter().find(|l| l.key == k) else { continue };
            let f = self.panes.entry(k).or_insert_with(|| {
                let mut f = self.main.another();
                if watched && l.talks.iter().all(|t| t.end.is_none()) {
                    // it has just begun, and somebody is watching
                    f.begin(now);
                }
                f
            });
            f.advance(&l.talks, part(&l.talks), now);
        }
    }

    fn sync(&mut self) {
        let n = self.shown.iter().map(Vec::len).sum::<usize>();
        for (k, f) in self.panes.iter_mut().map(|(k, f)| (Some(k), f)).chain([(None, &mut self.main)]) {
            (f.sharp, f.cell) = (self.sharp, self.cell);
            (f.names, f.loops, f.runs) = (self.names.clone(), self.loops.clone(), self.runs.clone());
            if f.search != self.search {
                f.search = self.search.clone();
            }
            // once is enough
            f.only = self.only.clone().filter(|_| k.is_none() || k == self.focus.as_ref());
            f.small = k.is_some() && n > 1;
            f.label = k.and_then(|k| self.lanes.iter().find(|l| l.key == *k)).map(|l| l.label.clone());
        }
    }

    pub fn draw(&mut self, f: &mut Frame, a: Rect, note: &Note, all: &[Arc<Talk>], now: f64) {
        self.places.clear();
        self.lines.clear();
        if self.area != a || self.again {
            (self.area, self.again) = (a, false);
            self.plan(now);
            let keys: Vec<Key> = self.shown.iter().flatten().cloned().collect();
            for k in keys {
                self.panes.entry(k).or_insert_with(|| self.main.another());
            }
        }
        self.sync();
        if !self.is_split() {
            return self.main.draw(f, a, note, all, now);
        }
        let hidden = self.lanes.iter().filter(|l| !self.shown.iter().flatten().any(|k| *k == l.key)).count();
        let [top, below] = Layout::vertical([Constraint::Fill(1), Constraint::Length(strip(hidden, a.height))]).areas(a);
        let cols = Layout::horizontal(vec![Constraint::Fill(1); self.shown.len()]).split(top);
        let many = self.shown.iter().map(Vec::len).sum::<usize>() > 1;
        for (v, c) in self.shown.iter().zip(cols.iter()) {
            // who works has more of the room than who has paused for some time
            let part = |k: &Key| self.lanes.iter().find(|l| l.key == *k).is_some_and(|l| l.rank == Rank::Busy || now - ended(&l.talks) < KEEP.0) as u16 + 1;
            let parts: Vec<u16> = v.iter().map(part).collect();
            let mut y = c.y;
            for (k, h) in v.iter().zip(heights(c.height, &parts)) {
                let r = Rect::new(c.x, y, c.width, h);
                y += h;
                let (Some(l), Some(p)) = (self.lanes.iter().find(|l| l.key == *k), self.panes.get_mut(k)) else { continue };
                p.draw(f, r, note, &l.talks, now);
                if many && !self.away && self.focus.as_ref() == Some(k) {
                    light(f.buffer_mut(), r);
                }
                self.places.push((r, k.clone()));
            }
        }
        self.others(f, below, now);
    }

    /// A line for each session without a window.
    fn others(&mut self, f: &mut Frame, a: Rect, now: f64) {
        if a.is_empty() {
            return;
        }
        let mut v: Vec<&Lane> = self.lanes.iter().filter(|l| !self.shown.iter().flatten().any(|k| *k == l.key)).collect();
        v.sort_by_key(|l| l.rank);
        let mut a = a;
        if a.height > 1 {
            let t = vec![" More ".bold(), format!("{} without a window ", v.len()).fg(DIM)];
            f.render_widget(Block::new().borders(Borders::TOP).border_style(Style::new().fg(DIM)).title(fitted(t, a.width as usize)), a);
            (a.y, a.height) = (a.y + 1, a.height - 1);
        }
        let h = a.height as usize;
        let fit = if v.len() > h { h - 1 } else { h };
        let w = a.width as usize;
        // the same columns in all lines
        let titles = v.iter().map(|l| l.label.width()).max().unwrap_or(0).clamp(10, (w / 3).max(10));
        let who = |l: &Lane| {
            let t = l.talks.last().unwrap();
            format!("  {}{}", program(&t.who, &t.from), self.names.get(&l.key.0).map_or(String::new(), |n| format!(" on {n}")))
        };
        let whos: Vec<String> = v.iter().take(fit).map(|l| who(l)).collect();
        let widest = whos.iter().map(|w| w.width()).max().unwrap_or(0);
        for (y, l) in v.iter().take(fit).enumerate() {
            let r = Rect::new(a.x, a.y + y as u16, a.width, 1);
            let mut s = line(l, titles, now);
            s.push_span(format!("{}{}", whos[y], " ".repeat(widest - whos[y].width())).fg(DIM));
            // its last words, if there is room for some
            if s.width() + 20 <= w
                && let Some(words) = last_words(l)
            {
                s.push_span(format!("  {words}").fg(Color::Gray).italic());
            }
            f.render_widget(fitted(s, w), r);
            self.lines.push((r, l.key.clone()));
        }
        if fit < v.len() {
            let n = v.len() - fit;
            let busy = v[fit..].iter().filter(|l| l.rank == Rank::Busy).count();
            let t = if busy > 0 { format!(" +{n} more, {busy} at work") } else { format!(" +{n} more") };
            f.render_widget(fitted(t.fg(DIM), w), Rect::new(a.x, a.y + fit as u16, a.width, 1));
        }
    }

    /// The next window, or the one before.
    pub fn next(&mut self, n: isize) {
        // also those without a window, if one has all the room
        let v: Vec<Key> = if self.big.is_some() { self.lanes.iter().map(|l| l.key.clone()).collect() } else { self.shown.iter().flatten().cloned().collect() };
        if v.is_empty() {
            return;
        }
        let i = v.iter().position(|k| Some(k) == self.focus.as_ref()).unwrap_or(0) as isize;
        let k = v[(i + n).rem_euclid(v.len() as isize) as usize].clone();
        self.choose(k);
    }

    fn choose(&mut self, k: Key) {
        if self.big.is_some() {
            self.big = Some(k.clone());
            self.again = true;
        }
        self.focus = Some(k);
    }

    /// The window at the side of this one. False if there is none.
    pub fn beside(&mut self, x: isize, y: isize) -> bool {
        let Some(a) = self.places.iter().find(|p| Some(&p.1) == self.focus.as_ref()).map(|p| p.0) else { return false };
        let mid = |r: Rect| (r.x as isize + r.width as isize / 2, r.y as isize + r.height as isize / 2);
        let (ax, ay) = mid(a);
        let there = |r: Rect| match (x, y) {
            (1, _) => r.x >= a.right(),
            (-1, _) => r.right() <= a.x,
            (_, 1) => r.y >= a.bottom() && r.x == a.x,
            _ => r.bottom() <= a.y && r.x == a.x,
        };
        let far = |r: Rect| {
            let (bx, by) = mid(r);
            if x != 0 { ((bx - ax).abs(), (by - ay).abs()) } else { ((by - ay).abs(), 0) }
        };
        let to = self.places.iter().filter(|p| there(p.0)).min_by_key(|p| far(p.0)).map(|p| p.1.clone());
        let found = to.is_some();
        self.focus = to.or(self.focus.take());
        found
    }

    /// Gives all the room to the chosen window, or takes it back.
    pub fn enlarge(&mut self) {
        self.big = if self.big.is_some() { None } else { self.focus.clone().filter(|_| self.is_split()) };
        self.again = true;
    }

    /// Chooses what is under the mouse. True if that was all: a line, or the title of a window.
    pub fn point(&mut self, x: u16, y: u16, click: bool) -> bool {
        let at = Position::new(x, y);
        if let Some(k) = self.lines.iter().find(|l| l.0.contains(at)).map(|l| l.1.clone()).filter(|_| click) {
            (self.big, self.focus) = (Some(k.clone()), Some(k));
            self.again = true;
            return true;
        }
        let Some((r, k)) = self.places.iter().find(|p| p.0.contains(at)).cloned() else { return false };
        let title = click && y == r.y && (self.places.len() > 1 || self.big.is_some());
        self.focus = Some(k);
        if title {
            self.enlarge();
        }
        title
    }

    /// Other requests are shown from now on.
    pub fn restart(&mut self) {
        self.main.restart();
        self.panes.clear();
        self.shown.clear();
        self.lanes.clear();
        (self.big, self.focus, self.last) = (None, None, None);
        self.again = true;
    }

    /// True if the key was one for this tab.
    pub fn key(&mut self, k: KeyCode) -> bool {
        match k {
            KeyCode::Char('v') => {
                // what was looked at stays where it is only as long as its window is there
                self.joined = !self.joined;
                self.big = None;
                self.panes.clear();
                self.main.restart();
                self.again = true;
            }
            KeyCode::Char('.') => self.next(1),
            KeyCode::Char(',') => self.next(-1),
            KeyCode::Enter => self.enlarge(),
            _ => {
                if !self.main.key(k) {
                    return false;
                }
                self.panes.values_mut().for_each(|f| f.like(&self.main));
            }
        }
        true
    }

    pub fn wraps(&self) -> bool {
        self.main.wrap
    }

    pub fn go(&mut self, m: Move, all: &[Arc<Talk>]) {
        self.sync();
        let k = self.focus.clone().filter(|_| self.is_split());
        match k.and_then(|k| Some((self.lanes.iter().find(|l| l.key == k)?, self.panes.get_mut(&k)?))) {
            Some((l, f)) => f.go(m, &l.talks),
            None => self.main.go(m, all),
        }
    }

    pub fn show_row(&mut self, row: usize) {
        match self.focus.clone().filter(|_| self.is_split()).and_then(|k| self.panes.get_mut(&k)) {
            Some(f) => f.show_row(row),
            None => self.main.show_row(row),
        }
    }

    /// Brings a request to the top of the screen, in the text of all.
    pub fn show(&mut self, id: u64) {
        self.panes.clear();
        self.shown.clear();
        self.big = None;
        self.main.show(id);
    }

    /// Leaves the search, or else the large window.
    pub fn leave(&mut self) {
        if self.search.is_empty() && self.big.is_some() {
            return self.enlarge();
        }
        self.stop_search();
    }

    pub fn stop_search(&mut self) {
        self.search.clear();
        self.panes.values_mut().chain([&mut self.main]).for_each(Feed::stop_search);
    }

    pub fn take(&self, what: Take, all: &[Arc<Talk>]) -> Option<(String, String)> {
        self.feed().take(what, self.talks(all))
    }

    pub fn talk<'a>(&'a self, all: &'a [Arc<Talk>]) -> Option<&'a Arc<Talk>> {
        self.feed().talk(self.talks(all))
    }

    pub fn link(&self, x: u16, y: u16) -> Option<usize> {
        self.feed().link(x, y)
    }

    pub fn bar(&self) -> Option<Bar> {
        self.feed().bar
    }

    pub fn sign(&self) -> Rect {
        self.feed().sign
    }

    /// The pictures of all windows.
    pub fn spots(&mut self) -> Vec<Spot> {
        let mut v = std::mem::take(&mut self.main.spots);
        self.panes.values_mut().for_each(|f| v.append(&mut f.spots));
        v
    }
}

/// What a session without a window does, since when, and what it is about.
fn line(l: &Lane, titles: usize, now: f64) -> Line<'static> {
    let t = l.talks.iter().rfind(|t| t.end.is_none()).or(l.talks.last()).unwrap();
    let ago = dur((now - ended(&l.talks)).max(0.0));
    let (st, c, time) = match (l.rank, t.out.last()) {
        (Rank::Queue, _) => ("waiting", WARN, dur(now - t.start)),
        (Rank::Last, _) => ("idle", DIM, format!("for {ago}")),
        (Rank::Pause, _) => ("paused", OK, format!("for {ago}")),
        (_, None) => ("reading", PROMPT, dur(now - t.start)),
        (_, Some((Kind::Thinking, _))) => ("thinking", Color::Blue, dur(now - t.start)),
        (_, Some((Kind::Tool, _))) => ("calling", WARN, dur(now - t.start)),
        _ => ("writing", GEN, dur(now - t.start)),
    };
    let mut s = vec![format!(" ● {st:<8} ").fg(c), format!("{time:<8} ").into()];
    let title = fitted(l.label.clone(), titles).to_string();
    let gap = " ".repeat(titles.saturating_sub(title.width()));
    s.push(format!("{title}{gap}").bold());
    s.into()
}

fn last_words(l: &Lane) -> Option<String> {
    let t = l.talks.iter().rfind(|t| t.end.is_none()).or(l.talks.last())?;
    let (_, o) = t.out.last().filter(|_| l.rank < Rank::Queue)?;
    let end = o.lines().rev().find(|l| l.chars().any(char::is_alphanumeric))?;
    // without the signs of Markdown before them
    let end = end.trim_start_matches(|c: char| c.is_whitespace() || "|#>-*+`".contains(c));
    Some(shorten(&crate::logs::sanitize(&end.split_whitespace().collect::<Vec<_>>().join(" ")), 200))
}

/// The rows for `n` sessions without a window: one for each, and one above them if that is not too much.
fn strip(n: usize, h: u16) -> u16 {
    match (n as u16, h) {
        (0, _) | (_, 0..6) => 0,
        (_, 6..18) => 1,
        (n, _) => n.min((h / 6).clamp(1, 6)) + 1,
    }
}

/// The border of the chosen window.
fn light(b: &mut Buffer, r: Rect) {
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            let edge = x == r.x || x + 1 == r.right() || y == r.y || y + 1 == r.bottom();
            let c = &mut b[(x, y)];
            if edge && c.fg == DIM && "╭╮╰╯─│".contains(c.symbol()) {
                c.set_fg(GEN);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tap::End;
    use crate::tree::{Item, State};
    use std::time::Duration;

    struct Screen {
        wall: Wall,
        talks: Vec<Arc<Talk>>,
        servers: Vec<(String, usize)>,
        now: f64,
        t: Instant,
        size: (u16, u16),
    }

    /// A request of session `who` on server `p`: "S" writes, "r" is read or waits, a number is its end.
    fn ask(id: u64, p: &str, who: &str, start: f64, state: &str) -> Arc<Talk> {
        let end: Option<f64> = state.parse().ok();
        let out = if state == "r" { vec![] } else { vec![(Kind::Answer, format!("words of {who} number {id}"))] };
        let mut t = crate::tap::tests::talk(id, out, vec![("user", format!("question {id}"))], if end.is_some() { End::Done } else { End::Running });
        let w = Arc::make_mut(&mut t);
        (w.start, w.end, w.first) = (start, end, w.first.map(|_| start + 0.5));
        w.who = Who { place: p.into(), harness: "oh-my-pi".into(), id: who.into(), parent: None };
        t
    }

    impl Screen {
        fn new(places: &[&str], talks: Vec<Arc<Talk>>) -> Self {
            let mut wall = Wall::default();
            if places.len() > 1 {
                wall.names = Arc::new(places.iter().map(|p| (p.to_string(), format!("server {p}"))).collect());
            }
            let servers = places.iter().map(|p| (p.to_string(), 4)).collect();
            Screen { wall, talks, servers, now: 100.0, t: Instant::now(), size: (160, 45) }
        }

        fn show(&mut self) -> String {
            self.step(0.05);
            self.step(0.05)
        }

        fn step(&mut self, sec: f64) -> String {
            (self.now, self.t) = (self.now + sec, self.t + Duration::from_secs_f64(sec));
            let titles: Vec<String> = self.talks.iter().map(|t| format!("Task of {}", t.who.id)).collect();
            let item = |(t, title)| {
                let t: &Arc<Talk> = t;
                let title: &String = title;
                Item { who: &t.who, title, rank: 2, start: t.start, end: t.end.unwrap_or(self.now), state: State::Write }
            };
            let tree = Tree::new(self.talks.iter().zip(&titles).map(item));
            let x = Around { tree: &tree, servers: self.servers.clone(), parts: HashMap::new(), now: self.now };
            self.wall.advance(&self.talks, &x, self.t);
            let mut t = Terminal::new(ratatui::backend::TestBackend::new(self.size.0, self.size.1)).unwrap();
            t.draw(|f| self.wall.draw(f, f.area(), &Note::On, &self.talks, self.now)).unwrap();
            let b = t.backend().buffer();
            (0..self.size.1).map(|y| (0..self.size.0).map(|x| b[(x, y)].symbol()).collect::<String>() + "\n").collect()
        }

        fn shape(&self) -> Vec<usize> {
            self.wall.shown.iter().map(Vec::len).collect()
        }
    }

    fn many(n: u64) -> Vec<Arc<Talk>> {
        (0..n).map(|i| ask(i + 1, if i % 2 == 0 { "a" } else { "b" }, &format!("s{i}"), 90.0 + i as f64 * 0.1, "S")).collect()
    }

    #[test]
    fn the_grid_follows_the_room() {
        let c = |w, h, n| columns(Rect::new(0, 0, w, h), n, &[n]);
        // wide: side by side. Not so wide: one above the other
        assert_eq!((c(200, 45, 2), c(124, 45, 2), c(80, 20, 2)), (vec![1, 1], vec![2], vec![2]));
        assert_eq!((c(200, 45, 3), c(300, 45, 3), c(200, 45, 4)), (vec![1, 2], vec![1, 1, 1], vec![2, 2]));
        // a column for each server
        assert_eq!(columns(Rect::new(0, 0, 200, 45), 4, &[1, 3]), vec![1, 3]);
        assert_eq!((heights(40, &[2, 1]), heights(40, &[1, 1]), heights(18, &[2, 1]), heights(5, &[2])), (vec![23, 17], vec![20, 20], vec![9, 9], vec![5]));
        for (w, h) in [(1, 1), (40, 9), (80, 20), (93, 29), (124, 45), (200, 60), (320, 90)] {
            for n in 1..=room(Rect::new(0, 0, w, h), LEAST) {
                let v = c(w, h, n);
                assert_eq!(v.iter().sum::<usize>(), n, "{w}x{h} {n}");
                assert!(n == 1 || h / *v.iter().max().unwrap() as u16 >= LEAST.1 && (v.len() == 1 || w / v.len() as u16 >= LEAST.0), "{w}x{h} {n}: {v:?}");
            }
        }
    }

    #[test]
    fn everybody_has_a_window_or_a_line() {
        for (w, h) in [(50, 12), (80, 20), (93, 29), (124, 45), (160, 45), (240, 60)] {
            for n in 2..12 {
                let mut s = Screen::new(&["a", "b"], many(n));
                s.size = (w, h);
                let t = s.show();
                let shown: usize = s.shape().iter().sum();
                assert!(shown > 0, "{w}x{h} {n}\n{t}");
                assert_eq!(t.matches('╭').count(), shown, "{w}x{h} {n}\n{t}");
                assert_eq!(t.matches('╯').count(), shown, "{w}x{h} {n}\n{t}");
                let more = s.wall.lines.len() + t.lines().find_map(|l| l.trim().strip_prefix('+')?.split(' ').next()?.parse().ok()).unwrap_or(0);
                assert_eq!(shown + more, n as usize, "{w}x{h} {n}\n{t}");
                // no window is so small that another one could not be seen for it
                for (r, _) in &s.wall.places {
                    assert!(shown == 1 || r.width >= LEAST.0 && r.height >= LEAST.1, "{w}x{h} {n} {r:?}");
                }
                // the text of each, and its name
                for l in s.wall.places.iter().map(|p| &p.1.1) {
                    assert!(t.contains(&format!("words of {l}")) && t.contains(&format!("Task of {l}")), "{w}x{h} {l}\n{t}");
                }
            }
        }
    }

    #[test]
    fn one_session_has_one_text() {
        let mut s = Screen::new(&["a"], vec![ask(1, "a", "old", 1.0, "9"), ask(2, "a", "x", 90.0, "S")]);
        let t = s.show();
        assert!(!s.wall.is_split() && t.contains("words of old") && t.contains("words of x") && t.contains("Outline"), "{t}");
        // another one begins: after a moment there are two, and its text flows in
        s.talks.push(ask(3, "a", "y", s.now, "S"));
        s.show();
        assert!(!s.wall.is_split());
        s.step(1.1);
        assert_eq!(s.shape(), [1, 1]);
        // it ends, and its window stays for some time
        Arc::make_mut(&mut s.talks[2]).end = Some(s.now + 9.0);
        for _ in 0..12 {
            s.step(1.0);
        }
        assert_eq!(s.shape(), [1, 1]);
        for _ in 0..30 {
            s.step(1.0);
        }
        assert!(!s.wall.is_split());
    }

    #[test]
    fn who_looks_back_is_not_disturbed() {
        let long = |n: u64, who: &str| {
            let mut t = ask(n, "a", who, 90.0, "S");
            Arc::make_mut(&mut t).out[0].1 = (0..200).map(|i| format!("{who}{i}\n\n")).collect();
            t
        };
        let mut s = Screen::new(&["a"], vec![long(1, "x")]);
        s.show();
        s.wall.go(Move::Page(-1), &s.talks.clone());
        s.talks.push(long(2, "y"));
        s.step(2.0);
        assert!(!s.wall.is_split());
        s.wall.go(Move::Bottom, &s.talks.clone());
        s.show();
        assert_eq!(s.shape(), [1, 1]);
        // in a window too: it stays, whatever happens
        s.wall.go(Move::Page(-1), &s.talks.clone());
        s.talks.iter_mut().for_each(|t| Arc::make_mut(t).end = Some(101.0));
        for _ in 0..40 {
            s.step(1.0);
        }
        assert!(s.wall.is_split() && s.step(0.1).contains("looking back"));
        s.wall.go(Move::Bottom, &s.talks.clone());
        s.step(1.0);
        assert!(!s.wall.is_split());
    }

    #[test]
    fn a_resting_server_has_a_line() {
        let mut s = Screen::new(&["a", "b"], vec![ask(1, "a", "x", 1.0, "9"), ask(2, "b", "y", 90.0, "S"), ask(3, "b", "z", 2.0, "9")]);
        let t = s.show();
        assert_eq!(s.shape(), [1]);
        assert!(t.contains("idle") && t.contains("Task of x") && !t.contains("Task of z"), "{t}");
        // one that has just begun is not idle since 1970
        let mut first = Screen::new(&["a", "b"], vec![ask(1, "a", "x", 99.8, "S"), ask(2, "b", "y", 90.0, "S"), ask(3, "b", "z", 99.9, "r")]);
        let t = first.show();
        assert!(!t.contains("idle") && !t.contains("waiting") && first.wall.lanes.len() == 1, "{t}");
        // nobody works: the last text of each
        Arc::make_mut(&mut s.talks[1]).end = Some(91.0);
        for _ in 0..30 {
            s.step(1.0);
        }
        assert_eq!(s.shape(), [1, 1]);
    }

    #[test]
    fn who_waits_gets_a_line_first() {
        let mut s = Screen::new(&["a"], vec![ask(1, "a", "x", 80.0, "S"), ask(2, "a", "y", 81.0, "r"), ask(3, "a", "z", 82.0, "r")]);
        s.servers[0].1 = 2;
        let t = s.show();
        assert_eq!((s.shape().iter().sum::<usize>(), s.wall.lines.len()), (2, 1), "{t}");
        assert!(t.contains("waiting  18s"), "{t}");
    }

    #[test]
    fn windows_are_chosen_and_enlarged() {
        let mut s = Screen::new(&["a", "b"], many(4));
        s.size = (200, 45);
        s.show();
        assert_eq!(s.shape(), [2, 2]);
        let at = |s: &Screen| s.wall.focus.clone().unwrap().1;
        assert_eq!(at(&s), "s0");
        assert!(s.wall.beside(1, 0) && at(&s) == "s1");
        assert!(s.wall.beside(0, 1) && at(&s) == "s3");
        assert!(!s.wall.beside(0, 1) && !s.wall.beside(1, 0) && s.wall.beside(-1, 0) && at(&s) == "s2");
        s.wall.next(-1);
        assert_eq!(at(&s), "s0");
        s.wall.enlarge();
        let t = s.show();
        assert!(s.shape() == [1] && s.wall.lines.len() == 3 && t.contains("Outline"), "{t}");
        s.wall.next(1);
        assert!(s.show().contains("words of s2"));
        s.wall.leave();
        s.show();
        assert_eq!(s.shape(), [2, 2]);
        // the mouse: a title enlarges, a line too
        let r = s.wall.places[3].0;
        assert!(!s.wall.point(r.x + 3, r.y + 3, true) && at(&s) == "s3");
        assert!(s.wall.point(r.x + 3, r.y, true));
        s.show();
        assert_eq!(s.shape(), [1]);
        let (r, k) = s.wall.lines[0].clone();
        assert!(s.wall.point(r.x + 3, r.y, true));
        s.show();
        assert_eq!(s.wall.shown, [[k]]);
        s.wall.key(KeyCode::Char('v'));
        s.show();
        assert!(!s.wall.is_split());
    }
}
