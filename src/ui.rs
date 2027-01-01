//! The screen: a pure function of the last copy of the data and the view state.

use crate::Shared;
use crate::advice::{self, Facts, Level, Tip};
use crate::command::Watcher;
use crate::far::Machine;
use crate::history::{Group, Setup};
use crate::live::{Move, Take, shorten, sign_at};
use crate::logs::{Line as LogLine, Req, Totals};
use crate::runs::{self, Book, Places};
use crate::server::{self, Health, Info, Slot};
use crate::starts::{self, Report, Start};
use crate::system::Proc;
use crate::tap::{End, Kind, Note, Talk};
use crate::tree::{self, Pick, Place, Side};
use crate::wall::{Around, Wall};
use crate::watch::{self, Look, Notice, Watch};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::prelude::*;
use ratatui::widgets::*;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

pub const GEN: Color = Color::Cyan;
pub const PROMPT: Color = Color::Magenta;
pub const DIM: Color = Color::DarkGray;
pub const OK: Color = Color::Green;
pub const WARN: Color = Color::Yellow;
pub const BAD: Color = Color::Red;
const TABS: [&str; 8] = ["Overview", "Requests", "Log", "Config", "Live", "Context", "History", "Runs"];
const CONFIG: usize = 3;
const LIVE: usize = 4;
const CONTEXT: usize = 5;
const PAST: usize = 6;
const RUNS: usize = 7;
/// how long a short message stays
const FLASH: Duration = Duration::from_secs(4);
/// a server that is gone for this many seconds is not just starting again
const GONE: f64 = 8.0;
/// seconds of history in one column of the charts, times the interval
const ZOOM: [usize; 5] = [1, 5, 15, 60, 120];

#[derive(Clone)]
struct ServerView {
    info: Info,
    health: Health,
    in_state: f64,
    props: Value,
    models: Vec<(String, String)>,
    slots: Vec<Slot>,
    slots_note: Option<String>,
    metrics: Option<HashMap<String, f64>>,
    log_source: String,
    log_lines: VecDeque<LogLine>,
    active: Vec<Req>,
    done: VecDeque<Req>,
    totals: Totals,
    warnings: u64,
    errors: u64,
    last_error: Option<LogLine>,
    proc: Option<Proc>,
    gen_hist: VecDeque<f32>,
    prompt_hist: VecDeque<f32>,
    /// the hardware of another machine that it runs on, or why that is not known
    machine: Option<Result<Machine, String>>,
    offloaded: Option<(u64, u64)>,
}

#[derive(Default)]
struct View {
    servers: Vec<ServerView>,
    /// the same servers for the tree
    places: Vec<Place>,
    /// the text of what is chosen in the tree, of all servers, and whether it can be read
    talks: Vec<Arc<Talk>>,
    note: Note,
    /// servers whose text cannot be read while that of others can
    deaf: Vec<String>,
    /// servers whose text goes another way
    mute: Vec<String>,
    /// this machine
    machine: Machine,
    now: f64,
    /// the history, only while its tab is open, and where it is kept
    past: Vec<Group>,
    place: String,
    past_note: Option<String>,
    /// how often servers start
    starts: Option<Report>,
}

/// The starts in the journal, read in the background.
#[derive(Default)]
struct Journal {
    list: Vec<Start>,
    read: Option<Instant>,
    busy: bool,
}

/// A scroll bar as it is on the screen: rows `from..from + vis` of `rows` are shown.
#[derive(Clone, Copy, Debug)]
pub struct Bar {
    pub area: Rect,
    pub from: usize,
    pub vis: usize,
    pub rows: usize,
}

impl Bar {
    /// The cells of the bright part.
    pub fn thumb(&self) -> (usize, usize) {
        let h = self.area.height as usize;
        let len = (h * self.vis / self.rows.max(1)).clamp(1, h.max(1));
        let most = self.rows.saturating_sub(self.vis).max(1);
        let a = (self.from.min(most) * (h - len.min(h)) + most / 2) / most;
        (a, a + len.min(h))
    }

    /// The first row on the screen if the middle of the bright part is put at `y`.
    fn row(&self, y: u16) -> usize {
        let h = self.area.height as usize;
        let (a, b) = self.thumb();
        let len = b - a;
        let at = (y.saturating_sub(self.area.y) as usize).saturating_sub(len / 2).min(h - len);
        let most = self.rows.saturating_sub(self.vis);
        (at * most + (h - len) / 2) / (h - len).max(1)
    }
}

/// What a click does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Click {
    Tab(usize),
    Key(KeyCode),
    /// a row of a list in which one is chosen
    Row(usize),
    /// a request of the chosen run
    Step(u64),
    Server(usize),
}

/// rows for one step of the wheel, and columns to the side
const WHEEL: isize = 3;
const SIDE: isize = 8;
/// stands for Ctrl-w as the first key of a pair
const WINDOW: char = '\x17';

pub struct App {
    view: View,
    /// what the commands print that the answers asked for
    commands: Arc<Watcher>,
    selected: Option<String>,
    tab: usize,
    /// on the last tabs, from Context on, this is the chosen row
    scroll: [usize; 8],
    /// the request that is chosen on the Context tab, None for the newest one
    chosen: Option<u64>,
    /// all requests, put together to runs; the chosen run and request, None for the newest
    book: Book,
    run: Option<u64>,
    step: Option<u64>,
    places: Places,
    /// this machine is looked at, not only servers given by URL
    pub local: bool,
    journal: Arc<Mutex<Journal>>,
    /// starts of servers that do not write to the journal
    seen: HashMap<String, Vec<Start>>,
    /// a short message, and whether it is good news
    flash: Option<(String, bool, Instant)>,
    watch: Watch,
    /// requests that go round in circles: (server, request), and how
    loops: HashMap<(String, u64), String>,
    /// the terminal has the focus. None if it does not tell
    pub focus: Option<bool>,
    /// lines of the list on the screen, from the last drawing
    page: usize,
    /// first key of a pair such as `gg`
    first: Option<char>,
    /// columns of the log that are scrolled off at the left, and the most that make sense
    side: usize,
    side_most: usize,
    /// the mouse is ours, not the terminal's
    pub mouse: bool,
    /// from the last drawing: places to click, and the scroll bar
    clicks: Vec<(Rect, Click)>,
    bar: Option<Bar>,
    /// the sign for the columns
    sign: Rect,
    dragging: bool,
    /// the text itself is being pulled, from here
    pulled: Option<(u16, u16)>,
    feed: Wall,
    /// the tree of the tabs about requests, and that of the history
    sides: [Side; 2],
    tree_on: bool,
    /// the keys move in the tree
    in_tree: bool,
    /// requests with text, also those that the tree leaves out
    all_talks: usize,
    zoom: usize,
    interval: f64,
    paused: bool,
    /// the keys are on the screen, from this line on
    help: Option<usize>,
    problems_only: bool,
    search: String,
    typing: bool,
    /// the terminal shows real pictures
    sharp: bool,
    /// size of a character in pixels
    cell: Option<(u16, u16)>,
}

impl App {
    pub fn set_sharp(&mut self, sharp: bool) {
        self.sharp = sharp;
    }

    /// Where the pictures belong, after a drawing.
    pub fn pictures(&mut self) -> Vec<crate::sharp::Spot> {
        self.feed.spots()
    }

    /// Notices are sent for answers that took `notify` seconds. None: no notices at all.
    pub fn new(tab: usize, interval: f64, notify: Option<f64>) -> Self {
        App {
            view: View::default(),
            selected: None,
            tab,
            scroll: [0; 8],
            chosen: None,
            book: Book::default(),
            run: None,
            step: None,
            places: Places::default(),
            local: false,
            journal: Arc::default(),
            seen: HashMap::new(),
            flash: None,
            watch: Watch::new(notify.is_some(), notify.unwrap_or(60.0), crate::now()),
            loops: HashMap::new(),
            focus: None,
            page: 15,
            first: None,
            side: 0,
            side_most: 0,
            mouse: true,
            clicks: vec![],
            bar: None,
            sign: Rect::ZERO,
            dragging: false,
            pulled: None,
            feed: Wall::default(),
            sides: [Side::default(), Side::folded()],
            tree_on: true,
            in_tree: false,
            all_talks: 0,
            commands: Default::default(),
            zoom: 0,
            interval,
            paused: false,
            help: None,
            problems_only: false,
            search: String::new(),
            typing: false,
            sharp: false,
            cell: None,
        }
    }

    /// Looks at all servers, also while the screen is held still. Returns what is worth a notice.
    pub fn watch(&mut self, shared: &Mutex<Shared>) -> Vec<Notice> {
        let sh = shared.lock().unwrap();
        let servers = sh.servers.clone();
        let vram = sh.gpus.iter().filter(|g| g.mem_total > 0).map(|g| g.mem_total.saturating_sub(g.mem_used)).min();
        let sys = sh.sys.clone();
        drop(sh);
        let mut looks = vec![];
        let mut calls = vec![];
        let mut loops = HashMap::new();
        for s in &servers {
            let l = s.live.lock().unwrap();
            let place = s.info.far.as_ref().map_or(String::new(), |f| format!(" on {}", f.name));
            let mut k = Look { key: s.info.key.clone(), model: model_name(&s.info, &l.props) + &place, ..Default::default() };
            let gone = l.since.is_some_and(|t| t.elapsed().as_secs_f64() > GONE);
            match &l.health {
                // somebody stopped it, or a service that does so when it is idle
                Health::Stopped if l.log.lines.iter().rev().take(20).any(|x| x.text.contains("cleaning up before exit")) => {}
                Health::Stopped => k.down = gone.then(|| "its process ended without a word".into()),
                Health::Unreachable(_) => k.down = gone.then(|| "it does not answer".into()),
                Health::Connecting => {}
                _ => k.up = true,
            }
            let logged = l.log.done.iter().rev().take(20).filter(|r| !r.cancelled);
            let mut done: Vec<_> = logged
                .filter_map(|r| {
                    let what = format!(", {} tokens at {} t/s", count(r.gen_tok), r.gen_tps().map_or("–".into(), speed));
                    Some(watch::Done { id: format!("{} {}", k.key, r.task), end: r.end?, took: r.end? - r.start, what })
                })
                .collect();
            drop(l);
            let t = s.tap.lock().unwrap();
            if t.note == Note::On || !t.talks.is_empty() {
                // this tells an answer from a step on the way to it
                let last = |t: &Talk| t.state == End::Done && t.out.last().is_some_and(|o| o.0 == Kind::Answer);
                let of = |t: &Arc<Talk>| {
                    let what = t.usage.as_ref().map_or(String::new(), |u| format!(", {} tokens", count(u.wrote)));
                    Some(watch::Done { id: format!("{} {:.3}", t.id, t.start), end: t.end?, took: t.end? - t.start, what })
                };
                done = t.talks.iter().filter(|t| last(t)).filter_map(of).collect();
            }
            calls.extend(crate::command::calls(number_of(&s.info.place()), t.talks.iter()));
            for (id, how) in watch::loops(&Vec::from_iter(t.talks.iter().cloned())) {
                let start = t.talks.iter().find(|t| t.id == id).map_or(0.0, |t| t.start);
                k.loops.push((format!("{id} {start:.3}"), how.clone()));
                loops.insert((k.key.clone(), id), how);
            }
            k.done = done;
            looks.push(k);
        }
        self.loops = loops;
        self.commands.ask(calls);
        // the memory of a machine without a model on it is not our business
        let mut memory = vec![];
        if servers.iter().zip(&looks).any(|(s, k)| k.up && s.info.pid.is_some()) {
            memory.extend(vram.map(|v| ("VRAM", v, 150 << 20)));
            if sys.mem_total > 0 {
                memory.push(("RAM", sys.mem_avail, sys.mem_total / 25));
            }
        }
        self.watch.check(&looks, &memory, self.focus == Some(true))
    }

    fn say(&mut self, r: Result<String, String>) {
        let good = r.is_ok();
        self.flash = Some((r.unwrap_or_else(|e| e), good, Instant::now()));
    }

    pub fn update(&mut self, shared: &Mutex<Shared>) {
        let size = ratatui::crossterm::terminal::window_size().ok();
        self.cell =
            size.filter(|s| s.width >= s.columns && s.height >= s.rows && s.columns > 0 && s.rows > 0).map(|s| (s.width / s.columns, s.height / s.rows));
        if self.paused {
            return;
        }
        let mut sh = shared.lock().unwrap();
        // a server that just started is the interesting one, unless the selected one still runs
        let newest = sh.newest.take();
        let running = sh.servers.iter().any(|s| Some(&s.info.key) == self.selected.as_ref() && !s.is_stopped());
        if !running && newest.is_some() {
            self.selected = newest;
        }
        let servers = sh.servers.clone();
        let machine = Machine { gpus: sh.gpus.clone(), gpu_error: sh.gpu_error.clone(), gpu_hist: sh.gpu_hist.clone(), sys: sh.sys.clone() };
        let was = self.index().map(|i| self.view.servers[i].info.place());
        if self.tab == PAST {
            let mut t = sh.history.tree();
            t.name_all(self.book.tree(crate::now()).titles());
            let places = sh.history.places().into_iter().map(|p| {
                let known = self.view.places.iter().find(|x| x.id == p).map(|x| x.name.clone());
                Place { name: known.unwrap_or_else(|| name_of_place(&p)), id: p, about: String::new(), state: (String::new(), DIM) }
            });
            self.sides[1].set(t.with(places.collect()));
        }
        let side = &self.sides[1];
        let past = match self.tab {
            PAST => sh.history.groups(&side.tree, &side.pick),
            CONFIG => sh.history.groups(&side.tree, &Pick::All),
            _ => std::mem::take(&mut self.view.past),
        };
        let (place, past_note) = (sh.history.place(), sh.history.note.clone());
        drop(sh);
        let now = crate::now();
        let mut views: Vec<ServerView> = servers
            .iter()
            .map(|s| {
                let l = s.live.lock().unwrap();
                let place = s.info.place();
                let reqs: Vec<&Req> = l.log.done.iter().chain(l.log.active.values()).collect();
                let t = s.tap.lock().unwrap();
                self.book.update(&s.info.key, &place, t.talks.iter(), &reqs, t.note == Note::On, now);
                drop(t);
                if l.health == Health::Stopped {
                    self.book.stopped(&place, now);
                }
                if s.info.far.is_none() && !l.log_source.starts_with("journal") && !l.log.starts.starts.is_empty() {
                    let pid = s.info.pid.unwrap_or(0);
                    let own = l.log.starts.starts.iter().map(|x| Start { pid, ..x.clone() }).collect();
                    self.seen.insert(s.info.key.clone(), own);
                }
                ServerView {
                    info: s.info.clone(),
                    health: l.health.clone(),
                    in_state: l.since.map_or(0.0, |t| t.elapsed().as_secs_f64()),
                    props: l.props.clone(),
                    models: l.models.clone(),
                    slots: l.slots.clone(),
                    slots_note: l.slots_note.clone(),
                    metrics: l.metrics.clone(),
                    log_source: l.log_source.clone(),
                    log_lines: l.log.lines.clone(),
                    active: l.log.active.values().cloned().collect(),
                    done: l.log.done.clone(),
                    totals: l.log.totals.clone(),
                    warnings: l.log.warnings,
                    errors: l.log.errors,
                    last_error: l.log.last_error.clone(),
                    proc: l.proc.clone(),
                    gen_hist: l.gen_hist.clone(),
                    prompt_hist: l.prompt_hist.clone(),
                    machine: s.info.far.as_ref().map(|f| f.machine()),
                    offloaded: l.log.offloaded,
                }
            })
            .collect();
        let starts = self.starts(now);
        // this machine first, whatever starts again
        views.sort_by_key(|s| s.info.pid.is_none());
        let places = places(&views, &machine);
        let (talks, note) = (std::mem::take(&mut self.view.talks), self.view.note.clone());
        let (deaf, mute) = (std::mem::take(&mut self.view.deaf), std::mem::take(&mut self.view.mute));
        self.view = View { servers: views, places, talks, note, deaf, mute, machine, now, past, place, past_note, starts };
        if self.index().is_none() {
            // the same one after a new start, or any
            let same = was.and_then(|p| self.view.servers.iter().find(|s| s.info.place() == p));
            self.selected = same.or(self.view.servers.first()).map(|s| s.info.key.clone());
        }
        let senders = self.book.senders();
        if !senders.is_empty() {
            shared.lock().unwrap().history.tell(senders);
        }
        self.look_again();
    }

    /// Makes the tree of all servers, and applies what is chosen in it.
    fn look_again(&mut self) {
        let side = &mut self.sides[0];
        if side.set(self.book.tree(self.view.now).with(self.view.places.clone())) {
            self.feed.restart();
        }
        self.book.show(&side.tree, &side.pick);
        self.feed.only = (side.pick != Pick::All).then(|| side.tree.name(&side.pick, self.view.now));
        // the other tabs go along with the tree
        if let Some(p) = side.pick.server()
            && let Some(s) = self.view.servers.iter().find(|s| s.info.place() == p)
        {
            self.selected = Some(s.info.key.clone());
        }
    }

    /// All servers together are on the screen.
    fn whole(&self) -> bool {
        self.view.servers.len() > 1 && [LIVE, CONTEXT, RUNS].contains(&self.tab) && self.sides[0].pick == Pick::All
    }

    /// The names of the servers, by place, if there are several.
    fn names(&self) -> HashMap<String, String> {
        let p = &self.view.places;
        p.iter().filter(|_| p.len() > 1).map(|p| (p.id.clone(), p.name.clone())).collect()
    }

