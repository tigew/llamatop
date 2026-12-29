//! The screen: a pure function of the last copy of the data and the view state.

use crate::Shared;
use crate::gpu::Gpu;
use crate::live::{Feed, Move, sign_at};
use crate::logs::{Line as LogLine, Req, Totals};
use crate::server::{self, Health, Info, Slot};
use crate::system::{Proc, Sys};
use crate::tap::{Note, Talk};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::prelude::*;
use ratatui::widgets::*;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

pub const GEN: Color = Color::Cyan;
pub const PROMPT: Color = Color::Magenta;
pub const DIM: Color = Color::DarkGray;
pub const OK: Color = Color::Green;
pub const WARN: Color = Color::Yellow;
pub const BAD: Color = Color::Red;
const TABS: [&str; 5] = ["Overview", "Requests", "Log", "Config", "Live"];
const LIVE: usize = 4;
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
    note: Note,
    talks: Vec<Arc<Talk>>,
}

#[derive(Default)]
struct View {
    servers: Vec<ServerView>,
    gpus: Vec<Gpu>,
    gpu_error: Option<String>,
    gpu_hist: VecDeque<f32>,
    sys: Sys,
    now: f64,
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
}

/// rows for one step of the wheel, and columns to the side
const WHEEL: isize = 3;
const SIDE: isize = 8;