    /// The next server, or the one before. Where the tree is, all of them together come before the first.
    fn switch(&mut self, right: bool, shared: &Mutex<Shared>) {
        let n = self.view.servers.len();
        let Some(i) = self.index().filter(|_| n > 1) else { return };
        let all = [LIVE, CONTEXT, RUNS].contains(&self.tab);
        let (count, at) = if all { (n + 1, if self.whole() { 0 } else { i + 1 }) } else { (n, i) };
        let to = if right { (at + 1) % count } else { (at + count - 1) % count };
        match if all { to.checked_sub(1) } else { Some(to) } {
            None => self.show_server(None, shared),
            Some(j) => self.show_server(Some(j), shared),
        }
    }

    fn show_server(&mut self, i: Option<usize>, shared: &Mutex<Shared>) {
        // the tree stays as it is if it shows everything and is not on the screen
        let tree = [LIVE, CONTEXT, RUNS].contains(&self.tab);
        if let Some(i) = i {
            self.selected = Some(self.view.servers[i].info.key.clone());
        }
        if tree || self.sides[0].pick != Pick::All {
            self.sides[0].pick = i.map_or(Pick::All, |i| Pick::Server(self.view.servers[i].info.place()));
        }
        let past = self.scroll[PAST];
        self.scroll = [0; 8];
        (self.scroll[PAST], self.chosen, self.run, self.step) = (past, None, None, None);
        self.feed.restart();
        self.look_again();
        self.take_talks(shared);
    }

    /// The number of the tree beside this tab.
    fn side(&self) -> Option<usize> {
        match self.tab {
            LIVE | CONTEXT | RUNS => self.index().map(|_| 0),
            PAST => Some(1),
            _ => None,
        }
    }

    /// Does something with the tree, and shows what is chosen after it.
    fn in_side(&mut self, shared: &Mutex<Shared>, act: impl FnOnce(&mut Side, f64)) {
        let Some(n) = self.side() else { return };
        let (side, now) = (&mut self.sides[n], self.view.now);
        let was = side.pick.clone();
        act(side, now);
        if side.pick == was {
            return;
        }
        if n == 1 {
            self.view.past = shared.lock().unwrap().history.groups(&side.tree, &side.pick);
            self.scroll[PAST] = 0;
            return;
        }
        (self.chosen, self.run, self.step) = (None, None, None);
        (self.scroll[CONTEXT], self.scroll[RUNS]) = (0, 0);
        self.feed.restart();
        self.look_again();
        // also while the screen is held still
        self.take_talks(shared);
        if self.paused && self.tab == LIVE {
            self.advance(HashMap::new());
        }
    }

    /// Moves the text on that is shown on the Live tab.
    fn advance(&mut self, parts: HashMap<u64, f64>) {
        let v = &self.view;
        let busy = |s: &ServerView| s.slots.iter().filter(|s| s.busy).count();
        let servers = v.servers.iter().map(|s| (s.info.place(), busy(s))).collect();
        let x = Around { tree: &self.sides[0].tree, servers, parts, now: v.now };
        self.feed.advance(&v.talks, &x, Instant::now());
    }

    /// All of a server is chosen, or everything. Without text there was no request yet.
    fn whole_server(&self) -> bool {
        self.sides.first().is_none_or(|s| matches!(s.pick, Pick::All | Pick::Server(_)))
    }

    /// The text of what is chosen in the tree. Returns how far the prompts are read, where that is clear.
    fn take_talks(&mut self, shared: &Mutex<Shared>) -> HashMap<u64, f64> {
        let servers = shared.lock().unwrap().servers.clone();
        if self.index().is_none() || servers.is_empty() {
            return HashMap::new();
        }
        let side = &self.sides[0];
        let (mut talks, mut notes) = (vec![], vec![]);
        for s in &servers {
            let t = s.tap.lock().unwrap();
            talks.extend(t.talks.iter().cloned());
            let place = s.info.place();
            if side.pick.server().is_none_or(|p| p == place) {
                notes.push((place, t.note.clone()));
            }
        }
        talks.sort_by(|a, b| a.start.total_cmp(&b.start));
        self.all_talks = talks.len();
        // it must be clear which request of the log it is
        let mut parts = HashMap::new();
        for s in &self.view.servers {
            let place = s.info.place();
            let mut reading = talks.iter().filter(|t| t.end.is_none() && t.first.is_none() && t.who.place == place);
            if let (Some(t), None, Some(p)) = (reading.next(), reading.next(), read_part(s)) {
                parts.insert(t.id, p);
            }
        }
        talks.retain(|t| side.tree.covers(&side.pick, &t.who));
        let v = &mut self.view;
        v.talks = talks;
        let on = notes.iter().any(|n| n.1 == Note::On);
        let why = |n: &Note| match n {
            Note::NeedsGrant(_) => Some("the helper needs its permission".to_string()),
            Note::Off(t) => Some(t.clone()),
            _ => None,
        };
        let name = |p: &str| v.places.iter().find(|x| x.id == p).map_or(p.to_string(), |x| x.name.clone());
        v.deaf = notes.iter().filter(|_| on).filter_map(|(p, n)| Some(format!("{}: its text cannot be read. {}", name(p), why(n)?))).collect();
        v.mute = notes.iter().filter(|n| n.1 == Note::Elsewhere).map(|n| n.0.clone()).collect();
        let first = |f: fn(&Note) -> bool| notes.iter().find(|n| f(&n.1));
        let note = first(|n| *n == Note::On).or(first(|n| matches!(n, Note::NeedsGrant(_)))).or(notes.first());
        v.note = note.map(|n| n.1.clone()).unwrap_or_default();
        parts
    }

    fn tree_key(&mut self, code: KeyCode, ctrl: bool, shared: &Mutex<Shared>) -> bool {
        use tree::Step::*;
        let step = match code {
            // a pair: gg here, gt and gT as everywhere
            KeyCode::Char('g') if self.first == Some('g') => {
                self.first = None;
                First
            }
            _ if self.first.is_some() => return false,
            KeyCode::Char('d') if ctrl => By(10),
            KeyCode::Char('u') if ctrl => By(-10),
            _ if ctrl => return false,
            KeyCode::Char('j') | KeyCode::Down => By(1),
            KeyCode::Char('k') | KeyCode::Up => By(-1),
            KeyCode::PageDown => By(10),
            KeyCode::PageUp => By(-10),
            KeyCode::Char('h') | KeyCode::Left => Out,
            KeyCode::Char('l') | KeyCode::Right => In,
            KeyCode::Home => First,
            KeyCode::Char('G') | KeyCode::End => Last,
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char('t') => {
                self.in_tree = false;
                return true;
            }
            _ => return false,
        };
        self.in_side(shared, |s, now| s.go(step, now));
        true
    }

    /// Reads the journal once, and again while the numbers are on the screen.
    fn starts(&self, now: f64) -> Option<Report> {
        let mut j = self.journal.lock().unwrap();
        let old = j.read.is_none_or(|t| [PAST, CONFIG].contains(&self.tab) && t.elapsed() > Duration::from_secs(60));
        if self.local && old && !j.busy {
            j.busy = true;
            let j = self.journal.clone();
            std::thread::spawn(move || {
                let r = starts::read();
                let mut j = j.lock().unwrap();
                (j.busy, j.read) = (false, Some(Instant::now()));
                j.list = r.unwrap_or_default();
            });
        }
        starts::report(&starts::merge(&j.list, self.seen.values().flatten()), now)
    }

    /// Another request of the chosen run, `n` further.
    fn go_step(&mut self, n: isize) {
        let runs = self.book.runs();
        let Some(r) = runs.get(self.scroll[RUNS]) else { return };
        let i = runs::chosen_step(r, self.step).0.saturating_add_signed(n).min(r.steps.len() - 1);
        // a run that goes on is followed at its end
        let step = (i + 1 < r.steps.len() || !r.running()).then(|| r.steps[i].id);
        self.step = step;
    }

    /// The chosen request with its text.
    fn show_step(&mut self) {
        let talk = self.book.runs().get(self.scroll[RUNS]).and_then(|r| runs::chosen_step(r, self.step).1.talk);
        match talk {
            Some(id) if self.view.talks.iter().any(|t| t.id == id) => {
                self.tab = LIVE;
                self.feed.show(id);
            }
            _ => self.say(Err("The text of this request is not there (any more)".into())),
        }
    }

    pub fn tab(&self) -> usize {
        self.tab
    }

    pub fn is_live(&self) -> bool {
        self.tab == LIVE && !self.paused
    }

    /// Only the text, and only while it is on the screen: this runs often.
    pub fn update_live(&mut self, shared: &Mutex<Shared>) {
        let shown = [LIVE, CONTEXT, RUNS].contains(&self.tab) && !self.paused;
        if self.index().is_none() || !shown {
            return;
        }
        let parts = self.take_talks(shared);
        self.view.now = crate::now();
        let v = &self.view;
        // no two requests have the same number, whatever server they are for
        self.feed.runs = Arc::new(v.servers.iter().flat_map(|s| self.commands.runs(number_of(&s.info.place()))).collect());
        self.feed.loops = Arc::new(self.loops.iter().map(|l| (l.0.1, l.1.clone())).collect());
        self.feed.names = Arc::new(self.names());
        if self.tab == LIVE {
            self.advance(parts);
        } else if self.tab == RUNS {
            let n = self.run.and_then(|id| self.book.runs().iter().position(|r| r.id == id));
            self.scroll[RUNS] = n.unwrap_or(0);
        } else if let Some(n) = self.chosen.and_then(|id| v.talks.iter().rev().position(|t| t.id == id)) {
            // new requests come before it
            self.scroll[CONTEXT] = n;
        }
    }

    fn index(&self) -> Option<usize> {
        self.view.servers.iter().position(|s| Some(&s.info.key) == self.selected.as_ref())
    }

    /// Returns true to quit.
    pub fn key(&mut self, k: KeyEvent, shared: &Mutex<Shared>) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            return true;
        }
        if self.typing {
            let search = if self.tab == LIVE { &mut self.feed.search } else { &mut self.search };
            match k.code {
                KeyCode::Enter => {
                    self.typing = false;
                    self.go(Move::Match(1));
                }
                KeyCode::Esc => {
                    self.typing = false;
                    search.clear();
                }
                KeyCode::Backspace => {
                    search.pop();
                }
                KeyCode::Char(c) if !ctrl => search.push(c),
                _ => {}
            }
            return false;
        }
        if let Some(n) = &mut self.help {
            // a small window does not show all of them at once
            match k.code {
                KeyCode::Char('j') | KeyCode::Down => *n += 1,
                KeyCode::Char('k') | KeyCode::Up => *n = n.saturating_sub(1),
                KeyCode::PageDown | KeyCode::Char('f' | 'd') if ctrl || k.code == KeyCode::PageDown => *n += 10,
                KeyCode::PageUp | KeyCode::Char('b' | 'u') if ctrl || k.code == KeyCode::PageUp => *n = n.saturating_sub(10),
                _ => {
                    self.help = None;
                    return k.code == KeyCode::Char('q');
                }
            }
            return false;
        }
        if self.tab == LIVE && ctrl && k.code == KeyCode::Char('w') {
            self.first = Some(WINDOW);
            return false;
        }
        if self.tab == LIVE && self.first == Some(WINDOW) {
            self.first = None;
            self.window_key(k.code);
            return false;
        }
        if self.in_tree && self.side().is_some() && self.tree_key(k.code, ctrl, shared) {
            return false;
        }
        let first = self.first.take();
        if first.is_some() && k.code == KeyCode::Esc {
            return false;
        }
        if k.modifiers.contains(KeyModifiers::SHIFT) && matches!(k.code, KeyCode::Left | KeyCode::Right) {
            self.go(Move::Side(if k.code == KeyCode::Left { -SIDE } else { SIDE }));
            return false;
        }
        if let Some(m) = motion(first, k.code, ctrl) {
            self.go(m);
            return false;
        }
        let tabs = TABS.len();
        match (first, k.code) {
            // other keys with Ctrl mean nothing here
            _ if ctrl => return false,
            (Some('g'), KeyCode::Char('t')) => self.tab = (self.tab + 1) % tabs,
            (Some('g'), KeyCode::Char('T')) => self.tab = (self.tab + tabs - 1) % tabs,
            (_, KeyCode::Char('t')) if self.side().is_some() => (self.tree_on, self.in_tree) = (true, true),
            (_, KeyCode::Char('T')) if self.side().is_some() => (self.tree_on, self.in_tree) = (!self.tree_on, false),
            (_, KeyCode::Char(c @ ('g' | '[' | ']'))) => self.first = Some(c),
            (_, KeyCode::Char('c')) if self.tab == LIVE => self.copy(Take::Code),
            (_, KeyCode::Char('y')) if self.tab == LIVE => self.copy(Take::Part),
            (_, KeyCode::Char('S')) if self.tab == LIVE || self.tab == CONTEXT => self.save(),
            (_, KeyCode::Enter) if self.tab == RUNS => self.show_step(),
            _ if self.tab == LIVE && self.feed.key(k.code) => {}
            (_, code) => return self.command(code, shared),
        }
        false
    }

    /// The second key after Ctrl-w, as in vim. The tree is at the left of the windows.
    fn window_key(&mut self, k: KeyCode) {
        let (x, y) = match k {
            KeyCode::Char('h') | KeyCode::Left => (-1, 0),
            KeyCode::Char('l') | KeyCode::Right => (1, 0),
            KeyCode::Char('k') | KeyCode::Up => (0, -1),
            KeyCode::Char('j') | KeyCode::Down => (0, 1),
            KeyCode::Char('w') => return self.feed.next(1),
            KeyCode::Char('W' | 'p') => return self.feed.next(-1),
            KeyCode::Char('o' | '_' | '|' | '=') => return self.feed.enlarge(),
            _ => return,
        };
        if self.in_tree {
            self.in_tree = x != 1;
        } else if !self.feed.beside(x, y) && x == -1 && self.side().is_some() {
            (self.tree_on, self.in_tree) = (true, true);
        }
    }

    fn talks(&self) -> &[Arc<Talk>] {
        &self.view.talks
    }

    fn copy(&mut self, what: Take) {
        let r = match self.feed.take(what, self.talks()) {
            Some((text, name)) => crate::save::copy(&text)
                .map(|sure| if sure { format!("Copied {name}") } else { format!("Gave {name} to the terminal to copy, not every terminal can") })
                .map_err(|e| format!("not copied: {e}")),
            None => Err(if what == Take::Code { "There is no code here to copy" } else { "There is nothing here to copy" }.into()),
        };
        self.say(r);
    }

    /// The conversation on the screen as a file.
    fn save(&mut self) {
        let t = if self.tab == LIVE { self.feed.talk(self.talks()) } else { self.talks().iter().rev().nth(self.scroll[CONTEXT]) };
        let server = t.and_then(|t| self.view.servers.iter().find(|s| s.info.place() == t.who.place));
        let r = match (t, server) {
            (Some(t), Some(s)) => {
                let model = model_name(&s.info, &s.props);
                crate::save::write(&crate::save::markdown(t, &model), &model, t.start)
                    .map(|p| format!("Saved to {}", crate::save::short(&p)))
                    .map_err(|e| format!("not saved: {e}"))
            }
            _ => Err("There is no conversation to save yet".into()),
        };
        self.say(r);
    }

    /// Returns true to quit.
    pub fn mouse(&mut self, m: MouseEvent, shared: &Mutex<Shared>) -> bool {
        // some terminals keep the wheel with Shift or Ctrl for themselves, so the lower border does it too
        // one after the other where a row is chosen
        let step = if self.tab >= CONTEXT { 1 } else { WHEEL };
        if let Some(n) = self.side().filter(|&n| self.help.is_none() && self.sides[n].contains(m.column, m.row)) {
            match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    (self.typing, self.dragging, self.pulled) = (false, false, None);
                    self.in_side(shared, |s, now| s.click(m.column, m.row, now));
                }
                MouseEventKind::ScrollUp => self.sides[n].wheel(-WHEEL),
                MouseEventKind::ScrollDown => self.sides[n].wheel(WHEEL),
                MouseEventKind::Drag(_) if self.dragging => self.drag(m.row),
                MouseEventKind::Up(_) => (self.dragging, self.pulled) = (false, None),
                _ => {}
            }
            return false;
        }
        let wheel = matches!(m.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown | MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight);
        let down = matches!(m.kind, MouseEventKind::Down(_));
        // the window under the mouse is the one that it means
        if self.tab == LIVE && self.help.is_none() && (wheel || down) {
            let done = self.feed.point(m.column, m.row, m.kind == MouseEventKind::Down(MouseButton::Left));
            (self.bar, self.sign) = (self.feed.bar(), self.feed.sign());
            if down {
                self.in_tree = false;
            }
            if done {
                (self.typing, self.dragging, self.pulled) = (false, false, None);
                return false;
            }
        }
        let sideways = !m.modifiers.is_empty() || !self.sign.is_empty() && m.row == self.sign.y;
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => return self.click(m.column, m.row, shared),
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => self.drag(m.row),
            // a list in which one is chosen is not pulled
            MouseEventKind::Drag(MouseButton::Left) if self.tab >= CONTEXT => {}
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((x, y)) = self.pulled.replace((m.column, m.row)) {
                    let by = |from: u16, to: u16| from as isize - to as isize;
                    if x != m.column {
                        self.go(Move::Side(by(x, m.column)));
                    }
                    if y != m.row {
                        self.go(Move::Line(by(y, m.row)));
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) if self.tab == LIVE && self.help.is_none() => self.copy(Take::At(m.column, m.row)),
            MouseEventKind::Up(_) => (self.dragging, self.pulled) = (false, None),
            // the help lies on top of what would move
            _ if self.help.is_some() => {
                let n = self.help.as_mut().unwrap();
                match m.kind {
                    MouseEventKind::ScrollUp => *n = n.saturating_sub(WHEEL as usize),
                    MouseEventKind::ScrollDown => *n += WHEEL as usize,
                    _ => {}
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if self.tab == RUNS && self.places.lower.contains((m.column, m.row).into()) => {
                self.go_step(if m.kind == MouseEventKind::ScrollUp { -1 } else { 1 })
            }
            MouseEventKind::ScrollUp => self.go(if sideways { Move::Side(-SIDE) } else { Move::Line(-step) }),
            MouseEventKind::ScrollDown => self.go(if sideways { Move::Side(SIDE) } else { Move::Line(step) }),
            MouseEventKind::ScrollLeft => self.go(Move::Side(-SIDE)),
            MouseEventKind::ScrollRight => self.go(Move::Side(SIDE)),
            _ => {}
        }
        false
    }

    fn click(&mut self, x: u16, y: u16, shared: &Mutex<Shared>) -> bool {
        (self.dragging, self.pulled) = (false, None);
        if self.help.take().is_some() {
            return false;
        }
        // it goes on with what was typed
        self.typing = false;
        let at = (x, y).into();
        if self.bar.is_some_and(|b| b.area.contains(at)) {
            self.dragging = true;
            self.drag(y);
        } else if self.sign.contains(at) {
            self.go(Move::Side(if x < self.sign.x + self.sign.width / 2 { -SIDE } else { SIDE }));
        } else if let Some(row) = self.feed.link(x, y).filter(|_| self.tab == LIVE) {
            self.feed.show_row(row);
        } else if let Some(c) = self.clicks.iter().find(|c| c.0.contains(at)).map(|c| c.1) {
            match c {
                Click::Tab(t) => self.tab = t,
                Click::Row(n) => self.choose(n),
                // the second click opens it
                Click::Step(id) if self.step == Some(id) => self.show_step(),
                Click::Step(id) => self.step = Some(id),
                Click::Server(i) => self.show_server(Some(i), shared),
                Click::Key(k) => return self.key(k.into(), shared),
            }
        } else {
            self.pulled = Some((x, y));
        }
        false
    }

    fn drag(&mut self, y: u16) {
        let Some(b) = self.bar else { return };
        let row = b.row(y);
        // the end of the text is followed again
        let end = row + b.vis >= b.rows;
        match self.tab {
            LIVE if end => self.go(Move::Bottom),
            LIVE => self.feed.show_row(row),
            // the row in the middle, as the chosen one is kept there
            t if t >= CONTEXT => self.choose(if row == 0 {
                0
            } else if end {
                b.rows
            } else {
                row + b.vis / 2
            }),
            t => self.scroll[t] = row,
        }
    }

    fn go(&mut self, m: Move) {
        if self.tab == LIVE {
            if self.index().is_some() {
                self.feed.go(m, &self.view.talks);
            }
            return;
        }
        if let Move::Side(n) = m {
            self.side = self.side.min(self.side_most).saturating_add_signed(n).min(self.side_most);
            return;
        }
        if let (Move::Part(n), RUNS) = (m, self.tab) {
            return self.go_step(n);
        }
        let page = self.page as isize;
        let tab = self.tab;
        let s = &mut self.scroll[self.tab];
        *s = match m {
            Move::Line(n) => s.saturating_add_signed(n),
            Move::Half(n) => s.saturating_add_signed(n * (page / 2).max(1)),
            Move::Page(n) => s.saturating_add_signed(n * (page - 2).max(1)),
            Move::Top => 0,
            Move::Bottom => usize::MAX / 2,
            Move::Part(_) | Move::Request(_) | Move::Match(_) | Move::Side(_) => return,
        };
        if tab >= CONTEXT {
            self.choose(self.scroll[tab]);
        }
    }

    /// Row `n` of the list on this tab.
    fn choose(&mut self, n: usize) {
        let runs: Vec<u64> = if self.tab == RUNS { self.book.runs().iter().map(|r| r.id).collect() } else { vec![] };
        let rows = match self.tab {
            PAST => self.view.past.len(),
            RUNS => runs.len(),
            _ => self.talks().len(),
        };
        let n = n.min(rows.saturating_sub(1));
        self.scroll[self.tab] = n;
        if self.tab == RUNS {
            let run = runs.get(n).copied().filter(|_| n > 0);
            if run != self.run {
                (self.run, self.step) = (run, None);
            }
        }
        if self.tab == CONTEXT {
            self.chosen = self.talks().iter().rev().nth(n).filter(|_| n > 0).map(|t| t.id);
        }
    }

    fn command(&mut self, code: KeyCode, shared: &Mutex<Shared>) -> bool {
        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc if self.tab == LIVE => self.feed.leave(),
            KeyCode::Esc => {
                self.search.clear();
                self.problems_only = false;
            }
            KeyCode::Char('?') => self.help = Some(0),
            KeyCode::Char(c @ '1'..='8') => self.tab = c as usize - '1' as usize,
            KeyCode::Tab => self.tab = (self.tab + 1) % TABS.len(),
            KeyCode::BackTab => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
            KeyCode::Char(' ' | 'p') => self.paused = !self.paused,
            KeyCode::Char('m') => self.mouse = !self.mouse,
            KeyCode::Char('a') => {
                self.watch.on = !self.watch.on;
                self.say(Ok(format!("Notifications are {}", if self.watch.on { "on" } else { "off" })));
            }
            KeyCode::Char('z') => self.zoom = (self.zoom + 1) % ZOOM.len(),
            KeyCode::Char('e') => {
                self.problems_only = !self.problems_only;
                self.tab = 2;
                self.scroll[2] = 0;
            }
            KeyCode::Char('/') => {
                if self.tab != LIVE {
                    self.tab = 2;
                    self.scroll[2] = 0;
                }
                self.feed.stop_search();
                self.typing = true;
            }
            KeyCode::Char('r') => {
                let sh = shared.lock().unwrap();
                sh.servers.iter().for_each(|s| s.refresh.store(true, Relaxed));
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') => {
                self.switch(matches!(code, KeyCode::Right | KeyCode::Char('l')), shared);
            }
            _ => {}
        }
        false
    }
}

/// The keys that move through a text, those of vim and the usual ones. `first` is the key before, of a pair.
fn motion(first: Option<char>, code: KeyCode, ctrl: bool) -> Option<Move> {
    let c = match code {
        KeyCode::Up => return Some(Move::Line(-1)),
        KeyCode::Down => return Some(Move::Line(1)),
        KeyCode::PageUp => return Some(Move::Page(-1)),
        KeyCode::PageDown => return Some(Move::Page(1)),
        KeyCode::Home => return Some(Move::Top),
        KeyCode::End => return Some(Move::Bottom),
        KeyCode::Char(c) => c,
        _ => return None,
    };
    Some(match (first, ctrl, c) {
        (_, true, 'e') => Move::Line(1),
        (_, true, 'y') => Move::Line(-1),
        (_, true, 'd') => Move::Half(1),
        (_, true, 'u') => Move::Half(-1),
        (_, true, 'f') => Move::Page(1),
        (_, true, 'b') => Move::Page(-1),
        (_, true, _) => return None,
        (Some('g'), _, 'g') => Move::Top,
        (Some('['), _, '[') => Move::Request(-1),
        (Some(']'), _, ']') => Move::Request(1),
        (_, _, 'H') => Move::Side(-SIDE),
        (_, _, 'L') => Move::Side(SIDE),
        (_, _, '0') => Move::Side(isize::MIN),
        (_, _, '$') => Move::Side(isize::MAX),
        (_, _, 'j') => Move::Line(1),
        (_, _, 'k') => Move::Line(-1),
        (_, _, 'G') => Move::Bottom,
        (_, _, '{') => Move::Part(-1),
        (_, _, '}') => Move::Part(1),
        (_, _, 'n') => Move::Match(1),
        (_, _, 'N') => Move::Match(-1),
        _ => return None,
    })
}

/// A scroll bar on the right border of a panel.
pub fn draw_bar(f: &mut Frame, panel: Rect, skip: u16, from: usize, vis: usize, rows: usize) -> Option<Bar> {
    let area = Rect::new(panel.right().saturating_sub(1), panel.y + 1 + skip, 1, panel.height.saturating_sub(2 + skip)).intersection(f.area());
    if rows <= vis || area.is_empty() {
        return None;
    }
    let bar = Bar { area, from, vis, rows };
    let (a, b) = bar.thumb();
    for y in a..b {
        f.buffer_mut()[(area.x, area.y + y as u16)].set_symbol("█").set_fg(Color::Gray);
    }
    Some(bar)
}

/// The screen as plain text, for --snapshot and the tests.
pub fn to_text(app: &mut App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    t.draw(|f| draw(f, app)).unwrap();
    let b = t.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let row: String = (0..w).map(|x| b[(x, y)].symbol()).collect();
        out.push_str(row.trim_end());
        out.push('\n');
    }
    out
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    app.feed.spots();
    app.clicks.clear();
    app.bar = None;
    app.sign = Rect::ZERO;
    let idx = app.index();
    let whole = app.whole();
    let mut alerts = idx.map_or(vec![], |i| alerts(&app.view, &app.view.servers[i]));
    if whole {
        alerts = vec![];
        for (s, p) in app.view.servers.iter().zip(&app.view.places) {
            alerts.extend(self::alerts(&app.view, s).into_iter().map(|(c, t)| (c, format!("{}: {t}", p.name))));
        }
        alerts.sort_by_key(|x| x.0 != BAD);
    }
    if [LIVE, CONTEXT, RUNS].contains(&app.tab) {
        alerts.extend(app.view.deaf.iter().map(|t| (WARN, t.clone())));
    }
    let circles = app.loops.iter().filter(|l| whole || Some(&l.0.0) == app.selected.as_ref()).max_by_key(|l| l.0.1);
    alerts.extend(circles.map(|l| (WARN, format!("the model seems to repeat itself: {}", l.1))));
    alerts.extend(app.view.past_note.iter().map(|n| (WARN, format!("history: {n}"))));
    let n_alerts = (alerts.len() as u16).min(3);
    let [head, body, alert, foot] =
        Layout::vertical([Constraint::Length(3), Constraint::Min(1), Constraint::Length(n_alerts), Constraint::Length(1)]).areas(area);
    draw_head(f, head, app, idx);
    let mut body = body;
    let side = app.side();
    app.sides.iter_mut().for_each(Side::hide);
    if let Some(n) = side.filter(|_| app.tree_on && (app.in_tree || body.width >= tree::WIDTH + tree::BESIDE)) {
        let [l, r] = Layout::horizontal([Constraint::Length(tree::WIDTH), Constraint::Fill(1)]).areas(body);
        app.sides[n].draw(f, l, app.in_tree, app.view.now);
        body = r;
    }
    match idx {
        _ if app.tab == PAST => {
            app.scroll[PAST] = app.scroll[PAST].min(app.view.past.len().saturating_sub(1));
            let v = &app.view;
            let (bar, rows, from) = crate::past::draw(f, body, &v.past, app.scroll[PAST], &v.place, v.starts.as_ref(), v.now);
            (app.bar, app.page) = (bar, rows.height as usize);
            rows_to_click(&mut app.clicks, rows, from);
        }
        None => {
            let [a, b] = Layout::vertical([Constraint::Min(5), Constraint::Length(8)]).areas(body);
            let t = "\n\nNo llama-server runs on this machine.\nIt shows up here as soon as one starts.\n\nFor a server elsewhere: llamatop http://host:port";
            f.render_widget(Paragraph::new(t).alignment(Alignment::Center).fg(DIM), a);
            draw_hardware(f, b, &app.view.machine, None);
        }
        Some(i) => match app.tab {
            0 => draw_overview(f, body, app, i),
            1 => draw_requests(f, body, app, i),
            2 => draw_log(f, body, app, i),
            CONFIG => draw_config(f, body, app, i),
            RUNS => {
                let count = app.book.runs().len();
                app.scroll[RUNS] = app.scroll[RUNS].min(count.saturating_sub(1));
                let listens = app.view.note == Note::On;
                app.places = runs::draw(f, body, &app.book, &app.names(), app.scroll[RUNS], app.step, listens, app.view.now);
                app.bar = app.places.bar;
                let (rows, from) = app.places.runs;
                app.page = rows.height as usize;
                let n = count.saturating_sub(from);
                rows_to_click(&mut app.clicks, Rect { height: rows.height.min(n as u16), ..rows }, from);
                app.clicks.extend(app.places.steps.iter().map(|s| (s.0, Click::Step(s.1))));
            }
            CONTEXT if app.view.talks.iter().any(|t| t.prompt.is_some()) => {
                let talks = &app.view.talks;
                app.scroll[CONTEXT] = app.scroll[CONTEXT].min(talks.len() - 1);
                let place = &talks[talks.len() - 1 - app.scroll[CONTEXT]].who.place;
                let s = app.view.servers.iter().find(|s| s.info.place() == *place).unwrap_or(&app.view.servers[i]);
                let n_ctx = s.slots.first().map(|s| s.n_ctx).filter(|&n| n > 0).or(s.props["default_generation_settings"]["n_ctx"].as_u64()).unwrap_or(0);
                let (bar, rows, from) = crate::context::draw(f, body, talks, app.scroll[CONTEXT], n_ctx);
                (app.bar, app.page) = (bar, rows.height as usize);
                rows_to_click(&mut app.clicks, rows, from);
            }
            LIVE | CONTEXT if app.view.talks.is_empty() && app.all_talks > 0 && app.view.note != Note::Elsewhere && !app.whole_server() => {
                let t = "\n The text of this part of the tree is not kept any more.\n The Runs and History tabs still have its numbers.";
                let title = if app.tab == LIVE { "Live" } else { "Context" };
                f.render_widget(Paragraph::new(t).fg(DIM).wrap(Wrap { trim: false }).block(panel(title.bold(), body.width)), body);
            }
            CONTEXT => crate::live::explain_to(f, body, "Context", &app.view.note),
            _ => {
                (app.feed.sharp, app.feed.cell, app.feed.away) = (app.sharp, app.cell, app.in_tree);
                // at least the progress of those without text
                let mut body = body;
                for (s, p) in app.view.servers.iter().zip(&app.view.places).filter(|x| app.view.mute.contains(&x.1.id)) {
                    let h = s.slots.len().clamp(1, 4) as u16 + 3;
                    if body.height < h + 8 {
                        break;
                    }
                    let [text, slots] = Layout::vertical([Constraint::Min(0), Constraint::Length(h)]).areas(body);
                    draw_slots(f, slots, s, Some(&p.name), app.view.now);
                    body = text;
                }
                app.feed.draw(f, body, &app.view.note, &app.view.talks, app.view.now);
                app.bar = app.feed.bar();
                app.sign = app.feed.sign();
            }
        },
    }
    let lines: Vec<Line> = alerts.iter().take(3).map(|(c, t)| Line::from(vec![" ▲ ".fg(*c).bold(), Span::raw(t.clone()).fg(*c)])).collect();
    f.render_widget(Paragraph::new(lines), alert);
    draw_foot(f, foot, app);
    if let Some(n) = &mut app.help {
        draw_help(f, area, n);
        // they would lie on top of it
        app.feed.spots();
    }
}

/// The hardware that a server runs on.
fn hardware(v: &View, s: &ServerView) -> Machine {
    match &s.machine {
        None => v.machine.clone(),
        Some(Ok(m)) => m.clone(),
        Some(Err(why)) => Machine { gpu_error: Some(why.clone()), ..Default::default() },
    }
}

/// The servers as the first layer of the tree.
fn places(servers: &[ServerView], machine: &Machine) -> Vec<Place> {
    let own = servers.iter().filter(|s| s.info.pid.is_some()).count();
    let twice = |n: &str| servers.iter().filter(|s| s.info.far.as_ref().is_some_and(|f| f.name == n)).count() > 1;
    let card = |m: &Machine| m.gpus.iter().map(|g| g.name.clone()).collect::<Vec<_>>().join(" + ");
    servers
        .iter()
        .map(|s| {
            let (name, about) = match (&s.info.far, s.info.pid) {
                (Some(f), _) => {
                    let name = if twice(&f.name) { format!("{} {}", f.name, f.place.trim_start_matches("ssh:")) } else { f.name.clone() };
                    (name, s.machine.as_ref().and_then(|m| Some(card(m.as_ref().ok()?))).unwrap_or_default())
                }
                (_, Some(_)) => {
                    let port = s.info.base.as_ref().filter(|_| own > 1).and_then(|b| b.rsplit(':').next());
                    (port.map_or("This machine".into(), |p| format!("This machine :{p}")), card(machine))
                }
                _ => (name_of_place(&s.info.place()), String::new()),
            };
            let (now, reads) = (s.gen_hist.back().copied().unwrap_or(0.0), s.prompt_hist.back().copied().unwrap_or(0.0));
            let (text, c) = state(s);
            let state = match text {
                "working" if now > 0.0 => (format!("{} t/s", speed(now as f64)), GEN),
                "working" if reads > 0.0 => ("reading".into(), PROMPT),
                _ => (text.to_string(), if c == OK { DIM } else { c }),
            };
            Place { id: s.info.place(), name, about, state }
        })
        .collect()
}

/// For a server that is not there now.
fn name_of_place(p: &str) -> String {
    match p.strip_prefix("ssh:") {
        Some(h) => h.rsplit_once(':').map_or(h, |x| x.0).rsplit('@').next().unwrap_or(h).to_string(),
        None if p.is_empty() => "This machine".into(),
        None => p.split_once("://").map_or(p, |x| x.1).to_string(),
    }
}

fn rows_to_click(clicks: &mut Vec<(Rect, Click)>, rows: Rect, from: usize) {
    clicks.extend((0..rows.height).map(|y| (Rect::new(rows.x, rows.y + y, rows.width.saturating_sub(1), 1), Click::Row(from + y as usize))));
}