pub struct App {
    view: View,
    selected: Option<String>,
    tab: usize,
    scroll: [usize; 5],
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
    feed: Feed,
    zoom: usize,
    interval: f64,
    paused: bool,
    help: bool,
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
        std::mem::take(&mut self.feed.spots)
    }

    pub fn new(tab: usize, interval: f64) -> Self {
        App {
            view: View::default(),
            selected: None,
            tab,
            scroll: [0; 5],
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
            feed: Feed::default(),
            zoom: 0,
            interval,
            paused: false,
            help: false,
            problems_only: false,
            search: String::new(),
            typing: false,
            sharp: false,
            cell: None,
        }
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
        let (gpus, gpu_error, gpu_hist, sys) = (sh.gpus.clone(), sh.gpu_error.clone(), sh.gpu_hist.clone(), sh.sys.clone());
        drop(sh);
        let views = servers
            .iter()
            .map(|s| {
                let l = s.live.lock().unwrap();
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
                    note: Note::default(),
                    talks: vec![],
                }
            })
            .collect();
        self.view = View { servers: views, gpus, gpu_error, gpu_hist, sys, now: crate::now() };
        if self.index().is_none() {
            self.selected = self.view.servers.first().map(|s| s.info.key.clone());
        }
    }

    pub fn is_live(&self) -> bool {
        self.tab == LIVE && !self.paused
    }

    /// Only the text of the selected server, and only while it is on the screen: this runs often.
    pub fn update_live(&mut self, shared: &Mutex<Shared>) {
        let Some(i) = self.index().filter(|_| self.is_live()) else { return };
        let servers = shared.lock().unwrap().servers.clone();
        if let Some(s) = servers.iter().find(|s| Some(&s.info.key) == self.selected.as_ref()) {
            let t = s.tap.lock().unwrap();
            let v = &mut self.view.servers[i];
            v.note = t.note.clone();
            v.talks = t.talks.iter().cloned().collect();
            drop(t);
            self.view.now = crate::now();
            self.feed.advance(&v.talks, read_part(v), std::time::Instant::now());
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
        if self.help {
            self.help = false;
            return k.code == KeyCode::Char('q');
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
            (_, KeyCode::Char(c @ ('g' | '[' | ']'))) => self.first = Some(c),
            _ if self.tab == LIVE && self.feed.key(k.code) => {}
            (_, code) => return self.command(code, shared),
        }
        false
    }

    /// Returns true to quit.
    pub fn mouse(&mut self, m: MouseEvent, shared: &Mutex<Shared>) -> bool {
        // some terminals keep the wheel with Shift or Ctrl for themselves, so the lower border does it too
        let sideways = !m.modifiers.is_empty() || !self.sign.is_empty() && m.row == self.sign.y;
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => return self.click(m.column, m.row, shared),
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => self.drag(m.row),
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
            MouseEventKind::Up(_) => (self.dragging, self.pulled) = (false, None),
            // the help lies on top of what would move
            _ if self.help => {}
            MouseEventKind::ScrollUp => self.go(if sideways { Move::Side(-SIDE) } else { Move::Line(-WHEEL) }),
            MouseEventKind::ScrollDown => self.go(if sideways { Move::Side(SIDE) } else { Move::Line(WHEEL) }),
            MouseEventKind::ScrollLeft => self.go(Move::Side(-SIDE)),
            MouseEventKind::ScrollRight => self.go(Move::Side(SIDE)),
            _ => {}
        }
        false
    }

    fn click(&mut self, x: u16, y: u16, shared: &Mutex<Shared>) -> bool {
        (self.dragging, self.pulled) = (false, None);
        if self.help {
            self.help = false;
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
            t => self.scroll[t] = row,
        }
    }

    fn go(&mut self, m: Move) {
        if self.tab == LIVE {
            if let Some(i) = self.index() {
                self.feed.go(m, &self.view.servers[i].talks);
            }
            return;
        }
        if let Move::Side(n) = m {
            self.side = self.side.min(self.side_most).saturating_add_signed(n).min(self.side_most);
            return;
        }
        let page = self.page as isize;
        let s = &mut self.scroll[self.tab];
        *s = match m {
            Move::Line(n) => s.saturating_add_signed(n),
            Move::Half(n) => s.saturating_add_signed(n * (page / 2).max(1)),
            Move::Page(n) => s.saturating_add_signed(n * (page - 2).max(1)),
            Move::Top => 0,
            Move::Bottom => usize::MAX / 2,
            Move::Part(_) | Move::Request(_) | Move::Match(_) | Move::Side(_) => return,
        };
    }

    fn command(&mut self, code: KeyCode, shared: &Mutex<Shared>) -> bool {
        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc if self.tab == LIVE => self.feed.stop_search(),
            KeyCode::Esc => {
                self.search.clear();
                self.problems_only = false;
            }
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char(c @ '1'..='5') => self.tab = c as usize - '1' as usize,
            KeyCode::Tab => self.tab = (self.tab + 1) % TABS.len(),
            KeyCode::BackTab => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
            KeyCode::Char(' ' | 'p') => self.paused = !self.paused,
            KeyCode::Char('m') => self.mouse = !self.mouse,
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
                let n = self.view.servers.len();
                if let Some(i) = self.index().filter(|_| n > 1) {
                    let right = matches!(code, KeyCode::Right | KeyCode::Char('l'));
                    let j = if right { (i + 1) % n } else { (i + n - 1) % n };
                    self.selected = Some(self.view.servers[j].info.key.clone());
                    self.scroll = [0; 5];
                    self.feed = Feed::default();
                }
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
fn draw_bar(f: &mut Frame, panel: Rect, skip: u16, from: usize, vis: usize, rows: usize) -> Option<Bar> {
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
    app.feed.spots.clear();
    app.clicks.clear();
    app.bar = None;
    app.sign = Rect::ZERO;
    let idx = app.index();
    let alerts = idx.map_or(vec![], |i| alerts(&app.view, &app.view.servers[i]));
    let n_alerts = (alerts.len() as u16).min(3);
    let [head, body, alert, foot] =
        Layout::vertical([Constraint::Length(3), Constraint::Min(1), Constraint::Length(n_alerts), Constraint::Length(1)]).areas(area);
    draw_head(f, head, app, idx);
    match idx {
        None => {
            let [a, b] = Layout::vertical([Constraint::Min(5), Constraint::Length(8)]).areas(body);
            let t = "\n\nNo llama-server runs on this machine.\nIt shows up here as soon as one starts.\n\nFor a server elsewhere: llamatop http://host:port";
            f.render_widget(Paragraph::new(t).alignment(Alignment::Center).fg(DIM), a);
            draw_hardware(f, b, &app.view, None);
        }
        Some(i) => match app.tab {
            0 => draw_overview(f, body, app, i),
            1 => draw_requests(f, body, app, i),
            2 => draw_log(f, body, app, i),
            3 => draw_config(f, body, app, i),
            _ => {
                let s = &app.view.servers[i];
                (app.feed.sharp, app.feed.cell) = (app.sharp, app.cell);
                app.feed.draw(f, body, &s.note, &s.talks, app.view.now);
                app.bar = app.feed.bar;
                app.sign = app.feed.sign;
            }
        },
    }
    let lines: Vec<Line> = alerts.iter().take(3).map(|(c, t)| Line::from(vec![" ▲ ".fg(*c).bold(), Span::raw(t.clone()).fg(*c)])).collect();
    f.render_widget(Paragraph::new(lines), alert);
    draw_foot(f, foot, app);
    if app.help {
        draw_help(f, area);
        // they would lie on top of it
        app.feed.spots.clear();
    }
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

fn model_name(s: &ServerView) -> String {
    let from_args = server::arg(&s.info.args, &["-a", "--alias"]).or(server::arg(&s.info.args, &["-m", "--model", "-hf", "--hf-repo"]));
    let n = s.props["model_alias"].as_str().filter(|a| !a.is_empty()).or(from_args).unwrap_or("llama-server");
    short_model(&crate::logs::sanitize(n))
}

/// "/a/Model-Q4-00001-of-00002.gguf" -> "Model-Q4"
fn short_model(n: &str) -> String {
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
        let t = format!(" {} {t} ", i + 1);
        app.clicks.push((Rect::new(x, a.y, t.len() as u16, 1), Click::Tab(i)));
        x += t.len() as u16;
        l1.push(if i == app.tab { t.bold().reversed() } else { t.fg(DIM) });
    }
    if app.paused {
        l1.push(" PAUSED ".fg(Color::Black).bg(WARN));
    }
    let mut lines = vec![Line::from(l1)];
    if let Some(i) = idx {
        let s = &app.view.servers[i];
        let (st, c) = state(s);
        let mut l = vec![Span::raw(" ● ").fg(c), Span::raw(st).fg(c).bold()];
        if !matches!(s.health, Health::Ok | Health::Connecting) {
            l.push(format!(" {}", dur(s.in_state)).fg(c));
        }
        l.push("  ".into());
        l.push(model_name(s).bold());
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
        p.extend(s.info.base.clone());
        if let (Some(t), true) = (s.info.start, s.health != Health::Stopped) {
            p.push(format!("up {}", dur(app.view.now - t)));
        }
        p.extend(s.info.pid.map(|p| format!("pid {p}")));
        p.extend(s.info.unit.clone());
        p.extend(s.props["model_ftype"].as_str().map(crate::logs::sanitize));
        p.extend(s.props["build_info"].as_str().map(|b| format!("build {}", crate::logs::sanitize(b))));
        lines.push(Line::from(format!("   {}", p.join("  ·  "))).fg(DIM));
    }
    f.render_widget(Paragraph::new(lines), a);
}

/// How far the prompt is read, 0 to 1. Only known if it is clear which slot has this request.
fn read_part(s: &ServerView) -> Option<f64> {
    let reading = s.talks.iter().filter(|t| t.end.is_none() && t.first.is_none()).count();
    let mut with = s.active.iter().filter(|r| r.progress.is_some_and(|p| p < 1.0));
    match (reading, with.next(), with.next()) {
        (1, Some(r), None) => r.progress,
        _ => None,
    }
}

fn draw_foot(f: &mut Frame, a: Rect, app: &mut App) {
    let l = if app.typing {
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
            ("1-5", "tab"),
            ("hl", "server"),
            ("jk", "scroll"),
            ("space", "pause"),
            ("z", "zoom"),
            ("/", if app.tab == LIVE { "search" } else { "search log" }),
            ("e", "problems"),
            ("f", "raw text"),
            ("i", "pictures"),
            ("o", "outline"),
            ("w", if app.feed.wrap { "unwrap" } else { "wrap" }),
            ("m", if app.mouse { "select text" } else { "use mouse" }),
        ] {
            // only where it does something
            let live = app.tab == LIVE;
            if ["f", "i", "o", "w"].contains(&k) && !live || ["z", "e"].contains(&k) && live {
                continue;
            }
            let key = match k {
                "space" => Some(KeyCode::Char(' ')),
                "jk" | "1-5" => None,
                "hl" => Some(KeyCode::Right),
                k => k.chars().next().map(KeyCode::Char),
            };
            let w = Span::raw(format!(" {k} {t} ")).width() as u16;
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

fn draw_help(f: &mut Frame, area: Rect) {
    let rows = [
        ("1-5, Tab, gt gT", "switch the tab"),
        ("h l, ← →", "switch the server"),
        ("j k, ↑ ↓, ^e ^y", "scroll by a line"),
        ("^d ^u", "scroll by half a page"),
        ("^f ^b, PgDn PgUp", "scroll by a page"),
        ("gg G, Home End", "first, last (live: G follows again)"),
        ("{ }", "live: message, thinking, answer before, after"),
        ("[[ ]]", "live: request before, after"),
        ("H L, 0 $", "live, log: sideways, to the start, to the end"),
        ("/ n N", "live: search, next and previous match"),
        ("z", "seconds per column in the charts"),
        ("space", "hold the screen still"),
        ("f", "live: formatted or raw text"),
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
    t.push(" Mouse: wheel, tabs, servers, scroll bars, outline, footer.".fg(DIM).into());
    t.push(" Sideways: pull at the text, or use the wheel on the lower border.".fg(DIM).into());
    t.push(" It only watches. Slots are read while the server".fg(DIM).into());
    t.push(" works: on an idle one that would hold off sleep.".fg(DIM).into());
    let (w, h) = (70.min(area.width), (t.len() as u16 + 2).min(area.height));
    let r = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(t).block(panel("Keys")), r);
}

pub fn panel<'a>(title: impl Into<Line<'a>>) -> Block<'a> {
    let mut t: Line = title.into();
    t.spans.insert(0, " ".into());
    t.spans.push(" ".into());
    Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(DIM)).title(t)
}