fn state(s: &ServerView) -> (&'static str, Color) {
    match s.health {
        Health::Connecting => ("connecting", DIM),
        Health::Ok if s.slots.iter().any(|s| s.busy) || !s.active.is_empty() => ("working", GEN),
        // it answers, but /props does not: an API key is missing, for example
        Health::Ok if s.props.is_null() => ("no access", WARN),
        Health::Ok => ("idle", OK),
        Health::Loading => ("loading model", WARN),
        Health::Sleeping => ("sleeping", Color::Blue),
        Health::Unreachable(_) => ("no answer", BAD),
        Health::Stopped => ("stopped", BAD),
    }
}

pub fn model_name(info: &Info, props: &Value) -> String {
    let from_args = server::arg(&info.args, &["-a", "--alias"]).or(server::arg(&info.args, &["-m", "--model", "-hf", "--hf-repo"]));
    let n = props["model_alias"].as_str().filter(|a| !a.is_empty()).or(from_args).unwrap_or("llama-server");
    short_model(&crate::logs::sanitize(n))
}

/// "/a/Model-Q4-00001-of-00002.gguf" -> "Model-Q4"
pub fn short_model(n: &str) -> String {
    let n = if n.ends_with(".gguf") { n.rsplit('/').next().unwrap_or(n).trim_end_matches(".gguf") } else { n };
    match n.rfind("-of-") {
        Some(i) if i > 6 && n.is_char_boundary(i - 6) && n[i + 4..].chars().all(|c| c.is_ascii_digit()) => n[..i - 6].to_string(),
        _ => n.to_string(),
    }
}

fn draw_head(f: &mut Frame, a: Rect, app: &mut App, idx: Option<usize>) {
    let mut l1 = vec![" llamatop ".bold().fg(Color::Black).bg(GEN), " ".into()];
    let mut x = a.x + 11;
    for (i, t) in TABS.iter().enumerate() {
        // all of them, or on a narrow screen the name of the open one only
        let t = match a.width {
            96.. => format!(" {} {t} ", i + 1),
            82.. => format!(" {}{t} ", i + 1),
            _ if i == app.tab => format!(" {t} "),
            _ => format!(" {} ", i + 1),
        };
        app.clicks.push((Rect::new(x, a.y, t.len() as u16, 1), Click::Tab(i)));
        x += t.len() as u16;
        l1.push(if i == app.tab { t.bold().reversed() } else { t.fg(DIM) });
    }
    if app.paused {
        l1.push(" PAUSED ".fg(Color::Black).bg(WARN));
    }
    let mut lines = vec![Line::from(l1)];
    if app.whole() {
        let v = &app.view;
        let busy = v.servers.iter().any(|s| state(s).0 == "working");
        let mut l = vec![Span::raw(" ● ").fg(if busy { GEN } else { OK }), "All servers".bold(), "   ".into()];
        let t = format!("◀ all {} together ▶", v.servers.len());
        let (x, w) = (a.x + l.iter().map(Span::width).sum::<usize>() as u16, Span::raw(&t).width() as u16);
        app.clicks.push((Rect::new(x, a.y + 1, w / 2, 1), Click::Key(KeyCode::Left)));
        app.clicks.push((Rect::new(x + w / 2, a.y + 1, w - w / 2, 1), Click::Key(KeyCode::Right)));
        l.push(t.fg(WARN));
        lines.push(l.into());
        let mut l: Vec<Span> = vec!["  ".into()];
        for p in &v.places {
            l.push(format!(" {} ", p.name).fg(DIM));
            l.push(p.state.0.clone().fg(p.state.1));
            l.push("  ·".fg(DIM));
        }
        l.pop();
        lines.push(fitted(l, a.width as usize));
    } else if let Some(i) = idx {
        let s = &app.view.servers[i];
        let (st, c) = state(s);
        let mut l = vec![Span::raw(" ● ").fg(c), Span::raw(st).fg(c).bold()];
        if !matches!(s.health, Health::Ok | Health::Connecting) {
            l.push(format!(" {}", dur(s.in_state)).fg(c));
        }
        l.push("  ".into());
        l.push(model_name(&s.info, &s.props).bold());
        if app.view.servers.len() > 1 {
            let t = format!("◀ server {} of {} ▶", i + 1, app.view.servers.len());
            let (x, w) = (a.x + l.iter().map(Span::width).sum::<usize>() as u16 + 3, Span::raw(&t).width() as u16);
            // the left half goes back, the right half on
            app.clicks.push((Rect::new(x, a.y + 1, w / 2, 1), Click::Key(KeyCode::Left)));
            app.clicks.push((Rect::new(x + w / 2, a.y + 1, w - w / 2, 1), Click::Key(KeyCode::Right)));
            l.push("   ".into());
            l.push(t.fg(WARN));
        }
        lines.push(Line::from(l));
        let mut p = vec![];
        if app.view.servers.len() > 1 {
            p.extend(app.view.places.get(i).map(|p| p.name.clone()));
        }
        p.extend(s.info.base.clone());
        if let (Some(t), true) = (s.info.start, s.health != Health::Stopped) {
            p.push(format!("up {}", dur(app.view.now - t)));
        }
        p.extend(s.info.pid.or(s.info.far_pid).map(|p| format!("pid {p}")));
        p.extend(s.info.far.as_ref().map(|f| match crate::server::arg(&s.info.args, &["--port"]) {
            // the address is that of a tunnel of llamatop, which says nothing to the user
            Some(port) if s.info.base.as_ref() != Some(&f.base) => format!("port {port} there, through SSH to {}", f.host),
            _ => format!("through SSH to {}", f.host),
        }));
        p.extend(s.info.unit.clone());
        p.extend(s.props["model_ftype"].as_str().map(crate::logs::sanitize));
        p.extend(s.props["build_info"].as_str().map(|b| format!("build {}", crate::logs::sanitize(b))));
        // the less important ones are behind
        while p.len() > 1 && p.iter().map(|x| x.width() + 5).sum::<usize>() > a.width as usize + 1 {
            p.pop();
        }
        lines.push(fitted(format!("   {}", p.join("  ·  ")).fg(DIM), a.width as usize));
    }
    f.render_widget(Paragraph::new(lines), a);
}

/// A short name of a server, for the commands.
fn number_of(key: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// How far the prompt is read, 0 to 1. Only known if it is clear which slot has this request.
fn read_part(s: &ServerView) -> Option<f64> {
    let mut with = s.active.iter().filter(|r| r.progress.is_some_and(|p| p < 1.0));
    with.next().filter(|_| with.next().is_none())?.progress
}

fn draw_foot(f: &mut Frame, a: Rect, app: &mut App) {
    if app.flash.as_ref().is_some_and(|f| f.2.elapsed() > FLASH) {
        app.flash = None;
    }
    let l = if let Some((t, good, _)) = &app.flash {
        Line::from(format!(" {t}")).fg(if *good { OK } else { WARN }).bold()
    } else if app.typing {
        Line::from(vec![
            " search: ".fg(WARN),
            (if app.tab == LIVE { &app.feed.search } else { &app.search }).clone().into(),
            "█".fg(WARN),
            "   Enter keep  Esc clear".fg(DIM),
        ])
    } else {
        let mut v = vec![];
        let mut x = a.x;
        for (k, t) in [
            ("q", "quit"),
            ("?", "help"),
            ("1-8", "tab"),
            ("hl", "server"),
            ("jk", if app.tab >= CONTEXT { "choose" } else { "scroll" }),
            ("{}", "request"),
            ("Enter", "show its text"),
            (".", "next window"),
            ("Enter ", if app.feed.is_big() { "all windows" } else { "enlarge" }),
            ("v", if app.feed.joined { "windows" } else { "one text" }),
            ("space", "pause"),
            ("z", "zoom"),
            ("/", if app.tab == LIVE { "search" } else { "search log" }),
            ("e", "problems"),
            ("c", "copy code"),
            ("y", "copy text"),
            ("S", "save"),
            ("f", "raw"),
            ("o", "outline"),
            ("x", "why"),
            ("t", "who"),
            ("T", if app.tree_on { "hide tree" } else { "show tree" }),
            ("w", if app.feed.wraps() { "unwrap" } else { "wrap" }),
            ("i", "pictures"),
            ("m", if app.mouse { "select text" } else { "use mouse" }),
        ] {
            // only where it does something
            let live = app.tab == LIVE;
            let nothing = match k {
                "f" | "i" | "o" | "x" | "w" | "c" | "y" => !live,
                "t" | "T" => app.side().is_none(),
                "S" => !live && app.tab != CONTEXT,
                "." | "Enter " => !live || !app.feed.has_more(),
                "v" => !live || !app.feed.is_split() && !app.feed.joined,
                "{}" | "Enter" => app.tab != RUNS,
                "z" | "e" => live || app.tab >= CONTEXT,
                "/" => app.tab >= CONTEXT,
                "jk" => live,
                "hl" => app.view.servers.len() < 2,
                _ => false,
            };
            if nothing {
                continue;
            }
            let key = match k {
                "space" => Some(KeyCode::Char(' ')),
                "Enter" | "Enter " => Some(KeyCode::Enter),
                "jk" | "1-8" | "{}" => None,
                "hl" => Some(KeyCode::Right),
                k => k.chars().next().map(KeyCode::Char),
            };
            let k = k.trim_end();
            let w = Span::raw(format!(" {k} {t} ")).width() as u16;
            if x + w > a.right() + 1 {
                break;
            }
            if let Some(key) = key {
                app.clicks.push((Rect::new(x, a.y, w, 1), Click::Key(key)));
            }
            x += w;
            v.push(format!(" {k}").bold());
            v.push(format!(" {t} ").fg(DIM));
        }
        Line::from(v)
    };
    f.render_widget(Paragraph::new(l), a);
}

fn draw_help(f: &mut Frame, area: Rect, from: &mut usize) {
    let rows = [
        ("1-8, Tab, gt gT", "switch the tab"),
        ("h l, ← →", "switch the server"),
        ("j k, ↑ ↓, ^e ^y", "scroll by a line"),
        ("^d ^u", "scroll by half a page"),
        ("^f ^b, PgDn PgUp", "scroll by a page"),
        ("gg G, Home End", "first, last (live: G follows again)"),
        ("{ }", "live: message, thinking, answer before, after"),
        ("{ }, Enter", "runs: request before, after; show its text"),
        ("[[ ]]", "live: request before, after"),
        ("t, then j k h l", "tree: choose, fold; the tab shows only that part"),
        ("T", "tree: show or hide it"),
        (". ,", "live: next window, window before"),
        ("^w, then h j k l", "live: the window at this side, or the tree"),
        ("Enter", "live: all the room for this window, and back"),
        ("v", "live: a window for each session, or one text"),
        ("H L, 0 $", "live, log: sideways, to the start, to the end"),
        ("/ n N", "live: search, next and previous match"),
        ("c", "live: copy the code on the screen"),
        ("y", "live: copy the message, thinking or answer"),
        ("S", "live, context: save the conversation as Markdown"),
        ("a", "notifications on or off"),
        ("z", "seconds per column in the charts"),
        ("space", "hold the screen still"),
        ("f", "live: formatted or raw text"),
        ("x", "live: which rule made each row, and what looks wrong"),
        ("i", "live: load pictures from the web"),
        ("o", "live: show or hide the outline"),
        ("w", "live: wrap long lines of code"),
        ("e", "log: warnings and errors only"),
        ("/", "log: search, Esc clears"),
        ("r", "read the slots now"),
        ("m", "give the mouse to the terminal, to select text"),
        ("q", "quit"),
    ];
    let mut t: Vec<Line> = rows.iter().map(|(k, d)| Line::from(vec![format!(" {k:<18}").bold(), (*d).into()])).collect();
    t.push("".into());
    t.push(" Mouse: wheel, tabs, servers, scroll bars, outline, footer, rows.".fg(DIM).into());
    t.push(" A click on the title of a window enlarges it.".fg(DIM).into());
    t.push(" The right button copies the code or text under it.".fg(DIM).into());
    t.push(" Sideways: pull at the text, or use the wheel on the lower border.".fg(DIM).into());
    t.push(" It only watches. Slots are read while the server".fg(DIM).into());
    t.push(" works: on an idle one that would hold off sleep.".fg(DIM).into());
    let (w, h) = (70.min(area.width), (t.len() as u16 + 2).min(area.height));
    let r = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, r);
    let (vis, n) = (h.saturating_sub(2) as usize, t.len());
    *from = (*from).min(n.saturating_sub(vis));
    let mut title = vec!["Keys".bold()];
    if vis < n {
        title.extend([position(*from, vis, n), "  j k scrolls".fg(DIM)]);
    }
    f.render_widget(Paragraph::new(t.into_iter().skip(*from).collect::<Vec<_>>()).block(panel(title, w)), r);
    draw_bar(f, r, 0, *from, vis, n);
}

/// As much of a line as there is room for, with a sign if something is missing.
pub fn fitted<'a>(l: impl Into<Line<'a>>, w: usize) -> Line<'a> {
    cut_line(l.into(), w, "…".into())
}

fn cut_line<'a>(mut l: Line<'a>, w: usize, sign: Span<'a>) -> Line<'a> {
    if l.width() <= w {
        return l;
    }
    let mut room = w.saturating_sub(1);
    for s in &mut l.spans {
        if s.width() > room {
            s.content = shorten(&s.content, room).into();
        }
        room -= s.width();
    }
    if w > 0 {
        // it looks like what it stands behind
        let st = l.spans.iter().rev().find(|s| !s.content.is_empty()).map_or(Style::new(), |s| s.style);
        l.spans.push(Span::styled(sign.content, st.patch(sign.style)));
    }
    l
}

/// The widths that a table gives to its columns.
pub fn widths(w: &[Constraint], spacing: u16, room: u16) -> Vec<usize> {
    Layout::horizontal(w).spacing(spacing).split(Rect::new(0, 0, room, 1)).iter().map(|r| r.width as usize).collect()
}

/// A row of a table. The chosen one is turned around as a whole: with their own colours the
/// cells would become a patchwork. Pieces that say `not_reversed` stay.
pub fn table_row<'a>(cells: Vec<Line<'a>>, chosen: bool) -> Row<'a> {
    if !chosen {
        return Row::new(cells);
    }
    let plain = |mut l: Line<'a>| {
        for s in l.spans.iter_mut().filter(|s| !s.style.sub_modifier.contains(Modifier::REVERSED)) {
            (s.style.fg, s.style.bg) = (None, None);
        }
        l.style.fg = None;
        l
    };
    Row::new(cells.into_iter().map(plain).collect::<Vec<_>>()).style(Style::new().reversed())
}

/// A frame for `w` columns.
pub fn panel<'a>(title: impl Into<Line<'a>>, w: u16) -> Block<'a> {
    let mut t = fitted(title, w.saturating_sub(4) as usize);
    t.spans.insert(0, " ".into());
    t.spans.push(" ".into());
    Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(DIM)).title(t)
}

// ---------------------------------------------------------------- overview

/// One line for each server.
fn draw_servers(f: &mut Frame, a: Rect, app: &mut App, i: usize) {
    let v = &app.view;
    let w = [20, if a.width >= 110 { 14 } else { 0 }, 13, 5, 13, 5].map(Constraint::Length);
    let there = |i: usize| i != 1 || a.width >= 110;
    let w: Vec<Constraint> = [&w[..], &[Constraint::Fill(1)]].concat().into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1).collect();
    let cols = widths(&w, 1, a.width.saturating_sub(2));
    let rows = v.servers.iter().zip(&v.places).enumerate().map(|(n, (s, p))| {
        let m = hardware(v, s);
        let g = m.gpus.first();
        let model = model_name(&s.info, &s.props);
        let cells = vec![
            fitted(vec![" ● ".fg(state(s).1), p.name.clone().bold()], cols[0]),
            p.about.clone().into(),
            p.state.0.clone().fg(p.state.1).into(),
            g.map_or(String::new(), |g| format!("{}%", g.util)).into(),
            g.map_or(String::new(), |g| of(g.mem_used, g.mem_total)).into(),
            g.and_then(|g| g.temp).map_or(String::new(), |t| format!("{t}°C")).into(),
            fitted(model.fg(DIM), cols[cols.len() - 1]),
        ];
        table_row(cells.into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1).collect(), n == i)
    });
    let head = ["   server", "card", "now", "GPU", "VRAM", "temp", "model"];
    let head = Row::new(head.into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1)).fg(DIM);
    let b = panel(vec!["Servers".bold(), "  h l to choose, the rest of this tab is about that one".fg(DIM)], a.width);
    f.render_widget(Table::new(rows, w).header(head).column_spacing(1).block(b), a);
    let n = v.servers.len() as u16;
    app.clicks.extend((0..n.min(a.height.saturating_sub(3))).map(|y| (Rect::new(a.x, a.y + 2 + y, a.width, 1), Click::Server(y as usize))));
}

fn draw_overview(f: &mut Frame, a: Rect, app: &mut App, i: usize) {
    let n = app.view.servers.len();
    let h = if n > 1 && a.height as usize >= 26 + n { n as u16 + 3 } else { 0 };
    let [top, a] = Layout::vertical([Constraint::Length(h), Constraint::Min(0)]).areas(a);
    if h > 0 {
        draw_servers(f, top, app, i);
    }
    let s = &app.view.servers[i];
    let slot_h = (s.slots.len().max(1) as u16 + 3).min((a.height / 3).max(4));
    let wide = a.width >= 100;
    if wide {
        let top_h = (a.height.saturating_sub(slot_h) * 3 / 5).clamp(10, 18);
        let [top, slots, reqs] = Layout::vertical([Constraint::Length(top_h), Constraint::Length(slot_h), Constraint::Min(0)]).areas(a);
        let [l, r] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(56)]).areas(top);
        let [g, p] = Layout::vertical([Constraint::Fill(1), Constraint::Fill(1)]).areas(l);
        draw_speed(f, g, app, "Generation", &s.gen_hist, GEN);
        draw_speed(f, p, app, "Prompt", &s.prompt_hist, PROMPT);
        draw_hardware(f, r, &hardware(&app.view, s), Some(s));
        draw_slots(f, slots, s, None, app.view.now);
        app.clicks.push((reqs, Click::Tab(1)));
        app.clicks.push((l, Click::Key(KeyCode::Char('z'))));
        draw_recent(f, reqs, s);
    } else {
        let [g, hw, slots, reqs] = Layout::vertical([Constraint::Length(5), Constraint::Length(11), Constraint::Length(slot_h), Constraint::Min(0)]).areas(a);
        let [g, p] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(g);
        draw_speed(f, g, app, "Generation", &s.gen_hist, GEN);
        draw_speed(f, p, app, "Prompt", &s.prompt_hist, PROMPT);
        draw_hardware(f, hw, &hardware(&app.view, s), Some(s));
        draw_slots(f, slots, s, None, app.view.now);
        draw_recent(f, reqs, s);
    }
}

fn draw_speed(f: &mut Frame, a: Rect, app: &App, name: &'static str, h: &VecDeque<f32>, c: Color) {
    let cur = h.back().copied().unwrap_or(0.0) as f64;
    let step = ZOOM[app.zoom];
    let cols = columns(h, a.width.saturating_sub(2) as usize, step);
    let peak = cols.iter().copied().fold(0.0f32, f32::max);
    let mut t = vec![name.bold(), " ".into(), format!("{} t/s", speed(cur)).fg(c).bold()];
    if a.width > 50 {
        t.push(format!("  peak {}", speed(peak as f64)).fg(DIM));
        t.push(format!("  {}/col", dur(step as f64 * app.interval)).fg(DIM));
    }
    let b = panel(t, a.width);
    let inner = b.inner(a);
    f.render_widget(b, a);
    bars(f.buffer_mut(), inner, &cols, peak, c);
}

/// The newest value is on the right. A column is the mean of its working samples, so idle gaps do not water it down.
fn columns(h: &VecDeque<f32>, width: usize, step: usize) -> Vec<f32> {
    let n = h.len();
    // full columns are cut from the start, so that old ones stay as they are while new samples come in
    let total = n.div_ceil(step);
    (total.saturating_sub(width)..total)
        .map(|c| {
            let v: Vec<f32> = h.range(c * step..((c + 1) * step).min(n)).copied().filter(|&x| x > 0.0).collect();
            if v.is_empty() { 0.0 } else { v.iter().sum::<f32>() / v.len() as f32 }
        })
        .collect()
}

fn bars(buf: &mut Buffer, a: Rect, cols: &[f32], max: f32, c: Color) {
    if max <= 0.0 || a.height == 0 {
        return;
    }
    let x0 = a.right().saturating_sub(cols.len() as u16).max(a.x);
    for (i, v) in cols.iter().enumerate().take(a.width as usize) {
        let mut e = (v / max * a.height as f32 * 8.0).round() as usize;
        if *v > 0.0 {
            e = e.max(1);
        }
        for r in 0..a.height as usize {
            let k = e.saturating_sub(r * 8).min(8);
            if k == 0 {
                break;
            }
            let ch = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"][k - 1];
            buf[(x0 + i as u16, a.bottom() - 1 - r as u16)].set_symbol(ch).set_fg(c);
        }
    }
}

pub fn gauge(ratio: f64, width: usize, c: Color) -> Vec<Span<'static>> {
    let n = (ratio.clamp(0.0, 1.0) * width as f64).round() as usize;
    vec!["━".repeat(n).fg(c), "─".repeat(width - n).fg(DIM)]
}

fn level(v: f64, warn: f64, bad: f64) -> Color {
    if v >= bad {
        BAD
    } else if v >= warn {
        WARN
    } else {
        OK
    }
}

fn row(label: &str, spans: Vec<Span<'static>>) -> Line<'static> {
    let mut v = vec![format!(" {label:<8}").fg(DIM)];
    v.extend(spans);
    Line::from(v)
}

fn draw_hardware(f: &mut Frame, a: Rect, v: &Machine, s: Option<&ServerView>) {
    let mut out: Vec<Line> = vec![];
    let w = 14;
    for g in &v.gpus {
        let mut l = gauge(g.util as f64 / 100.0, w, GEN);
        l.push(format!(" {:>3}%  ", g.util).bold());
        if let Some(t) = g.temp {
            l.push(format!("{t}°C  ").fg(level(t as f64, 80.0, 88.0)));
        }
        if let Some(p) = g.power_w {
            l.push(format!("{p:.0}{} W", g.power_limit_w.map_or(String::new(), |m| format!("/{m:.0}"))).into());
        }
        out.push(row("GPU", l));

        let ratio = g.mem_used as f64 / g.mem_total.max(1) as f64;
        let mut l = gauge(ratio, w, GEN);
        l.push(format!(" {}", of(g.mem_used, g.mem_total)).bold());
        if let Some(m) = s.and_then(|s| g.procs.get(&s.info.pid.or(s.info.far_pid)?)) {
            l.push(format!("  server {}", bytes(*m)).fg(DIM));
        }
        out.push(row("VRAM", l));

        let mut l: Vec<Span> = vec![];
        if let Some(c) = g.clock {
            l.push(format!("{c}{} MHz", g.mem_clock.map_or(String::new(), |m| format!("/{m}"))).into());
        }
        if let Some(x) = g.fan {
            l.push(format!("  fan {x}%").into());
        }
        if let Some((t, bad)) = g.throttle {
            l.push(format!("  {t}").fg(if bad { BAD } else { DIM }));
        }
        out.push(row("clocks", l));

        if let (Some(rx), Some(tx)) = (g.pcie_rx, g.pcie_tx) {
            let link = g.pcie.map_or(String::new(), |(g, w)| format!("  gen{g} x{w}"));
            out.push(row("PCIe", vec![format!("→card {}/s  ←card {}/s", bytes(rx), bytes(tx)).into(), link.fg(DIM)]));
        }
    }
    if let Some(e) = v.gpu_error.as_ref().filter(|_| v.gpus.is_empty()) {
        out.push(Line::from(format!(" {e}")).fg(DIM));
    }
    let y = &v.sys;
    let far = s.and_then(|s| s.info.far.as_ref());
    // nothing is known of a machine that cannot be reached
    let has = far.is_none() || y.mem_total > 0;
    let mut l = gauge(y.cpu_pct / 100.0, w, Color::Blue);
    l.push(format!(" {:>3.0}%  ", y.cpu_pct).bold());
    if let Some(t) = y.cpu_temp {
        l.push(format!("{t:.0}°C  ").fg(level(t, 85.0, 93.0)));
    }
    l.push(format!("load {:.1}/{}", y.load1, y.cores).fg(DIM));
    if has {
        out.push(row("CPU", l));
    }

    let used = y.mem_total.saturating_sub(y.mem_avail);
    let ratio = used as f64 / y.mem_total.max(1) as f64;
    let mut l = gauge(ratio, w, Color::Blue);
    l.push(format!(" {}", of(used, y.mem_total)).fg(if ratio > 0.92 { BAD } else { Color::Reset }).bold());
    let swap = y.swap_total.saturating_sub(y.swap_free);
    l.push(format!("  swap {}", bytes(swap)).fg(DIM));
    if has {
        out.push(row("RAM", l));
    }

    if let Some(p) = s.and_then(|s| s.proc.as_ref()) {
        out.push(row(
            "server",
            vec![
                format!("{:.1} cores", p.cpu_pct / 100.0).bold(),
                format!("  RAM {}", bytes(p.rss)).into(),
                format!("  disk {}/s", bytes(p.read_bps as u64)).into(),
            ],
        ));
        let mut l = vec![format!("own {}  files {}", bytes(p.anon), bytes(p.file)).fg(DIM)];
        if p.swap >= 1 << 20 {
            l.push(format!("  swapped {}", bytes(p.swap)).fg(WARN));
        } else {
            l.push(format!("  {} threads", p.threads).fg(DIM));
        }
        out.push(row("", l));
    }
    let title = if v.gpus.is_empty() { "Hardware".into() } else { v.gpus.iter().map(|g| g.name.clone()).collect::<Vec<_>>().join(" + ") };
    let mut title = vec![title.bold()];
    if let Some(f) = far {
        title.push(format!("  on {}", f.name).fg(DIM));
    } else if s.is_some_and(|s| s.info.pid.is_none()) {
        title.push("  of this machine, not the server".fg(DIM));
    }
    let b = panel(title, a.width);
    let inner = b.inner(a);
    f.render_widget(b, a);
    let n = out.len() as u16;
    f.render_widget(Paragraph::new(out), inner);
    // whatever height is left shows the GPU load over time
    if inner.height > n + 1 && !v.gpus.is_empty() {
        let r = Rect::new(inner.x + 1, inner.y + n + 1, inner.width.saturating_sub(2), inner.height - n - 1);
        bars(f.buffer_mut(), r, &columns(&v.gpu_hist, r.width as usize, 1), 100.0, DIM);
    }
}

/// `name`: of the server, where it is not the only one.
fn draw_slots(f: &mut Frame, a: Rect, s: &ServerView, name: Option<&str>, now: f64) {
    let busy = s.slots.iter().filter(|x| x.busy).count();
    let mut t = vec![name.map_or("Slots".into(), |n| format!("Slots of {n}")).bold(), format!("  {busy} of {} working", s.slots.len()).fg(DIM)];
    if let Some(d) = s.metrics.as_ref().and_then(|m| m.get("requests_deferred")).filter(|&&d| d > 0.0) {
        t.push(format!("  {d:.0} waiting").fg(WARN));
    }
    let b = panel(t, a.width);
    if s.slots.is_empty() {
        let msg = match (&s.health, &s.slots_note) {
            (Health::Unreachable(e), _) => e.clone(),
            (Health::Loading, _) => format!("loading… {}", s.log_lines.back().map_or(String::new(), |l| l.text.clone())),
            (Health::Sleeping, _) => "the model is unloaded, the next request loads it".into(),
            (_, Some(n)) => n.clone(),
            _ if !s.models.is_empty() || s.props["role"] == "router" => {
                let loaded: Vec<&str> = s.models.iter().filter(|m| m.1 == "loaded").map(|m| m.0.as_str()).collect();
                format!("router, models: {}, loaded: {}", s.models.len(), if loaded.is_empty() { "none".into() } else { loaded.join(", ") })
            }
            _ => "no data yet".into(),
        };
        f.render_widget(Paragraph::new(format!(" {msg}")).fg(DIM).block(b), a);
        return;
    }
    // on a narrow screen without the number of the task, and the context without its bar
    let narrow = a.width < 100;
    let w = [
        Constraint::Length(4),
        Constraint::Length(8),
        Constraint::Length(if narrow { 0 } else { 8 }),
        Constraint::Fill(if narrow { 1 } else { 3 }),
        Constraint::Length(7),
        Constraint::Length(8),
        if narrow { Constraint::Length(17) } else { Constraint::Fill(3) },
    ];
    let there = move |i: usize| i != 2 || !narrow;
    let w: Vec<Constraint> = w.into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1).collect();
    let row = move |cells: Vec<Line<'static>>| Row::new(cells.into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1));
    let room = widths(&w, 1, a.width.saturating_sub(2))[if narrow { 2 } else { 3 }];
    let rows = s.slots.iter().map(|x| {
        let r = s.active.iter().find(|r| r.slot == x.id);
        let ctx = x.tokens as f64 / x.n_ctx.max(1) as f64;
        let mut c: Vec<Span> = gauge(ctx, if narrow { 0 } else { 10 }, level(ctx, 0.8, 0.95));
        let gap = if narrow { "" } else { " " };
        c.push(format!("{gap}{}/{} {:.0}%", count(x.tokens), count(x.n_ctx), ctx * 100.0).into());
        if !x.busy {
            return row(vec![Line::from(x.id.to_string()), "idle".fg(DIM).into(), "".into(), "".into(), "".into(), "".into(), Line::from(c)]);
        }
        let el = r.map(|r| (now - r.start).max(0.0));
        let prompt = x.decoded == 0;
        let doing: Vec<Span> = match r.and_then(|r| r.progress).filter(|_| prompt) {
            Some(p) => {
                let mut g = gauge(p, 10, PROMPT);
                g.push(format!(" {:.0}%", p * 100.0).into());
                if let Some(e) = el.filter(|_| p > 0.02 && p < 1.0) {
                    g.push(format!(" ~{} left", dur(e * (1.0 - p) / p)).fg(DIM));
                }
                g
            }
            None if prompt && x.processed == 0 => vec!["starting".fg(DIM)],
            None if prompt => vec![format!("{} read", count(x.processed)).into()],
            None => {
                let mut v = vec![format!("{} written", count(x.decoded)).into()];
                if x.remain > 0 {
                    v.push(format!(", {} left{}", count(x.remain as u64), if narrow { "" } else { " at most" }).fg(DIM));
                }
                v
            }
        };
        let tps = if prompt { x.prompt_tps.filter(|&t| t > 0.0).or(r.and_then(|r| r.live_prompt_tps)) } else { x.gen_tps.or(r.and_then(|r| r.live_gen_tps)) };
        row(vec![
            Line::from(x.id.to_string()),
            if prompt { "prompt".fg(PROMPT).bold() } else { "writing".fg(GEN).bold() }.into(),
            Line::from(x.task.to_string()),
            fitted(doing, room),
            Line::from(tps.map_or("–".into(), speed)).bold(),
            Line::from(el.map_or("–".into(), dur)),
            Line::from(c),
        ])
    });
    let head = row(["slot", "state", "task", "progress", "t/s", "time", "context"].map(Line::from).to_vec()).fg(DIM);
    f.render_widget(Table::new(rows, w).header(head).block(b), a);
}

// ---------------------------------------------------------------- requests

fn request_table<'a>(reqs: impl Iterator<Item = &'a Req>, width: u16) -> Table<'a> {
    let wide = width >= 123;
    // what goes first if there is no room for all: the number of the task, the wait, the cache
    let (task, wait, cached) = (width >= 95, width >= 85, width >= 76);
    let rows = reqs.map(move |r| {
        let (st, c) = match r {
            r if r.end.is_none() => ("running", GEN),
            r if r.cancelled => ("cancelled", WARN),
            r if r.truncated => ("truncated", BAD),
            _ => ("done", OK),
        };
        let total = r.end.map(|e| (e - r.start).max(0.0));
        let opt = |o: Option<String>| o.unwrap_or("–".into());
        let mut v: Vec<Span> = vec![
            clock(r.start).into(),
            opt((r.prompt_tok > 0).then(|| count(r.prompt_tok))).into(),
            opt(r.cached.map(count)).fg(DIM),
            opt(r.prompt_tps().map(speed)).fg(PROMPT),
            opt((r.gen_tok > 0 || r.end.is_some()).then(|| count(r.gen_tok))).into(),
            opt(r.gen_tps().map(speed)).fg(GEN).bold(),
        ];
        if !cached {
            v.remove(2);
        }
        if wait {
            v.insert(4, opt((r.prompt_ms > 0.0).then(|| dur(r.prompt_ms / 1000.0))).into());
        }
        if task {
            v.insert(1, r.task.to_string().into());
        }
        if wide {
            v.push(opt(r.thinking.map(count)).into());
            v.push(opt(r.acceptance().map(|a| format!("{:.0}%", a * 100.0))).into());
            v.push(opt(r.ctx_end.map(count)).into());
        }
        v.push(opt(total.map(dur)).into());
        v.push(st.fg(c));
        Row::new(v)
    });
    let mut head = vec!["start", "prompt", "cached", "t/s", "written", "t/s"];
    let mut w = vec![8, 7, 7, 7, 7, 7];
    if !cached {
        head.remove(2);
        w.remove(2);
    }
    if wait {
        head.insert(4, "wait");
        w.insert(4, 7);
    }
    if task {
        head.insert(1, "task");
        w.insert(1, if wide { 8 } else { 7 });
    }
    if wide {
        head.extend(["thinking", "drafts", "context"]);
        w.extend([8, 7, 7]);
    }
    head.extend(["total", "result"]);
    w.extend([8, 9]);
    Table::new(rows, w.into_iter().map(Constraint::Length)).header(Row::new(head).fg(DIM)).column_spacing(2)
}

fn no_requests(s: &ServerView) -> Paragraph<'static> {
    let t = if s.log_source.starts_with("none") {
        format!(" No request list, it needs the server log ({})", s.log_source.trim_start_matches("none: "))
    } else {
        " No finished request in the log yet".into()
    };
    Paragraph::new(t).fg(DIM)
}

fn draw_recent(f: &mut Frame, a: Rect, s: &ServerView) {
    if a.height < 3 {
        return;
    }
    let b = panel(vec!["Last requests".bold(), format!("  {}", totals_line(&s.totals)).fg(DIM)], a.width);
    if s.done.is_empty() {
        return f.render_widget(no_requests(s).block(b), a);
    }
    f.render_widget(request_table(s.done.iter().rev().take(a.height as usize), a.width).block(b), a);
}

fn totals_line(t: &Totals) -> String {
    if t.requests == 0 {
        return String::new();
    }
    let avg = |tok: u64, ms: f64| if ms > 0.0 { speed(tok as f64 * 1000.0 / ms) } else { "–".into() };
    format!("{} in the log, {} t/s written on average", t.requests, avg(t.gen_tok, t.gen_ms))
}