// ---------------------------------------------------------------- overview

fn draw_overview(f: &mut Frame, a: Rect, app: &mut App, i: usize) {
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
        draw_hardware(f, r, &app.view, Some(s));
        draw_slots(f, slots, s, app.view.now);
        app.clicks.push((reqs, Click::Tab(1)));
        app.clicks.push((l, Click::Key(KeyCode::Char('z'))));
        draw_recent(f, reqs, s);
    } else {
        let [g, hw, slots, reqs] = Layout::vertical([Constraint::Length(5), Constraint::Length(11), Constraint::Length(slot_h), Constraint::Min(0)]).areas(a);
        let [g, p] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(g);
        draw_speed(f, g, app, "Generation", &s.gen_hist, GEN);
        draw_speed(f, p, app, "Prompt", &s.prompt_hist, PROMPT);
        draw_hardware(f, hw, &app.view, Some(s));
        draw_slots(f, slots, s, app.view.now);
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
    let b = panel(t);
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

fn gauge(ratio: f64, width: usize, c: Color) -> Vec<Span<'static>> {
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

fn draw_hardware(f: &mut Frame, a: Rect, v: &View, s: Option<&ServerView>) {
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
        if let Some(m) = s.and_then(|s| g.procs.get(&s.info.pid?)) {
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
    let mut l = gauge(y.cpu_pct / 100.0, w, Color::Blue);
    l.push(format!(" {:>3.0}%  ", y.cpu_pct).bold());
    if let Some(t) = y.cpu_temp {
        l.push(format!("{t:.0}°C  ").fg(level(t, 85.0, 93.0)));
    }
    l.push(format!("load {:.1}/{}", y.load1, y.cores).fg(DIM));
    out.push(row("CPU", l));

    let used = y.mem_total.saturating_sub(y.mem_avail);
    let ratio = used as f64 / y.mem_total.max(1) as f64;
    let mut l = gauge(ratio, w, Color::Blue);
    l.push(format!(" {}", of(used, y.mem_total)).fg(if ratio > 0.92 { BAD } else { Color::Reset }).bold());
    let swap = y.swap_total.saturating_sub(y.swap_free);
    l.push(format!("  swap {}", bytes(swap)).fg(DIM));
    out.push(row("RAM", l));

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
    if s.is_some_and(|s| s.info.pid.is_none()) {
        title.push("  of this machine, not the server".fg(DIM));
    }
    let b = panel(title);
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

fn draw_slots(f: &mut Frame, a: Rect, s: &ServerView, now: f64) {
    let busy = s.slots.iter().filter(|x| x.busy).count();
    let mut t = vec!["Slots".bold(), format!("  {busy} of {} working", s.slots.len()).fg(DIM)];
    if let Some(d) = s.metrics.as_ref().and_then(|m| m.get("requests_deferred")).filter(|&&d| d > 0.0) {
        t.push(format!("  {d:.0} waiting").fg(WARN));
    }
    let b = panel(t);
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
    let rows = s.slots.iter().map(|x| {
        let r = s.active.iter().find(|r| r.slot == x.id);
        let ctx = x.tokens as f64 / x.n_ctx.max(1) as f64;
        let mut c: Vec<Span> = gauge(ctx, 10, level(ctx, 0.8, 0.95));
        c.push(format!(" {}/{} {:.0}%", count(x.tokens), count(x.n_ctx), ctx * 100.0).into());
        if !x.busy {
            return Row::new(vec![Line::from(x.id.to_string()), "idle".fg(DIM).into(), "".into(), "".into(), "".into(), "".into(), Line::from(c)]);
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
            None if prompt => vec![format!("{} read", count(x.processed)).into()],
            None => {
                let mut v = vec![format!("{} written", count(x.decoded)).into()];
                if x.remain > 0 {
                    v.push(format!(", {} left at most", count(x.remain as u64)).fg(DIM));
                }
                v
            }
        };
        let tps = if prompt { x.prompt_tps.filter(|&t| t > 0.0).or(r.and_then(|r| r.live_prompt_tps)) } else { x.gen_tps.or(r.and_then(|r| r.live_gen_tps)) };
        Row::new(vec![
            Line::from(x.id.to_string()),
            if prompt { "prompt".fg(PROMPT).bold() } else { "writing".fg(GEN).bold() }.into(),
            Line::from(x.task.to_string()),
            Line::from(doing),
            Line::from(tps.map_or("–".into(), speed)).bold(),
            Line::from(el.map_or("–".into(), dur)),
            Line::from(c),
        ])
    });
    let w = [
        Constraint::Length(4),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Fill(3),
        Constraint::Length(7),
        Constraint::Length(8),
        Constraint::Fill(3),
    ];
    let head = Row::new(["slot", "state", "task", "progress", "t/s", "time", "context"]).fg(DIM);
    f.render_widget(Table::new(rows, w).header(head).block(b), a);
}

// ---------------------------------------------------------------- requests

fn request_table<'a>(reqs: impl Iterator<Item = &'a Req>, width: u16) -> Table<'a> {
    let wide = width >= 110;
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
            r.task.to_string().into(),
            opt((r.prompt_tok > 0).then(|| count(r.prompt_tok))).into(),
            opt(r.cached.map(count)).fg(DIM),
            opt(r.prompt_tps().map(speed)).fg(PROMPT),
            opt((r.prompt_ms > 0.0).then(|| dur(r.prompt_ms / 1000.0))).into(),
            count(r.gen_tok).into(),
            opt(r.gen_tps().map(speed)).fg(GEN).bold(),
        ];
        if wide {
            v.push(opt(r.thinking.map(count)).into());
            v.push(opt(r.acceptance().map(|a| format!("{:.0}%", a * 100.0))).into());
            v.push(opt(r.ctx_end.map(count)).into());
        }
        v.push(opt(total.map(dur)).into());
        v.push(st.fg(c));
        Row::new(v)
    });
    let mut head = vec!["start", "task", "prompt", "cached", "t/s", "wait", "written", "t/s"];
    let mut w = vec![8, 8, 7, 7, 7, 7, 7, 7];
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
    let b = panel(vec!["Last requests".bold(), format!("  {}", totals_line(&s.totals)).fg(DIM)]);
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
    let [top, body] = Layout::vertical([Constraint::Length(6), Constraint::Min(0)]).areas(a);
    let t = &s.totals;
    let avg = |tok: u64, ms: f64| if ms > 0.0 { speed(tok as f64 * 1000.0 / ms) } else { "–".into() };
    let pct = |a: u64, b: u64| if b > 0 { format!("{:.0}%", a as f64 * 100.0 / b as f64) } else { "–".into() };
    let mut waits: Vec<f64> = s.done.iter().filter(|r| r.prompt_ms > 0.0).map(|r| r.prompt_ms / 1000.0).collect();
    waits.sort_by(f64::total_cmp);
    let q = |p: f64| waits.get(((waits.len() as f64 - 1.0) * p).round() as usize).map_or("–".into(), |&w| dur(w));
    let mut lines = vec![
        row("total", vec![format!("{} requests", t.requests).bold(), format!(", {} cancelled", t.cancelled).into()]),
        row(
            "prompt",
            vec![
                format!("{} t/s", avg(t.prompt_tok, t.prompt_ms)).fg(PROMPT).bold(),
                format!("  {} tokens read, {} from the cache ({})", count(t.prompt_tok), count(t.cached_tok), pct(t.cached_tok, t.cached_tok + t.prompt_tok))
                    .into(),
                format!("  wait: median {}, slowest 5% over {}", q(0.5), q(0.95)).into(),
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
    f.render_widget(Paragraph::new(lines).block(panel("Totals".bold())), top);

    let n = s.active.len() + s.done.len();
    let vis = body.height.saturating_sub(3) as usize;
    app.page = vis;
    app.scroll[1] = app.scroll[1].min(n.saturating_sub(vis));
    let from = app.scroll[1];
    let b = panel(vec!["Requests".bold(), position(from, vis, n)]);
    if n == 0 {
        return f.render_widget(no_requests(s).block(b), body);
    }
    let it = s.active.iter().chain(s.done.iter().rev()).skip(from).take(vis);
    f.render_widget(request_table(it, body.width).block(b), body);
    app.bar = draw_bar(f, body, 1, from, vis, n);
}

fn position(from: usize, vis: usize, n: usize) -> Span<'static> {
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
        .collect();
    let mut b = panel(t).title_bottom(Line::from(format!(" {} ", s.log_source)).fg(DIM));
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

fn draw_config(f: &mut Frame, a: Rect, app: &mut App, i: usize) {
    let s = &app.view.servers[i];
    let head = |t: &str| Line::from(format!(" {t}").bold());
    let two = a.width >= 120 && !s.info.args.is_empty();
    let room = (if two { a.width / 2 } else { a.width } as usize).saturating_sub(33).max(10);
    // long values go on over several lines
    let kv = |k: &str, v: String| -> Vec<Line<'static>> {
        let v: Vec<char> = v.chars().collect();
        let mut parts: Vec<String> = v.chunks(room).map(|c| c.iter().collect()).collect();
        if parts.is_empty() {
            parts.push(String::new());
        }
        parts.into_iter().enumerate().map(|(i, p)| Line::from(vec![format!("  {:<28} ", if i == 0 { k } else { "" }).fg(DIM), p.into()])).collect()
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
        f.render_widget(Paragraph::new(l.into_iter().skip(from).take(vis).collect::<Vec<_>>()).block(panel(title)), r);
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

fn secret_flag(k: &str) -> bool {
    server::is_secret(k) || k == "-hft"
}

fn flags(args: &[String]) -> Vec<(String, String)> {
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
        _ => v.to_string(),
    };
    crate::logs::sanitize(&t)
}

// ---------------------------------------------------------------- problems

fn alerts(v: &View, s: &ServerView) -> Vec<(Color, String)> {
    let mut a = vec![];
    match &s.health {
        Health::Stopped => a.push((BAD, format!("the server process ended {} ago", dur(s.in_state)))),
        Health::Unreachable(e) => a.push((BAD, format!("no answer over HTTP: {e}"))),
        Health::Loading if s.in_state > 300.0 => a.push((WARN, format!("still loading after {}", dur(s.in_state)))),
        _ => {}
    }
    for g in &v.gpus {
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
        a.push((WARN, format!("{d:.0} requests wait for a free slot")));
    }
    if let Some(p) = s.proc.as_ref().filter(|p| p.swap > 256 << 20) {
        a.push((WARN, format!("{} of the server is in swap", bytes(p.swap))));
    }
    if v.sys.mem_total > 0 && (v.sys.mem_avail as f64) < 0.05 * v.sys.mem_total as f64 {
        a.push((BAD, format!("only {} of RAM available", bytes(v.sys.mem_avail))));
    }
    if let Some(e) = s.last_error.as_ref().filter(|e| e.at.is_some_and(|t| v.now - t < 300.0)) {
        a.push((BAD, format!("log: {}", e.text)));
    }
    a.sort_by_key(|x| x.0 != BAD);
    a
}

// ---------------------------------------------------------------- numbers

fn speed(v: f64) -> String {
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

/// Local time of day.
pub fn clock(t: f64) -> String {
    let t = t as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return String::new();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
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
            note: Note::On,
            talks: vec![],
        };
        let mut a = App::new(0, 1.0);
        a.view = View {
            servers: vec![s],
            gpus: vec![Gpu { name: "RTX".into(), util: 50, mem_used: 1 << 32, mem_total: 1 << 33, ..Default::default() }],
            now: 1000.0 + 2805.0,
            ..Default::default()
        };
        a.selected = Some("k".into());
        a
    }

    #[test]
    fn every_tab_at_every_size() {
        for tab in 0..TABS.len() {
            for w in [1, 5, 20, 60, 99, 100, 119, 120, 200] {
                for h in [1, 2, 4, 8, 15, 24, 50] {
                    let mut a = app();
                    a.tab = tab;
                    a.scroll = [usize::MAX / 2; 5];
                    to_text(&mut a, w, h);
                    a.help = true;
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
        assert_eq!(a.tab, 4);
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
        assert_eq!((a.selected.as_deref(), a.help), (Some("k"), false));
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
        assert!(a.help);
        mouse(&mut a, DOWN, 0, 0);
        assert!(!a.help);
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