fn draw_requests(f: &mut Frame, a: Rect, app: &mut App, i: usize) {
    let s = &app.view.servers[i];
    // the waiting times have a line of their own if there is no room behind the others
    let own_line = a.width < 110;
    let [top, body] = Layout::vertical([Constraint::Length(6 + own_line as u16), Constraint::Min(0)]).areas(a);
    let t = &s.totals;
    let avg = |tok: u64, ms: f64| if ms > 0.0 { speed(tok as f64 * 1000.0 / ms) } else { "–".into() };
    let pct = |a: u64, b: u64| if b > 0 { format!("{:.0}%", a as f64 * 100.0 / b as f64) } else { "–".into() };
    let mut waits: Vec<f64> = s.done.iter().filter(|r| r.prompt_ms > 0.0).map(|r| r.prompt_ms / 1000.0).collect();
    waits.sort_by(f64::total_cmp);
    let q = |p: f64| waits.get(((waits.len() as f64 - 1.0) * p).round() as usize).map_or("–".into(), |&w| dur(w));
    let wait = format!("wait: median {}, slowest 5% over {}", q(0.5), q(0.95));
    let mut lines = vec![
        row("total", vec![format!("{} requests", t.requests).bold(), format!(", {} cancelled", t.cancelled).into()]),
        row(
            "prompt",
            vec![
                format!("{} t/s", avg(t.prompt_tok, t.prompt_ms)).fg(PROMPT).bold(),
                format!("  {} tokens read, {} from the cache ({})", count(t.prompt_tok), count(t.cached_tok), pct(t.cached_tok, t.cached_tok + t.prompt_tok))
                    .into(),
                if own_line { "".into() } else { format!("  {wait}").into() },
            ],
        ),
        row(
            "written",
            vec![
                format!("{} t/s", avg(t.gen_tok, t.gen_ms)).fg(GEN).bold(),
                format!("  {} tokens  drafts accepted {}", count(t.gen_tok), pct(t.accepted, t.drafted)).into(),
            ],
        ),
    ];
    if let Some(m) = &s.metrics {
        let g = |k: &str| m.get(k).copied().unwrap_or(0.0) as u64;
        lines.push(row(
            "metrics",
            vec![
                format!(
                    "since start: {} read, {} from the cache, {} written, {} waiting now",
                    count(g("prompt_tokens_total")),
                    count(g("prompt_tokens_cached_total")),
                    count(g("tokens_predicted_total")),
                    g("requests_deferred")
                )
                .fg(DIM),
            ],
        ));
    } else {
        lines.push(row("", vec!["counted from the part of the log that was read".fg(DIM)]));
    }
    if own_line {
        lines.insert(2, row("", vec![wait.into()]));
    }
    f.render_widget(Paragraph::new(lines).block(panel("Totals".bold(), top.width)), top);

    let n = s.active.len() + s.done.len();
    let vis = body.height.saturating_sub(3) as usize;
    app.page = vis;
    app.scroll[1] = app.scroll[1].min(n.saturating_sub(vis));
    let from = app.scroll[1];
    let b = panel(vec!["Requests".bold(), position(from, vis, n)], body.width);
    if n == 0 {
        return f.render_widget(no_requests(s).block(b), body);
    }
    let it = s.active.iter().chain(s.done.iter().rev()).skip(from).take(vis);
    f.render_widget(request_table(it, body.width).block(b), body);
    app.bar = draw_bar(f, body, 1, from, vis, n);
}

pub fn position(from: usize, vis: usize, n: usize) -> Span<'static> {
    if n == 0 { "".into() } else { format!("  {}–{} of {n}", from + 1, (from + vis).min(n)).fg(DIM) }
}

// ---------------------------------------------------------------- log

fn draw_log(f: &mut Frame, a: Rect, app: &mut App, i: usize) {
    let s = &app.view.servers[i];
    let q = app.search.to_lowercase();
    let lines: Vec<&LogLine> = s
        .log_lines
        .iter()
        .rev()
        .filter(|l| !app.problems_only || l.level == 'W' || l.level == 'E')
        .filter(|l| q.is_empty() || l.text.to_lowercase().contains(&q))
        .collect();
    let vis = a.height.saturating_sub(2) as usize;
    app.page = vis;
    app.scroll[2] = app.scroll[2].min(lines.len().saturating_sub(vis));
    let from = app.scroll[2];
    let mut t = vec![
        "Log, newest first".bold(),
        position(from, vis, lines.len()),
        format!("  {} warnings", s.warnings).fg(if s.warnings > 0 { WARN } else { DIM }),
        format!("  {} errors", s.errors).fg(if s.errors > 0 { BAD } else { DIM }),
    ];
    if app.problems_only {
        t.push("  problems only".fg(WARN));
    }
    if !app.search.is_empty() {
        t.push(format!("  \"{}\"", app.search).fg(WARN));
    }
    // the text is behind the time of day
    let room = a.width.saturating_sub(12) as usize;
    let most = lines.iter().skip(from).take(vis).map(|l| Span::raw(l.text.as_str()).width()).max().unwrap_or(0).saturating_sub(room);
    let x = app.side.min(most);
    app.side_most = most;
    let out: Vec<Line> = lines
        .iter()
        .skip(from)
        .take(vis)
        .map(|l| {
            let c = match l.level {
                'E' => BAD,
                'W' => WARN,
                'D' => DIM,
                _ => Color::Reset,
            };
            Line::from(vec![format!(" {:<8} ", l.at.map_or(String::new(), clock)).fg(DIM), Span::raw(l.text.chars().skip(x).collect::<String>()).fg(c)])
        })
        // what goes on behind the border, as in the Live tab
        .map(|l| cut_line(l, room + 10, "›".fg(WARN)))
        .collect();
    let mut b = panel(t, a.width).title_bottom(Line::from(format!(" {} ", s.log_source)).fg(DIM));
    if most > 0 {
        let l = Line::from(format!(" ◀ column {} ▶ ", x + 1)).fg(DIM);
        app.sign = sign_at(a, &l);
        b = b.title_bottom(l.right_aligned());
    }
    let n = lines.len();
    f.render_widget(Paragraph::new(out).block(b), a);
    app.bar = draw_bar(f, a, 0, from, vis, n);
}

// ---------------------------------------------------------------- config

fn tips(app: &App, i: usize) -> Vec<Tip> {
    let s = &app.view.servers[i];
    let setup = Setup::of(&s.info, &s.props, model_name(&s.info, &s.props));
    let slot = s.slots.first().map(|x| x.n_ctx).filter(|&n| n > 0);
    // an alias can stand for several files
    let file = |s: &Setup| s.flags.first().filter(|f| f.ends_with(".gguf")).cloned();
    let on = hardware(&app.view, s);
    let known = s.info.pid.or(s.info.far_pid).is_some();
    let free = on.gpus.iter().filter(|g| g.mem_total > 0).map(|g| g.mem_total.saturating_sub(g.mem_used)).max();
    advice::advice(&Facts {
        args: &s.info.args,
        env: &s.info.env,
        n_ctx: slot.or(s.props["default_generation_settings"]["n_ctx"].as_u64()).unwrap_or(0),
        slots: s.props["total_slots"].as_u64().unwrap_or(s.slots.len() as u64),
        here: app.view.past.iter().find(|g| g.setup == setup),
        others: app.view.past.iter().filter(|g| g.setup != setup && g.setup.model == setup.model && file(&g.setup) == file(&setup)).collect(),
        done: s.done.iter().collect(),
        offloaded: s.offloaded,
        // while it loads the memory is not in use yet
        vram_free: free.filter(|_| known && s.health == Health::Ok),
        swap: s.proc.as_ref().map_or(0, |p| p.swap),
        waits: app.book.waits(&s.info.place(), app.view.now),
        starts: app.view.starts.as_ref().filter(|_| s.info.pid.is_some()),
        file: server::arg(&s.info.args, &["-m", "--model"]).map_or(String::new(), starts::name),
        no_log: known && s.log_source.starts_with("none"),
    })
}

/// What to change, and in one line what fits.
fn tip_lines(tips: &[Tip], w: usize) -> Vec<Line<'static>> {
    let mut l: Vec<Line> = vec![];
    for t in tips.iter().filter(|t| t.level != Level::Good) {
        let c = if t.level == Level::Bad { BAD } else { WARN };
        let mut v = vec![if t.level == Level::Bad { " ▲ " } else { " ➜ " }.fg(c).bold(), t.text.clone().bold()];
        if t.text.width() + t.why.width() + 6 > w {
            // the reason goes on the next line
            l.push(fitted(v, w));
            l.push(fitted(format!("   {}", t.why).fg(DIM), w));
        } else {
            v.push(format!("  {}", t.why).fg(DIM));
            l.push(v.into());
        }
    }
    for t in tips.iter().filter(|t| t.level == Level::Good) {
        l.push(fitted(vec![" ✔ ".fg(OK).bold(), format!("{:<8}", t.text).into(), format!(" {}", t.why).fg(DIM)], w));
    }
    if l.is_empty() {
        l.push(" Not enough requests yet to say something about the settings".fg(DIM).into());
    }
    l
}

fn draw_tips(f: &mut Frame, a: Rect, l: Vec<Line>, hidden: usize) {
    let mut t = vec!["Advice".bold(), "  from what was measured here".fg(DIM)];
    if hidden > 0 {
        t.push(format!("  {hidden} more in a larger window").fg(WARN));
    }
    f.render_widget(Paragraph::new(l).block(panel(t, a.width)), a);
}

fn draw_config(f: &mut Frame, a: Rect, app: &mut App, i: usize) {
    let t = tip_lines(&tips(app, i), a.width.saturating_sub(2) as usize);
    let want = t.len() as u16 + 2;
    let h = if a.height >= 12 { want.min(a.height / 2) } else { 0 };
    let [top, a] = Layout::vertical([Constraint::Length(h), Constraint::Min(0)]).areas(a);
    if h > 0 {
        draw_tips(f, top, t, (want - h) as usize);
    }
    let s = &app.view.servers[i];
    let head = |t: &str| Line::from(format!(" {t}").bold());
    let two = a.width >= 120 && !s.info.args.is_empty();
    let room = (if two { a.width / 2 } else { a.width } as usize).saturating_sub(35).max(10);
    // long values go on over several lines
    let kv = |k: &str, v: String| -> Vec<Line<'static>> {
        if v.is_empty() {
            return vec![Line::from(vec![format!("  {k:<28} ").fg(DIM), if k.starts_with('-') { "(set)" } else { "(empty)" }.fg(DIM)])];
        }
        let name = |i: usize| format!("  {:<28} ", if i == 0 { k } else { "" }).fg(DIM);
        in_parts(&v, room).into_iter().enumerate().map(|(i, p)| Line::from(vec![name(i), p.into()])).collect()
    };
    let mut left = vec![];
    if let Some(p) = s.info.args.first() {
        left.push(head("Command line"));
        left.extend(kv("program", crate::logs::sanitize(p)));
        left.extend(flags(&s.info.args[1..]).into_iter().flat_map(|(k, v)| kv(&k, v)));
        left.push("".into());
    }
    if !s.info.env.is_empty() {
        left.push(head("Environment"));
        left.extend(s.info.env.iter().flat_map(|(k, v)| kv(k, if server::is_secret(k) { "(hidden)".into() } else { crate::logs::sanitize(v) })));
    }
    let mut right = vec![];
    if !s.models.is_empty() {
        right.push(head("Models of the router"));
        right.extend(s.models.iter().flat_map(|(m, st)| kv(&crate::logs::sanitize(m), st.clone())));
        right.push("".into());
    }
    if let Some(o) = s.props.as_object() {
        right.push(head("Server"));
        for (k, v) in o {
            if !["chat_template", "default_generation_settings", "chat_template_caps", "ui_settings", "webui_settings", "media_marker"].contains(&k.as_str())
                && !v.is_null()
            {
                right.extend(kv(k, show(v)));
            }
        }
        right.push("".into());
        if let Some(p) = o.get("default_generation_settings").and_then(|d| d["params"].as_object()) {
            right.push(head("Default sampling"));
            right.extend(p.iter().flat_map(|(k, v)| kv(k, show(v))));
            right.push("".into());
        }
        if let Some(p) = o.get("chat_template_caps").and_then(|d| d.as_object()) {
            right.push(head("Chat template"));
            right.extend(p.iter().flat_map(|(k, v)| kv(k, show(v))));
        }
    }
    let vis = a.height.saturating_sub(2) as usize;
    app.page = vis;
    let draw = |f: &mut Frame, r: Rect, t: &str, l: Vec<Line<'static>>, from: usize| {
        let from = from.min(l.len().saturating_sub(vis));
        let title = vec![t.to_string().bold(), position(from, vis, l.len())];
        f.render_widget(Paragraph::new(l.into_iter().skip(from).take(vis).collect::<Vec<_>>()).block(panel(title, r.width)), r);
    };
    let rows = if two { left.len().max(right.len()) } else { left.len() + 1 + right.len() };
    if two {
        app.scroll[3] = app.scroll[3].min(left.len().max(right.len()).saturating_sub(vis));
        let [l, r] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(a);
        draw(f, l, "Started with", left, app.scroll[3]);
        draw(f, r, "Reported by the server", right, app.scroll[3]);
    } else {
        left.push("".into());
        left.extend(right);
        app.scroll[3] = app.scroll[3].min(left.len().saturating_sub(vis));
        draw(f, a, "Config", left, app.scroll[3]);
    }
    app.bar = draw_bar(f, a, 0, app.scroll[3], vis, rows);
}

/// A long value over several lines: a path breaks behind a `/`, a name behind another sign.
fn in_parts(v: &str, room: usize) -> Vec<String> {
    let v: Vec<char> = v.chars().collect();
    let (mut out, mut at) = (vec![], 0);
    while v.len() - at > room {
        let part = &v[at..at + room];
        let behind = |signs: &[char], least: usize| part.iter().rposition(|c| signs.contains(c)).map(|i| i + 1).filter(|&i| i >= least);
        let n = behind(&[' ', '/'], room / 3).or_else(|| behind(&['-', '_', ',', '.', ';', '='], room / 2)).unwrap_or(room);
        out.push(part[..n].iter().collect());
        at += n;
    }
    out.push(v[at..].iter().collect());
    out
}

fn secret_flag(k: &str) -> bool {
    server::is_secret(k) || k == "-hft"
}

pub fn flags(args: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for a in args {
        // a key may start with a dash, it is still the value of the flag before it
        let is_value = out.last().is_some_and(|(k, v)| v.is_empty() && secret_flag(k));
        let is_flag = !is_value && a.starts_with('-') && !a[1..].starts_with(|c: char| c.is_ascii_digit() || c == '.');
        if let (true, Some((k, v))) = (is_flag, a.split_once('=')) {
            out.push((k.into(), v.into()));
        } else if is_flag || out.is_empty() {
            out.push((a.clone(), String::new()));
        } else {
            let v = &mut out.last_mut().unwrap().1;
            if !v.is_empty() {
                v.push(' ');
            }
            v.push_str(a);
        }
    }
    for (k, v) in &mut out {
        *v = if secret_flag(k) { "(hidden)".into() } else { crate::logs::sanitize(v) };
        *k = crate::logs::sanitize(k);
    }
    out
}

fn show(v: &Value) -> String {
    let t = match v {
        Value::String(s) => s.clone(),
        // 0.949999988 is a 32-bit 0.95
        Value::Number(n) if n.is_f64() => (n.as_f64().unwrap() as f32).to_string(),
        Value::Array(a) => a.iter().map(show).collect::<Vec<_>>().join(", "),
        Value::Object(o) => o.iter().map(|(k, v)| format!("{k} {}", show(v))).collect::<Vec<_>>().join(", "),
        _ => v.to_string(),
    };
    crate::logs::sanitize(&t)
}

// ---------------------------------------------------------------- problems

fn alerts(v: &View, s: &ServerView) -> Vec<(Color, String)> {
    let mut a = vec![];
    let m = hardware(v, s);
    if let Some(Err(why)) = &s.machine {
        a.push((WARN, why.clone()));
    }
    match &s.health {
        Health::Stopped => a.push((BAD, format!("the server process ended {} ago", dur(s.in_state)))),
        Health::Unreachable(e) => a.push((BAD, format!("no answer over HTTP: {e}"))),
        Health::Loading if s.in_state > 300.0 => a.push((WARN, format!("still loading after {}", dur(s.in_state)))),
        _ => {}
    }
    for g in &m.gpus {
        if let Some((t, true)) = g.throttle {
            a.push((BAD, format!("{} slows down: {t}", g.name)));
        }
        if let Some(t) = g.temp.filter(|&t| t >= 88) {
            a.push((BAD, format!("{} is at {t}°C", g.name)));
        }
        if g.mem_total > 0 && g.mem_total.saturating_sub(g.mem_used) < 150 << 20 {
            a.push((WARN, format!("only {} of VRAM free", bytes(g.mem_total.saturating_sub(g.mem_used)))));
        }
    }
    for x in s.slots.iter().filter(|x| x.n_ctx > 0 && x.tokens as f64 > 0.95 * x.n_ctx as f64) {
        a.push((WARN, format!("slot {}: context is {:.0}% full", x.id, x.tokens as f64 * 100.0 / x.n_ctx as f64)));
    }
    if s.done.back().is_some_and(|r| r.truncated) {
        a.push((WARN, "the last request was truncated: it did not fit the context".into()));
    }
    if let Some(d) = s.metrics.as_ref().and_then(|m| m.get("requests_deferred")).filter(|&&d| d > 0.0) {
        a.push((WARN, if *d < 1.5 { "1 request waits for a free slot".into() } else { format!("{d:.0} requests wait for a free slot") }));
    }
    if let Some(p) = s.proc.as_ref().filter(|p| p.swap > 256 << 20) {
        a.push((WARN, format!("{} of the server is in swap", bytes(p.swap))));
    }
    if m.sys.mem_total > 0 && (m.sys.mem_avail as f64) < 0.05 * m.sys.mem_total as f64 {
        a.push((BAD, format!("only {} of RAM available", bytes(m.sys.mem_avail))));
    }
    if let Some(e) = s.last_error.as_ref().filter(|e| e.at.is_some_and(|t| v.now - t < 300.0)) {
        a.push((BAD, format!("log: {}", e.text)));
    }
    a.sort_by_key(|x| x.0 != BAD);
    a
}

// ---------------------------------------------------------------- numbers

pub fn speed(v: f64) -> String {
    if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") }
}

pub fn count(n: u64) -> String {
    match n {
        0..=9999 => n.to_string(),
        10_000..=999_949 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

fn bytes(b: u64) -> String {
    let m = b as f64 / 1048576.0;
    if m >= 1024.0 {
        format!("{:.1} GiB", m / 1024.0)
    } else if m >= 10.0 || m == 0.0 {
        format!("{m:.0} MiB")
    } else {
        format!("{m:.1} MiB")
    }
}

fn of(a: u64, b: u64) -> String {
    format!("{:.1}/{:.1} GiB", a as f64 / 1073741824.0, b as f64 / 1073741824.0)
}

pub fn dur(s: f64) -> String {
    let s = s.max(0.0);
    let n = s as u64;
    match n {
        0..=9 if s.fract() > 0.001 => format!("{s:.1}s"),
        0..=59 => format!("{n}s"),
        60..=3599 => format!("{}m{:02}s", n / 60, n % 60),
        3600..=86399 => format!("{}h{:02}m", n / 3600, n % 3600 / 60),
        _ => format!("{}d{:02}h", n / 86400, n % 86400 / 3600),
    }
}

fn local(t: f64) -> Option<libc::tm> {
    let t = t as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    (!unsafe { libc::localtime_r(&t, &mut tm) }.is_null()).then_some(tm)
}

/// Local time of day.
pub fn clock(t: f64) -> String {
    local(t).map_or(String::new(), |t| format!("{:02}:{:02}:{:02}", t.tm_hour, t.tm_min, t.tm_sec))
}

/// Local date.
pub fn day(t: f64) -> String {
    local(t).map_or(String::new(), |t| format!("{}-{:02}-{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logs::{LogState, tests::FULL};

    fn app() -> App {
        let mut log = LogState::new(Some(1000.0));
        FULL.lines().for_each(|l| log.feed(l, 0.0));
        log.feed("46.40.000.000 E srv  bad thing", 0.0);
        log.feed("46.41.000.000 I slot launch_slot_: id  0 | task 9 | processing task, is_child = 0", 0.0);
        log.feed(
            "46.42.000.000 I slot print_timing: id  0 | task 9 | prompt processing, n_tokens = 100, progress = 0.25, t = 1.0 s / 640.5 tokens per second",
            0.0,
        );
        let s = ServerView {
            info: Info {
                key: "k".into(),
                pid: Some(1),
                base: Some("http://127.0.0.1:1".into()),
                args: ["llama-server", "-m", "/x/M-Q4-00001-of-00002.gguf", "--api-key", "hunter2", "--temp", "-1"].map(String::from).to_vec(),
                env: vec![("HF_TOKEN".into(), "hunter3".into())],
                start: Some(1000.0),
                ..Default::default()
            },
            health: Health::Ok,
            in_state: 1.0,
            props: serde_json::json!({"total_slots": 1, "default_generation_settings": {"params": {"top_p": 0.949999988079071}}}),
            models: vec![],
            slots: vec![Slot { task: 9, busy: true, n_ctx: 1000, tokens: 970, processed: 100, ..Default::default() }],
            slots_note: None,
            metrics: None,
            log_source: "test".into(),
            log_lines: log.lines.clone(),
            active: log.active.values().cloned().collect(),
            done: log.done.clone(),
            totals: log.totals.clone(),
            warnings: log.warnings,
            errors: log.errors,
            last_error: log.last_error.clone(),
            proc: Some(Proc::default()),
            gen_hist: (0..300).map(|x| x as f32).collect(),
            prompt_hist: VecDeque::new(),
            machine: None,
            offloaded: None,
        };
        let mut a = App::new(0, 1.0, None);
        a.view = View {
            servers: vec![s],
            note: Note::On,
            machine: Machine {
                gpus: vec![crate::gpu::Gpu { name: "RTX".into(), util: 50, mem_used: 1 << 32, mem_total: 1 << 33, ..Default::default() }],
                ..Default::default()
            },
            now: 1000.0 + 2805.0,
            ..Default::default()
        };
        a.selected = Some("k".into());
        a
    }

    /// With requests to look at, and a history.
    fn full_app() -> App {
        use crate::cache::{Change, Why};
        use crate::tap::{Usage, tests::talk};
        let mut a = app();
        let ask = |id, sys: &str| {
            let p = vec![("tools", "{}".repeat(500)), ("system", sys.into()), ("user", format!("see\n{}k", crate::pics::MARK))];
            let mut t = (*talk(id, vec![(Kind::Thinking, "hm".into()), (Kind::Answer, format!("answer {id}"))], p, End::Done)).clone();
            t.usage = Some(Usage { cached: 1000, read: 3000, read_ms: 1500.0, wrote: 20, wrote_ms: 400.0 });
            t
        };
        let first = ask(1, "It is 12:01.");
        let mut second = ask(2, "It is 12:02.");
        let why = Why::Changed { msg: 1, role: "system".into(), at: 10, was: "It is 12:01.".into(), now: "It is 12:02.".into() };
        second.change = Some(Change { since: 1.0, why, same: 1010, all: 9000 });
        a.view.talks = vec![Arc::new(first), Arc::new(second)];
        let mut h = crate::history::History::open(None, true);
        for (i, (flag, ms)) in [("-ngl 80", 4000.0), ("-ngl 99", 2000.0)].into_iter().enumerate() {
            let setup = crate::history::Setup { model: "M".into(), build: "b1".into(), flags: vec!["-c 4096".into(), flag.into()] };
            h.add(
                "k",
                &setup,
                &[Req { task: i as i64, end: Some(3000.0 + i as f64), prompt_tok: 500, prompt_ms: 100.0, gen_tok: 100, gen_ms: ms, ..Default::default() }],
            );
        }
        (a.view.past, a.view.place) = (h.groups(&Default::default(), &Pick::All), h.place());
        let mut book = Book::default();
        book.update("k", "", a.view.talks.iter(), &[], true, a.view.now);
        a.book = book;
        let start = |at: f64, idle| Start { pid: 1, model: "M-Q4".into(), at, ready: Some(at + 20.0), last: Some(at + 50.0), stop: Some(at + 50.0 + idle) };
        a.view.starts = starts::report(&[0.0, 1000.0, 2000.0, 3000.0, 4000.0].map(|t| start(t, 300.0)), 4800.0);
        a
    }

    #[test]
    fn the_context_tab() {
        let mut a = full_app();
        press(&mut a, "6");
        let t = to_text(&mut a, 140, 40);
        for x in [
            "tool descriptions",
            "system prompt",
            "1 picture",
            "from the cache 1000",
            "read 3000 in 1.5s",
            "changed at character 11",
            "It is 12:01.",
            "It is 12:02.",
            "of 1000 tokens",
        ] {
            assert!(t.contains(x), "{x} is missing:\n{t}");
        }
        press(&mut a, "j");
        assert_eq!((a.scroll[CONTEXT], a.chosen), (1, Some(1)));
        assert!(to_text(&mut a, 140, 40).contains("nothing to compare"));
        press(&mut a, "jjk");
        assert_eq!((a.scroll[CONTEXT], a.chosen), (0, None));
        // by the mouse
        let t = to_text(&mut a, 140, 40);
        let y = t.lines().position(|l| l.contains("first request")).unwrap();
        mouse(&mut a, MouseEventKind::Down(MouseButton::Left), 45, y as u16);
        assert_eq!(a.chosen, Some(1));
        a.view.talks.clear();
        a.view.note = Note::NeedsGrant("/x".into());
        assert!(to_text(&mut a, 140, 40).contains("setcap"));
    }

    #[test]
    fn the_tree_filters_the_tabs() {
        let mut a = full_app();
        let who = |h: &str, id: &str, parent: Option<&str>| crate::who::Who {
            harness: h.into(),
            id: id.into(),
            parent: parent.map(String::from),
            ..Default::default()
        };
        let m = |n: u64, w| {
            let mut t = crate::tap::tests::talk(n, vec![(Kind::Answer, format!("answer number {n}"))], vec![("user", format!("question {n}"))], End::Done);
            Arc::make_mut(&mut t).who = w;
            t
        };
        let talks = [m(11, who("Codex", "a", None)), m(12, who("Codex", "b", Some("a"))), m(13, who("Kilo", "c", None))];
        let mut book = Book::default();
        book.update("k", "", talks.iter(), &[], true, a.view.now);
        a.book = book;
        a.look_again();
        press(&mut a, "5");
        // what `take_talks` does with a real server
        let see = |a: &mut App| {
            a.view.talks = talks.iter().filter(|t| a.sides[0].tree.covers(&a.sides[0].pick, &t.who)).cloned().collect();
            a.all_talks = 3;
            a.advance(HashMap::new());
            let t = to_text(a, 150, 40);
            let n: Vec<u32> = (11..14).filter(|n| t.contains(&format!("answer number {n}"))).collect();
            (n, t)
        };
        let (n, t) = see(&mut a);
        assert!(n == [11, 12, 13] && t.contains("Whole system") && t.contains("question 12"), "{t}");
        press(&mut a, "tj");
        let (n, t) = see(&mut a);
        assert!(n == [11, 12] && t.contains("only Codex"), "{t}");
        press(&mut a, "jj");
        assert_eq!(see(&mut a).0, [11]);
        press(&mut a, "j");
        assert_eq!(see(&mut a).0, [12]);
        // the keys belong to the text again, and the other tabs show the same part
        press(&mut a, "\n8");
        assert!(!a.in_tree && a.book.runs().len() == 1);
        press(&mut a, "t");
        press(&mut a, "gT");
        assert!(a.in_tree && a.tab == PAST);
        a.in_tree = false;
        a.tab = LIVE;
        let y = see(&mut a).1.lines().position(|l| l.contains("Kilo")).unwrap() as u16;
        mouse(&mut a, MouseEventKind::Down(MouseButton::Left), 6, y);
        assert_eq!(see(&mut a).0, [13]);
        // without the tree the title still says that something is left out
        press(&mut a, "T");
        let t = see(&mut a).1;
        assert!(!t.contains("Whole system") && t.contains("only Kilo"), "{t}");
        // text that is gone
        a.view.talks.clear();
        assert!(to_text(&mut a, 150, 40).contains("not kept any more"));
        // narrow: only while it is used
        press(&mut a, "T");
        assert!(!to_text(&mut a, 90, 30).contains("Whole system"));
        press(&mut a, "t");
        assert!(to_text(&mut a, 90, 30).contains("Whole system"));
        for (w, h) in [(20, 5), (36, 8), (37, 9), (104, 5)] {
            to_text(&mut a, w, h);
        }
    }

    #[test]
    fn the_history_tab() {
        let mut a = full_app();
        press(&mut a, "7");
        let t = to_text(&mut a, 140, 30);
        for x in ["50.0 t/s (+100%)", "+ -ngl 99", "- -ngl 80", "compared with", "not saved to a file"] {
            assert!(t.contains(x), "{x} is missing:\n{t}");
        }
        press(&mut a, "G");
        assert!(to_text(&mut a, 140, 30).contains("25.0 t/s (-50%)"));
        // also without any server
        a.view.servers.clear();
        assert!(to_text(&mut a, 140, 30).contains("25.0 t/s"));
    }

    #[test]
    fn the_runs_tab() {
        let mut a = full_app();
        press(&mut a, "8");
        let t = to_text(&mut a, 170, 40);
        for x in ["where the time went", " see ", "oh-my-pi", "Timeline", "request 1", "1000 from the cache", "answer"] {
            assert!(t.contains(x), "{x} is missing:\n{t}");
        }
        press(&mut a, "j");
        assert_eq!(a.scroll[RUNS], 1);
        assert!(a.run.is_some());
        press(&mut a, "}}{");
        press(&mut a, "\n");
        assert_eq!(a.tab, LIVE);
        press(&mut a, "8gg");
        assert_eq!((a.scroll[RUNS], a.run), (0, None));
        // by the mouse: a run, then its request, twice to open it
        let t = to_text(&mut a, 140, 40);
        let y = t.lines().position(|l| l.contains("answer ")).unwrap() as u16;
        mouse(&mut a, MouseEventKind::Down(MouseButton::Left), 45, 6);
        assert_eq!(a.scroll[RUNS], 1);
        to_text(&mut a, 140, 40);
        mouse(&mut a, MouseEventKind::Down(MouseButton::Left), 45, y);
        assert!(a.step.is_some() && a.tab == RUNS);
        to_text(&mut a, 140, 40);
        mouse(&mut a, MouseEventKind::Down(MouseButton::Left), 45, y);
        assert_eq!(a.tab, LIVE);
        press(&mut a, "8");
        a.view.talks.clear();
        press(&mut a, "\n");
        assert!(a.tab == RUNS && to_text(&mut a, 140, 40).contains("not there"));
        a.book = Book::default();
        assert!(to_text(&mut a, 140, 40).contains("No request yet"));
    }

    #[test]
    fn advice_and_starts() {
        let mut a = full_app();
        press(&mut a, "4");
        assert!(to_text(&mut a, 140, 40).contains("Let it stay for 30m without work instead of 5m00s"));
        a.view.starts = None;
        assert!(to_text(&mut a, 140, 40).contains("Not enough requests yet"));
        let mut a = full_app();
        press(&mut a, "7");
        for w in [140, 90] {
            let t = to_text(&mut a, w, 40);
            assert!(t.contains("5 starts") && t.contains("20s each"), "{t}");
        }
    }

    #[test]
    fn messages_at_the_bottom() {
        let mut a = full_app();
        press(&mut a, "5");
        to_text(&mut a, 140, 30);
        press(&mut a, "c");
        assert!(to_text(&mut a, 140, 30).contains("There is no code here"));
        press(&mut a, "a");
        assert!(a.watch.on && to_text(&mut a, 140, 30).contains("Notifications are on"));
        a.flash.as_mut().unwrap().2 -= FLASH * 2;
        assert!(to_text(&mut a, 140, 30).contains("copy code"));
        a.loops.insert(("k".into(), 2), "the same words".into());
        assert!(to_text(&mut a, 140, 30).contains("repeat itself: the same words"));
    }

    #[test]
    fn the_head_fits() {
        for (w, last) in [(120, " 8 Runs "), (84, " 8Runs "), (60, " 8 ")] {
            let t = to_text(&mut full_app(), w, 30);
            assert!(t.lines().next().unwrap().contains(last.trim_end()), "{t}");
        }
    }

    #[test]
    fn what_does_not_fit_says_so() {
        let l = || Line::from(vec!["abc".bold(), "def".fg(DIM)]);
        let of = |w| fitted(l(), w).to_string();
        assert_eq!([6, 5, 4, 3, 1, 0].map(of), ["abcdef", "abcd…", "abc…", "ab…", "…", ""]);
        assert_eq!(fitted("日本語", 5).to_string(), "日本…");
        assert_eq!(in_parts("/home/me/models/a-long-name.gguf", 20), ["/home/me/models/", "a-long-name.gguf"]);
        assert_eq!(in_parts("a-name-without-a-folder", 12), ["a-name-", "without-a-", "folder"]);
        assert_eq!(in_parts("", 9), [""]);
        assert_eq!(show(&serde_json::json!({"audio": false, "vision": true})), "audio false, vision true");
    }

    /// The headings of the tables are whole at every width, or not there.
    #[test]
    fn columns_are_whole_or_gone() {
        let known = "start task prompt cached t/s wait written thinking drafts context total result slot state progress time requests read write model \
            last used server program tools took where the went compared with before";
        let (mut two, _shared) = two_servers();
        for w in 70..170 {
            for tab in [0, 1, PAST, RUNS] {
                for a in [&mut full_app(), &mut two] {
                    a.tab = tab;
                    let t = to_text(a, w, 50);
                    for l in t.lines().filter(|l| ["│start ", "│slot ", "│model "].iter().any(|h| l.contains(h))) {
                        let l = l.rsplit_once("││").map_or(l, |x| x.1);
                        let bad = l.trim_matches(['│', '█', ' ']).split_whitespace().find(|x| !known.split_whitespace().any(|k| k == *x));
                        assert_eq!(bad, None, "{w} columns, tab {tab}:\n{t}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_chosen_row_has_one_colour() {
        let mut a = full_app();
        for tab in [CONTEXT, PAST] {
            a.tab = tab;
            let mut t = Terminal::new(ratatui::backend::TestBackend::new(150, 40)).unwrap();
            t.draw(|f| draw(f, &mut a)).unwrap();
            let b = t.backend().buffer();
            let turned = |y: u16| (37..150).filter(|&x| b[(x, y)].modifier.contains(Modifier::REVERSED)).map(|x| b[(x, y)].fg).collect::<Vec<_>>();
            let rows: Vec<Vec<Color>> = (4..39).map(turned).filter(|r| r.len() > 20).collect();
            assert!(rows.len() == 1 && rows[0].iter().all(|c| *c == Color::Reset), "{tab}: {rows:?}");
        }
    }

    #[test]
    fn a_small_window_shows_every_kind() {
        let mut a = full_app();
        press(&mut a, "6");
        to_text(&mut a, 80, 24);
        press(&mut a, "j");
        let t = to_text(&mut a, 80, 24);
        for x in ["tool descriptions", "system prompt", "1 picture ", "nothing to compare"] {
            assert!(t.contains(x), "{x} is missing:\n{t}");
        }
    }

    #[test]
    fn the_help_scrolls() {
        let mut a = full_app();
        press(&mut a, "?");
        assert!(!to_text(&mut a, 80, 24).contains("It only watches"));
        for _ in 0..40 {
            press(&mut a, "j");
        }
        assert!(to_text(&mut a, 80, 24).contains("It only watches"));
        press(&mut a, "x");
        assert!(a.help.is_none());
    }

    #[test]
    fn every_tab_at_every_size() {
        for tab in 0..TABS.len() {
            for w in [1, 5, 20, 60, 99, 100, 119, 120, 200] {
                for h in [1, 2, 4, 8, 15, 24, 50] {
                    let mut a = full_app();
                    a.tab = tab;
                    a.scroll = [usize::MAX / 2; 8];
                    to_text(&mut a, w, h);
                    a.help = Some(usize::MAX / 2);
                    a.view.servers.clear();
                    to_text(&mut a, w, h);
                }
            }
        }
    }

    #[test]
    fn overview_shows_the_work() {
        let t = to_text(&mut app(), 140, 45);
        for x in ["M-Q4", "working", "prompt", "25%", "640", "59.7", "context is 97% full", "log: srv  bad thing", "39.6k"] {
            assert!(t.contains(x), "{x} is missing:\n{t}");
        }
    }

    #[test]
    fn secrets_stay_hidden() {
        let mut a = app();
        a.tab = 3;
        let t = to_text(&mut a, 160, 60);
        assert!(!t.contains("hunter") && t.contains("(hidden)"), "{t}");
        assert!(t.contains("0.95") && t.contains("--temp"));
    }

    #[test]
    fn a_key_with_a_dash_stays_hidden() {
        let f = flags(&["--api-key", "-hunter", "-hft", "--hunter", "-c", "9"].map(String::from));
        let f: Vec<_> = f.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(f, [("--api-key", "(hidden)"), ("-hft", "(hidden)"), ("-c", "9")]);
    }

    #[test]
    fn a_missing_key_is_not_idle() {
        let mut a = app();
        let s = &mut a.view.servers[0];
        (s.props, s.slots, s.active) = (Value::Null, vec![], vec![]);
        assert_eq!(state(s).0, "no access");
    }

    #[test]
    fn chart_columns() {
        let h: VecDeque<f32> = [0.0, 2.0, 4.0, 0.0, 0.0, 0.0, 9.0].into();
        assert_eq!(columns(&h, 10, 3), [3.0, 0.0, 9.0]);
        assert_eq!(columns(&h, 2, 1), [0.0, 9.0]);
        assert!(columns(&VecDeque::new(), 5, 3).is_empty());
    }

    #[test]
    fn number_forms() {
        assert_eq!((dur(5.0), dur(0.41), dur(75.0), dur(90000.0)), ("5s".into(), "0.4s".into(), "1m15s".into(), "1d01h".into()));
        assert_eq!((count(999), count(140_032), count(1_048_576)), ("999".into(), "140.0k".into(), "1.05M".into()));
        assert_eq!(short_model("qwen4-35b-a3b"), "qwen4-35b-a3b");
    }

    fn press(a: &mut App, keys: &str) -> bool {
        let sh = Mutex::new(Shared::default());
        let mut quit = false;
        let mut ctrl = false;
        for c in keys.chars() {
            if c == '^' {
                ctrl = true;
                continue;
            }
            let code = match c {
                '\n' => KeyCode::Enter,
                '\x1b' => KeyCode::Esc,
                c => KeyCode::Char(c),
            };
            quit |= a.key(KeyEvent::new(code, if ctrl { KeyModifiers::CONTROL } else { KeyModifiers::NONE }), &sh);
            ctrl = false;
        }
        quit
    }

    #[test]
    fn vim_keys() {
        let mut a = app();
        press(&mut a, "gt");
        assert_eq!(a.tab, 1);
        press(&mut a, "gTgT");
        assert_eq!(a.tab, 7);
        press(&mut a, "3");
        (a.page, a.scroll[2]) = (20, 0);
        for (keys, at) in [
            ("jjj", 3),
            ("k", 2),
            ("^d", 12),
            ("^u^u", 0),
            ("^f", 18),
            ("^e^e^y", 19),
            ("^b", 1),
            ("G", usize::MAX / 2),
            ("gg", 0),
            // a pair that is none: the second key counts, and Esc takes the first back
            ("gj", 1),
            ("g\x1bg", 1),
            ("g", 0),
            ("{}[[]]nN^z^r", 0),
        ] {
            assert!(!press(&mut a, keys));
            assert_eq!(a.scroll[2], at, "{keys}");
        }
        assert_eq!((a.tab, a.zoom), (2, 0));
        // while a search is typed they are letters
        press(&mut a, "/jgG\n");
        assert_eq!((a.search.as_str(), a.typing), ("jgG", false));
        assert!(press(&mut a, "q"));
    }

    #[test]
    fn h_and_l_switch_the_server() {
        let mut a = app();
        let mut other = app().view.servers.remove(0);
        other.info.key = "k2".into();
        a.view.servers.push(other);
        press(&mut a, "l");
        assert_eq!(a.selected.as_deref(), Some("k2"));
        press(&mut a, "h");
        assert_eq!((a.selected.as_deref(), a.help), (Some("k"), None));
    }

    /// Two servers, each with a request of the same session.
    fn two_servers() -> (App, Mutex<Shared>) {
        let mut a = app();
        let shared = Mutex::new(Shared::default());
        for (n, base) in ["http://127.0.0.1:1", "http://10.0.0.9:2"].into_iter().enumerate() {
            let s = crate::Server::start(Info { key: format!("k{n}"), base: Some(base.into()), ..Default::default() }, Duration::from_secs(9), false);
            s.stop();
            let mut t = crate::tap::tests::talk(n as u64 + 1, vec![(Kind::Answer, format!("answer {n}"))], vec![("user", format!("question {n}"))], End::Done);
            let w = Arc::make_mut(&mut t);
            (w.who.place, w.start) = (base.into(), 5.0 - n as f64);
            s.tap.lock().unwrap().talks.push_back(t);
            shared.lock().unwrap().servers.push(s);
        }
        a.tab = LIVE;
        a.update(&shared);
        a.update_live(&shared);
        (a, shared)
    }

    #[test]
    fn several_servers_together() {
        let (mut a, shared) = two_servers();
        let ids = |a: &App| a.view.talks.iter().map(|t| t.id).collect::<Vec<_>>();
        // both, by time
        assert_eq!((ids(&a), a.whole(), a.book.runs().len()), (vec![2, 1], true, 2));
        let t = to_text(&mut a, 150, 40);
        for x in ["All servers", "10.0.0.9:2", "127.0.0.1:1", "all 2 together", "answer 0", "answer 1"] {
            assert!(t.contains(x), "{x} is missing:\n{t}");
        }
        // one after the other, and the tree goes along
        a.switch(true, &shared);
        assert_eq!((ids(&a), a.selected.as_deref(), a.whole()), (vec![1], Some("k0"), false));
        a.switch(true, &shared);
        assert_eq!((ids(&a), a.selected.as_deref(), a.book.runs().len()), (vec![2], Some("k1"), 1));
        assert!(to_text(&mut a, 150, 40).contains("only 10.0.0.9:2"));
        // still so after new data, and in the other tabs
        a.update(&shared);
        a.tab = 0;
        assert_eq!(a.selected.as_deref(), Some("k1"));
        let t = to_text(&mut a, 150, 50);
        assert!(t.contains("Servers") && t.contains("server 2 of 2"), "{t}");
        a.switch(true, &shared);
        a.tab = LIVE;
        a.update_live(&shared);
        assert_eq!((ids(&a), a.selected.as_deref()), (vec![1], Some("k0")));
        a.switch(false, &shared);
        assert_eq!((ids(&a), a.whole()), (vec![2, 1], true));
        a.tab = RUNS;
        assert!(to_text(&mut a, 150, 40).contains("server"));
        // the same session on another server is another one
        let who = |p: &str| crate::who::Who { place: p.into(), harness: "oh-my-pi".into(), id: "s".into(), ..Default::default() };
        let pick = Pick::Node("http://10.0.0.9:2".into(), "s".into());
        let tree = &a.sides[0].tree;
        assert!(tree.covers(&pick, &who("http://10.0.0.9:2")) && !tree.covers(&pick, &who("http://127.0.0.1:1")));
        // one is gone
        shared.lock().unwrap().servers.remove(1);
        a.update(&shared);
        assert!(!a.whole() && a.names().is_empty() && a.selected.as_deref() == Some("k0"));
    }

    #[test]
    fn windows_of_the_live_tab() {
        let (mut a, _shared) = two_servers();
        let title = |a: &mut App, s: &str| {
            let t = to_text(a, 190, 40);
            let (y, l) = t.lines().enumerate().find(|l| l.1.contains(s)).unwrap_or_else(|| panic!("{s} in\n{t}"));
            (l[..l.find(s).unwrap()].chars().count() as u16, y as u16)
        };
        let (left, right) = ((60, 10), (160, 10));
        let t = to_text(&mut a, 190, 40);
        assert!(t.contains("next window") && t.contains("enlarge") && !t.contains("Outline") && a.feed.is_split(), "{t}");
        // the wheel and a click choose the window under them, and the keys go there
        let shown = |a: &App| a.feed.talk(a.talks()).map(|t| t.id);
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut a, down, right.0, right.1);
        let b = shown(&a);
        mouse(&mut a, MouseEventKind::ScrollUp, left.0, left.1);
        assert!(b.is_some() && shown(&a).is_some() && shown(&a) != b);
        press(&mut a, ".");
        assert_eq!(shown(&a), b);
        // to the tree at the left of them, and back
        press(&mut a, "^wh^wh");
        assert!(a.in_tree && shown(&a) != b);
        press(&mut a, "^wl^wl");
        assert!(!a.in_tree && shown(&a) == b);
        // all the room, by key and by mouse
        press(&mut a, "\n");
        let t = to_text(&mut a, 190, 40);
        assert!(a.feed.is_big() && t.contains("all windows") && t.contains("Outline") && t.contains("1 without a window"), "{t}");
        press(&mut a, "\x1b");
        assert!(!a.feed.is_big());
        let (x, y) = title(&mut a, "● finished");
        mouse(&mut a, down, x, y);
        assert!(a.feed.is_big());
        let (x, y) = title(&mut a, "without a window");
        mouse(&mut a, down, x, y + 1);
        to_text(&mut a, 190, 40);
        assert!(a.feed.is_big() && shown(&a) == b);
        // one text for all
        press(&mut a, "v");
        let t = to_text(&mut a, 190, 40);
        assert!(!a.feed.is_split() && t.contains("answer 0") && t.contains("answer 1") && t.contains("v windows"), "{t}");
    }

    #[test]
    fn progress_of_a_server_without_text() {
        let (mut a, shared) = two_servers();
        let show = |a: &mut App| {
            a.update(&shared);
            a.update_live(&shared);
            to_text(a, 150, 40)
        };
        shared.lock().unwrap().servers[0].tap.lock().unwrap().note = Note::On;
        shared.lock().unwrap().servers[1].tap.lock().unwrap().note = Note::Elsewhere;
        let t = show(&mut a);
        assert!(t.contains("answer 0") && t.contains("Slots of 10.0.0.9:2") && !t.contains("cannot be read"), "{t}");
        shared.lock().unwrap().servers[1].tap.lock().unwrap().talks.clear();
        a.show_server(Some(1), &shared);
        let t = show(&mut a);
        assert!(t.contains("do not reach it through your tunnel") && t.contains("Slots of") && !t.contains("not kept any more"), "{t}");
        a.show_server(Some(0), &shared);
        assert!(!show(&mut a).contains("Slots of"));
    }

    #[test]
    fn a_server_starts_again_and_stays_chosen() {
        let (mut a, shared) = two_servers();
        a.show_server(Some(1), &shared);
        let base = Some("http://10.0.0.9:2".to_string());
        let s = crate::Server::start(Info { key: "new".into(), base, ..Default::default() }, Duration::from_secs(9), false);
        s.stop();
        shared.lock().unwrap().servers[1] = s;
        a.update(&shared);
        assert_eq!(a.selected.as_deref(), Some("new"));
    }

    #[test]
    fn hardware_of_another_machine() {
        let mut a = app();
        let gpu = crate::gpu::Gpu { name: "RTX 3070".into(), util: 7, mem_total: 1 << 33, ..Default::default() };
        a.view.servers[0].machine = Some(Ok(Machine { gpus: vec![gpu], ..Default::default() }));
        let t = to_text(&mut a, 140, 40);
        assert!(t.contains("RTX 3070") && t.contains("7%"), "{t}");
        // not the numbers of this one
        a.view.servers[0].machine = Some(Err("SSH to box: no route".into()));
        let t = to_text(&mut a, 140, 40);
        assert!(t.contains("▲ SSH to box: no route") && !t.contains("50%"), "{t}");
    }

    #[test]
    fn the_live_tab_has_its_own_search() {
        let mut a = app();
        press(&mut a, "5/bad\n");
        assert_eq!((a.tab, a.feed.search.as_str(), a.search.as_str()), (4, "bad", ""));
        press(&mut a, "\x1b");
        assert_eq!(a.feed.search, "");
    }

    fn mouse(a: &mut App, kind: MouseEventKind, x: u16, y: u16) {
        a.mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE }, &Mutex::new(Shared::default()));
    }

    #[test]
    fn the_mouse_reaches_everything() {
        const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
        const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
        let mut a = app();
        let mut other = app().view.servers.remove(0);
        other.info.key = "k2".into();
        a.view.servers.push(other);
        let find = |a: &mut App, s: &str| {
            let t = to_text(a, 140, 20);
            let (y, l) = t.lines().enumerate().find(|l| l.1.contains(s)).unwrap_or_else(|| panic!("{s} in\n{t}"));
            (l[..l.find(s).unwrap()].chars().count() as u16, y as u16)
        };
        for (i, t) in TABS.iter().enumerate().rev() {
            let (x, y) = find(&mut a, &format!("{} {t}", i + 1));
            mouse(&mut a, DOWN, x, y);
            assert_eq!(a.tab, i);
        }
        let (x, y) = find(&mut a, "▶");
        mouse(&mut a, DOWN, x, y);
        assert_eq!(a.selected.as_deref(), Some("k2"));
        let (x, y) = find(&mut a, "◀");
        mouse(&mut a, DOWN, x, y);
        assert_eq!(a.selected.as_deref(), Some("k"));
        let (x, y) = find(&mut a, "help");
        mouse(&mut a, DOWN, x, y);
        assert!(a.help.is_some());
        mouse(&mut a, DOWN, 0, 0);
        assert!(a.help.is_none());
        // the log: wheel, scroll bar, sideways
        a.tab = 2;
        for i in 0..200 {
            a.view.servers[0].log_lines.push_back(LogLine { at: None, level: 'I', text: format!("n{i} {}", "x".repeat(200)) });
        }
        to_text(&mut a, 100, 20);
        mouse(&mut a, MouseEventKind::ScrollDown, 5, 5);
        assert_eq!(a.scroll[2], 3);
        mouse(&mut a, MouseEventKind::ScrollUp, 5, 5);
        assert_eq!(a.scroll[2], 0);
        let b = a.bar.unwrap();
        mouse(&mut a, DOWN, b.area.x, b.area.bottom() - 1);
        assert_eq!(a.scroll[2], b.rows - b.vis);
        mouse(&mut a, DRAG, 3, b.area.y);
        assert_eq!(a.scroll[2], 0);
        mouse(&mut a, MouseEventKind::Up(MouseButton::Left), 3, b.area.y);
        mouse(&mut a, DRAG, 3, b.area.bottom());
        assert_eq!(a.scroll[2], 0);
        assert!(to_text(&mut a, 100, 20).contains("n199"));
        mouse(&mut a, MouseEventKind::ScrollRight, 5, 5);
        let t = to_text(&mut a, 100, 20);
        assert!(!t.contains("n199") && t.contains("column 9"), "{t}");
        // the wheel on the lower border, and its two arrows
        let s = a.sign;
        mouse(&mut a, MouseEventKind::ScrollDown, 5, s.y);
        assert_eq!((a.side, a.scroll[2]), (16, 0));
        mouse(&mut a, DOWN, s.x + 1, s.y);
        assert_eq!(a.side, 8);
        mouse(&mut a, DOWN, s.right() - 2, s.y);
        assert_eq!(a.side, 16);
        // pulling at the text moves it both ways
        mouse(&mut a, DOWN, 50, 12);
        mouse(&mut a, DRAG, 46, 7);
        assert_eq!((a.side, a.scroll[2]), (20, 5));
        mouse(&mut a, DRAG, 50, 12);
        assert_eq!((a.side, a.scroll[2]), (16, 0));
        press(&mut a, "$");
        assert_eq!(a.side, a.side_most);
        press(&mut a, "0");
        assert_eq!(a.side, 0);
    }

    #[test]
    fn a_bar_shows_and_finds_every_place() {
        for (h, vis, rows) in [(1, 1, 5), (3, 10, 11), (20, 20, 21), (20, 20, 100_000), (50, 7, 60)] {
            let b = |from| Bar { area: Rect::new(0, 4, 1, h), from, vis, rows };
            assert_eq!(b(0).thumb().0, 0);
            assert_eq!(b(rows - vis).thumb().1, h as usize);
            if h > 1 && b(0).thumb().1 < h as usize {
                assert_eq!((b(0).row(4), b(0).row(4 + h)), (0, rows - vis));
            }
        }
    }
}
