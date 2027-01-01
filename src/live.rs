//! The Live tab: all requests as one long text that flows in at the bottom.
//!
//! Nothing on it is ever replaced. A cursor runs along the text and shows it bit by bit, so that a
//! block that arrives in one piece scrolls by instead of jumping in.

use crate::command::Run;
use crate::edits::Files;
use crate::format::{Code, Formatter, Gap, Mode, Room, code_blocks};
use crate::pics;
use crate::sharp::Spot;
use crate::tap::{End, Kind, Msg, Note, Talk};
use crate::ui::{BAD, Bar, DIM, GEN, OK, PROMPT, WARN, clock, count, dur, panel};
use ratatui::crossterm::event::KeyCode;
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The cursor covers what is waiting in about this many seconds, and moves at least this many
/// characters a second.
const CATCH_UP: f64 = 0.5;
/// the place in a prompt is known in steps of some seconds, which this evens out
const CATCH_UP_READING: f64 = 1.5;
const SLOWEST: f64 = 150.0;
/// The eye can follow about this many new rows a second. A longer block goes faster, to be done in
/// `BLOCK` seconds, but never by more than half a screen from one picture to the next.
const ROWS: f64 = 50.0;
const BLOCK: f64 = 2.5;
const PICTURES: f64 = 20.0;
/// after a longer break (another tab) the text does not run through what was missed
const BREAK: f64 = 1.5;

/// One row of the screen. `at` is its place in the text of the talk, in units (see `units`).
#[derive(Clone, Copy)]
struct Row {
    at: usize,
    what: What,
}

#[derive(Clone, Copy)]
enum What {
    Blank,
    Head,
    /// a lot was read that an earlier request had already
    Reread,
    /// heading of a part: (it is output, number of the part)
    Title(bool, usize),
    /// (it is output, number of the part, number of its row)
    Text(bool, usize, usize),
    End,
    /// a row of `Rows::boxes`
    Command(usize),
}

/// A step through a text. The number is the direction, or how many lines.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Move {
    Line(isize),
    Half(isize),
    Page(isize),
    Top,
    Bottom,
    /// the parts of a request: messages, thinking, answer, tool calls
    Part(isize),
    Request(isize),
    Match(isize),
    /// columns to the side, for long lines
    Side(isize),
}

/// What goes to the clipboard.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Take {
    /// the piece of code on the screen, or the last one
    Code,
    /// the message, thinking or answer that is marked in the outline
    Part,
    /// what is at this place of the screen: code, or else the part
    At(u16, u16),
}

/// the outline at the side, and the least room for text that it leaves
const OUTLINE: u16 = 30;
const TEXT: u16 = 70;

#[derive(Default)]
pub struct Feed {
    /// first row on the screen while the user looks back: (talk, row in it). None follows the text.
    held: Option<(u64, usize)>,
    /// the text is shown up to here: (talk, units)
    cursor: Option<(u64, usize)>,
    /// fractions of a unit and of a row left over from the last step
    rest: (f64, f64),
    /// rows a second, kept until the cursor has caught up, so that a block does not slow down on its way
    pace: f64,
    /// width and height of the text, from the last drawing
    size: (usize, usize),
    last: Option<Instant>,
    /// share of the prompt that is read, for the one talk that is being read
    part: Option<f64>,
    /// talks on the screen, in order; the others wait
    order: Vec<u64>,
    rows: HashMap<u64, Rows>,
    /// the text as it is, without colours and layout
    raw: bool,
    /// size of a character in pixels
    pub cell: Option<(u16, u16)>,
    /// the terminal shows real pictures: these, after this drawing
    pub sharp: bool,
    pub spots: Vec<Spot>,
    /// from the last drawing: first row, first row when following, where each talk starts
    top: usize,
    follow: usize,
    starts: Vec<(u64, usize)>,
    /// marked in the text, and what `Move::Match` looks for
    pub search: String,
    /// the match that was jumped to: (talk, row in it), its number, how many there are
    hit: Option<((u64, usize), usize, usize)>,
    /// the last search found nothing
    missed: bool,
    /// all matches: (talk, row in it)
    matches: Vec<(u64, usize)>,
    /// columns that are scrolled off at the left, and the most that make sense for the lines on the screen
    side: usize,
    side_most: usize,
    /// long lines of code are wrapped, so nothing goes on at the side
    pub wrap: bool,
    no_outline: bool,
    /// in front of each row stands which rule made it
    pub why: bool,
    /// room for that
    gutter: u16,
    /// the parts on the screen and before, from the last drawing
    marks: Vec<Mark>,
    /// from the last drawing, for the mouse
    pub bar: Option<Bar>,
    links: Vec<(Rect, usize)>,
    /// where the text is
    area: Rect,
    /// requests whose model goes round in circles, and how
    pub loops: Arc<HashMap<u64, String>>,
    /// the sign for the columns, on the border at the bottom
    pub sign: Rect,
    /// the part of the tree that is shown, if it is not all
    pub only: Option<String>,
    /// names of the servers by place, if there are several
    pub names: Arc<HashMap<String, String>>,
    /// the commands that each request has led to
    pub runs: Arc<HashMap<u64, Vec<Run>>>,
    /// what it is about, if it has the text of one session only
    pub label: Option<String>,
    /// one of several windows
    pub small: bool,
    now: f64,
}

/// A place that the outline and the scroll bar show.
#[derive(Clone, Copy)]
struct Mark {
    row: usize,
    /// number among the talks on the screen
    talk: usize,
    /// None: the head of the request
    part: Option<(bool, Head)>,
}

/// The heading of a part, among the rows of the prompt or the output.
#[derive(Clone, Copy)]
struct Head {
    row: usize,
    part: usize,
    words: usize,
    lines: usize,
}

/// The rows of a talk, for the prompt and for the output.
#[derive(Default)]
struct Rows {
    /// room, raw, units
    made_for: [Option<(Room, bool, usize)>; 2],
    /// the pictures were in this state
    pics: u64,
    /// for `What::Reread`
    reread: Option<String>,
    parts: [Vec<(Mode, Formatter)>; 2],
    /// what was known of the files before each tool call of the prompt, and before the answer
    files: (HashMap<usize, Arc<Files>>, Option<Arc<Files>>),
    rows: [Vec<Row>; 2],
    heads: [Vec<Head>; 2],
    /// the commands that the answer asked for, with what they print, and how many rows come before them
    boxes: Vec<Line<'static>>,
    own: usize,
}

/// Name and colour of a part.
fn name(t: &Talk, out: bool, i: usize) -> (&str, Color) {
    if out {
        match t.out[i].0 {
            Kind::Thinking => ("thinking", Color::Blue),
            Kind::Answer => ("answer", GEN),
            Kind::Tool => ("tool call", WARN),
            Kind::Turn(r) => (r, PROMPT),
        }
    } else {
        let role = prompt(t)[i].0.as_str();
        let c = match role {
            "system" | "developer" | "tools" => DIM,
            "tool" | "tool call" => WARN,
            "assistant" => GEN,
            "thinking" => Color::Blue,
            _ => PROMPT,
        };
        (role, c)
    }
}

/// How long the model wrote on this part.
fn time_of(t: &Talk, out: bool, i: usize) -> Option<f64> {
    t.when.get(i).filter(|_| out && t.streams).map(|w| w.1 - w.0)
}

fn state_colour(t: &Talk) -> Color {
    match t.state {
        End::Running => GEN,
        End::Done => OK,
        End::Cut => WARN,
        End::Error(_) => BAD,
    }
}

fn prompt(t: &Talk) -> &[Msg] {
    t.prompt.as_ref().map_or(&[], |p| p.as_slice())
}

/// How a part is shown.
fn mode(t: &Talk, out: bool, i: usize) -> Mode {
    if out {
        if t.out[i].0 == Kind::Tool { Mode::Call } else { Mode::Markdown }
    } else {
        let m = &prompt(t)[i];
        Mode::of(&m.0, &m.1)
    }
}

fn text_of(t: &Talk, out: bool, i: usize) -> &str {
    if out { &t.out[i].1 } else { &prompt(t)[i].1 }
}

/// One line, if the server had to read much of the prompt once more.
fn reread(t: &Talk) -> Option<String> {
    let v = crate::cache::verdict(t.change.as_ref()?, t.usage.as_ref());
    let n = t.usage.as_ref().map_or(String::new(), |u| format!("{} of {} tokens ", count(u.read), count(u.cached + u.read)));
    v.bad.then(|| format!("↻ {n}read again: {}", v.text))
}

/// The length of a talk: 1 for its head, and for each part its text and 2 more.
fn units(t: &Talk) -> (usize, usize) {
    let sum = |it: &mut dyn Iterator<Item = &String>| it.filter(|s| !s.is_empty()).map(|s| s.len() + 2).sum::<usize>();
    (1 + sum(&mut prompt(t).iter().map(|p| &p.1)), sum(&mut t.out.iter().map(|o| &o.1)) + t.end.is_some() as usize)
}

/// How far a talk may be shown: a prompt only as far as the server has read it.
fn limit(t: &Talk, part: Option<f64>) -> usize {
    let (p, o) = units(t);
    let Some(x) = part.filter(|_| t.end.is_none() && t.first.is_none()) else { return p + o };
    let total = t.known.1 + prompt(t).iter().map(|p| p.1.len()).sum::<usize>();
    let mut left = ((total as f64 * x) as usize).saturating_sub(t.known.1);
    let mut u = 1;
    for s in prompt(t).iter().map(|p| &p.1).filter(|s| !s.is_empty()) {
        if left < s.len() {
            return if left == 0 { u } else { u + 1 + left };
        }
        left -= s.len();
        u += s.len() + 2;
    }
    u
}

fn is_writing(t: &Talk) -> bool {
    t.end.is_none() && t.first.is_some()
}

impl Feed {
    /// The talks in the order of the screen: by their first word, and the one being read last.
    /// One that waits for its turn is left out, but what was on the screen once stays there.
    fn sort(&mut self, talks: &[Arc<Talk>]) -> Vec<Arc<Talk>> {
        let mut v: Vec<&Arc<Talk>> = talks.iter().filter(|t| t.first.or(t.end).is_some()).collect();
        let place = |t: &Talk| t.first.or(t.end).unwrap_or(f64::MAX);
        v.sort_by(|a, b| place(a).total_cmp(&place(b)));
        let busy = v.iter().any(|t| is_writing(t));
        let known: HashSet<u64> = self.order.iter().copied().collect();
        let mut reading: Vec<&Arc<Talk>> = talks.iter().filter(|t| t.first.or(t.end).is_none()).collect();
        let any = busy || reading.iter().any(|t| known.contains(&t.id));
        let mut n = 0;
        reading.retain(|t| {
            n += 1;
            known.contains(&t.id) || (!any && n == 1)
        });
        v.extend(reading);
        self.order = v.iter().map(|t| t.id).collect();
        v.into_iter().cloned().collect()
    }

    /// Moves the cursor on. Called for each picture, but not while the screen is held still.
    pub fn advance(&mut self, talks: &[Arc<Talk>], part: Option<f64>, now: Instant) {
        let dt = self.last.replace(now).map_or(f64::MAX, |l| now.duration_since(l).as_secs_f64());
        self.part = part;
        let was_empty = self.order.is_empty();
        let v = self.sort(talks);
        if was_empty && dt < BREAK {
            // the first request of all, and somebody is watching
            self.cursor = v.first().map(|t| (t.id, 0));
        }
        let at = self.cursor.and_then(|(id, u)| Some((v.iter().position(|t| t.id == id)?, u)));
        let Some((mut i, mut u)) = at.filter(|_| dt < BREAK) else {
            // the first look, or the first after a break: right to the end
            self.cursor = v.last().map(|t| (t.id, limit(t, part)));
            return;
        };
        let lim: Vec<usize> = v.iter().map(|t| limit(t, part)).collect();
        u = u.min(units(&v[i]).0 + units(&v[i]).1);

        // the rows that are still to come, as places
        let (w, h) = (self.size.0.max(1), self.size.1.max(2) as f64);
        let mut rows = vec![];
        for (n, t) in v.iter().enumerate().skip(i) {
            let from = if n == i { u.max(1) } else { 0 };
            let e = self.rows_of(t, w);
            rows.extend(e.rows.iter().flatten().filter(|r| r.at >= from && r.at < lim[n]).map(|r| (n, r.at)));
        }
        let fastest = h / 2.0 * PICTURES;
        // far too much to scroll through: begin closer to the end, the rest is there to look back at
        let most = (fastest * BLOCK) as usize;
        if rows.len() > most {
            rows.drain(..rows.len() - most);
            (i, u) = rows[0];
        }
        self.pace = if rows.len() < 3 { 0.0 } else { self.pace }.max(rows.len() as f64 / BLOCK).clamp(ROWS.min(fastest), fastest);
        let step = self.pace * dt.min(2.0 / PICTURES) + self.rest.1;
        let stop = rows.get(step as usize).copied();
        self.rest.1 = match stop {
            // all these rows stand for one place in the text (the lines that an edit takes out): save up for them
            Some(s) if s <= (i, u) => step,
            Some(_) => step.fract(),
            None => 0.0,
        };

        let ahead = lim[i].saturating_sub(u) + lim[i + 1..].iter().sum::<usize>();
        let reading = part.is_some() && i + 1 == v.len();
        let speed = (ahead as f64 / if reading { CATCH_UP_READING } else { CATCH_UP }).max(SLOWEST);
        let step = speed * dt + self.rest.0;
        let was = (i, u);
        let mut n = (step as usize).min(ahead);
        self.rest.0 = if n == ahead { 0.0 } else { step.fract() };
        loop {
            let here = n.min(lim[i].saturating_sub(u));
            u += here;
            n -= here;
            // this one is shown as far as it goes: on to the next
            if n == 0 || i + 1 == v.len() {
                break;
            }
            i += 1;
            u = 0;
        }
        if let Some(stop) = stop {
            (i, u) = (i, u).min(stop.max(was));
        }
        self.cursor = Some((v[i].id, u));
    }

    /// True if the key was one for this tab.
    pub fn key(&mut self, k: KeyCode) -> bool {
        match k {
            KeyCode::Char('i') => pics::allow_web(),
            KeyCode::Char('f') => {
                self.raw = !self.raw;
                // the rows are others now, so a place among them means nothing
                self.forget();
            }
            KeyCode::Char('w') => {
                self.wrap = !self.wrap;
                self.side = 0;
                self.forget();
            }
            KeyCode::Char('x') => {
                self.why = !self.why;
                self.forget();
            }
            KeyCode::Char('o') => {
                self.no_outline = !self.no_outline;
                self.forget();
            }
            _ => return false,
        }
        true
    }

    /// An empty one that shows its text in the same way.
    pub fn another(&self) -> Self {
        Feed { raw: self.raw, wrap: self.wrap, no_outline: self.no_outline, why: self.why, ..Default::default() }
    }

    /// Takes over how another one shows its text.
    pub fn like(&mut self, o: &Feed) {
        if (self.raw, self.wrap, self.no_outline, self.why) != (o.raw, o.wrap, o.no_outline, o.why) {
            (self.raw, self.wrap, self.no_outline, self.why, self.side) = (o.raw, o.wrap, o.no_outline, o.why, 0);
            self.forget();
        }
    }

    /// The text flows in from its first word on, instead of being there at once.
    pub fn begin(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// The user looks back.
    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }

    fn forget(&mut self) {
        (self.held, self.hit) = (None, None);
        self.matches.clear();
    }

    /// Other requests are shown from now on: begin at their end.
    pub fn restart(&mut self) {
        self.forget();
        self.order.clear();
        (self.cursor, self.last, self.side) = (None, None, 0);
    }

    pub fn stop_search(&mut self) {
        self.search.clear();
        (self.hit, self.missed) = (None, false);
        self.matches.clear();
    }

    /// The row that an entry of the outline leads to.
    pub fn link(&self, x: u16, y: u16) -> Option<usize> {
        self.links.iter().find(|l| l.0.contains((x, y).into())).map(|l| l.1)
    }

    /// Brings a request to the top of the screen.
    pub fn show(&mut self, id: u64) {
        self.forget();
        self.held = Some((id, 0));
    }

    /// Brings a row to the top of the screen.
    pub fn show_row(&mut self, row: usize) {
        self.place(row, row < self.top);
    }

    fn place(&mut self, to: usize, back: bool) {
        self.held = if back || to < self.follow { self.starts.iter().rev().find(|s| s.1 <= to).map(|s| (s.0, to - s.1)) } else { None };
        // several keys can come before the next picture
        self.top = to.min(self.follow);
    }

    pub fn go(&mut self, m: Move, talks: &[Arc<Talk>]) {
        let top = self.top;
        let by = |n: isize| top.saturating_add_signed(n);
        let h = self.size.1 as isize;
        let next = |mut places: Vec<usize>, n: isize| {
            places.retain(|&p| if n < 0 { p < top } else { p > top });
            if n < 0 { places.last().copied().unwrap_or(0) } else { places.first().copied().unwrap_or(usize::MAX) }
        };
        let (to, back) = match m {
            Move::Line(n) => (by(n), n < 0),
            Move::Half(n) => (by(n * (h / 2).max(1)), n < 0),
            // two lines stay, to find the place again
            Move::Page(n) => (by(n * (h - 2).max(1)), n < 0),
            Move::Top => (0, true),
            Move::Bottom => (usize::MAX, false),
            Move::Part(n) => (next(self.parts(), n), n < 0),
            Move::Request(n) => (next(self.starts.iter().map(|s| s.1).collect(), n), n < 0),
            Move::Match(n) => match self.find(n, talks) {
                // some lines before it; it must not run away, so this always holds the text
                Some(row) => (row.saturating_sub(self.size.1 / 3).min(self.follow), true),
                None => return,
            },
            Move::Side(n) => {
                self.side = self.side.min(self.side_most).saturating_add_signed(n).min(self.side_most);
                return;
            }
        };
        self.place(to, back);
    }

    /// The request at the top of the screen.
    pub fn talk<'a>(&self, talks: &'a [Arc<Talk>]) -> Option<&'a Arc<Talk>> {
        let id = *self.order.get(self.marks[self.current()?].talk)?;
        talks.iter().find(|t| t.id == id)
    }

    /// What to copy, and its name.
    pub fn take(&self, what: Take, talks: &[Arc<Talk>]) -> Option<(String, String)> {
        let of = |m: &Mark| {
            let (out, h) = m.part?;
            let t = talks.iter().find(|t| Some(&t.id) == self.order.get(m.talk))?;
            Some((t, out, h.part))
        };
        let whole = |i: usize| {
            let (t, out, n) = of(&self.marks[i])?;
            let s = crate::save::no_pictures(text_of(t, out, n)).trim().to_string();
            Some((s, format!("the text of \"{}\"", name(t, out, n).0)))
        };
        // the code of a part, with its first and last row
        let code = |i: usize| -> Vec<(usize, usize, Code)> {
            let Some((t, out, n)) = of(&self.marks[i]) else { return vec![] };
            let Some(f) = self.rows.get(&t.id).and_then(|e| e.parts[out as usize].get(n)) else { return vec![] };
            let row = |b: usize| self.marks[i].row + f.1.rows.partition_point(|r| r.at <= b).max(1);
            code_blocks(text_of(t, out, n), mode(t, out, n)).into_iter().map(|c| (row(c.a), row(c.b.max(c.a + 1) - 1), c)).collect()
        };
        let named = |c: Code| {
            let n = c.text.lines().count();
            (c.text, format!("{n} line{} of code", if n == 1 { "" } else { "s" }))
        };
        let (top, end) = (self.top, self.top + self.size.1);
        let here = self.current()?;
        match what {
            Take::Part => {
                let i = (here..self.marks.len()).find(|&i| self.marks[i].part.is_some())?;
                whole(i)
            }
            Take::At(x, y) => {
                let row = top + y.checked_sub(self.area.y).filter(|_| self.area.contains((x, y).into()))? as usize;
                let i = self.marks.iter().rposition(|m| m.row <= row)?;
                code(i).into_iter().find(|c| (c.0..=c.1).contains(&row)).map(|c| named(c.2)).or_else(|| whole(i))
            }
            Take::Code => {
                // the descriptions of the tools are JSON, but nobody means those
                let code = |i: usize| if of(&self.marks[i]).is_some_and(|(t, out, n)| name(t, out, n).0 == "tools") { vec![] } else { code(i) };
                let seen = || (here..self.marks.len()).take_while(|&i| self.marks[i].row < end).flat_map(code).find(|c| c.1 >= top && c.0 < end);
                let on_screen = if self.held.is_some() { seen() } else { None };
                let before = || (0..=here).rev().find_map(|i| code(i).into_iter().rfind(|c| c.0 < end));
                on_screen.or_else(before).map(|c| named(c.2))
            }
        }
    }

    /// The rows with a heading of a part.
    fn parts(&self) -> Vec<usize> {
        self.marks.iter().filter(|m| m.part.is_some()).map(|m| m.row).collect()
    }

    /// The next row with the searched text, from the last match or the top of the screen on. Goes round at the ends.
    fn find(&mut self, n: isize, talks: &[Arc<Talk>]) -> Option<usize> {
        let q = self.search.to_lowercase();
        let v = self.sort(talks);
        let last = self.cursor.and_then(|c| v.iter().position(|t| t.id == c.0)).unwrap_or(v.len());
        let (w, cursor) = (self.size.0, self.cursor);
        let (mut all, mut starts, mut row) = (vec![], vec![], 0usize);
        for (i, t) in v.iter().enumerate().take(last + 1).filter(|_| w > 0 && !q.is_empty()) {
            let upto = cursor.filter(|_| i == last).map_or(usize::MAX, |c| c.1.max(1));
            starts.push((t.id, row));
            let e = self.rows_of(t, w);
            for (k, r) in e.rows.iter().flat_map(|v| v.iter().take_while(|r| r.at < upto)).enumerate() {
                if matches!(r.what, What::Text(..))
                    && let s = line(t, e, r, upto, w, 0).to_string().to_lowercase()
                    && let Some(at) = s.find(&q)
                {
                    let slides = matches!(r.what, What::Text(out, i, n) if e.parts[out as usize][i].1.rows[n].slides.is_some());
                    all.push((row, (t.id, k), if slides { s[..at + q.len()].width() } else { 0 }));
                }
                row += 1;
            }
        }
        self.missed = all.is_empty();
        self.matches = all.iter().map(|m| m.1).collect();
        if self.missed {
            self.hit = None;
            return None;
        }
        (self.starts, self.follow) = (starts, row.saturating_sub(self.size.1));
        let seen = |r: usize| (self.top..self.top + self.size.1).contains(&r);
        let was = self.hit.and_then(|h| all.iter().position(|m| m.1 == h.0)).filter(|&i| seen(all[i].0));
        let i = match (was, n < 0) {
            (Some(i), false) => (i + 1) % all.len(),
            (Some(i), true) => (i + all.len() - 1) % all.len(),
            (None, false) => all.iter().position(|m| m.0 >= self.top).unwrap_or(0),
            (None, true) => all.iter().rposition(|m| m.0 < self.top).unwrap_or(all.len() - 1),
        };
        self.hit = Some((all[i].1, i + 1, all.len()));
        // far at the side: go there too
        self.side = if all[i].2 > w { all[i].2.saturating_sub(w * 2 / 3) } else { 0 };
        Some(all[i].0)
    }

    fn rows_of(&mut self, t: &Talk, w: usize) -> &Rows {
        let (p, o) = units(t);
        let raw = self.raw;
        let e = self.rows.entry(t.id).or_default();
        let look = |out: bool, i: usize| if raw { Mode::Raw } else { mode(t, out, i) };
        let again = reread(t);
        if e.reread != again {
            e.reread = again;
            e.made_for[0] = None;
        }
        // a picture takes at most a good half of the screen
        let room = Room { w, rows: (self.size.1 * 3 / 5).clamp(3, 40), cell: self.cell.unwrap_or(Room::default().cell), wrap: self.wrap || raw };
        let now = pics::version();
        if e.pics != now {
            e.pics = now;
            for i in 0..2 {
                if e.parts[i].iter().any(|p| p.1.pictures) {
                    e.made_for[i] = None;
                }
            }
        }
        if e.made_for[0] != Some((room, raw, p)) {
            e.made_for[0] = Some((room, raw, p));
            e.parts[0].clear();
            if e.files.0.is_empty() {
                e.files.0 = files_before(t);
            }
            let before = std::mem::take(&mut e.files.0);
            let paths = paths(t);
            let mut v = vec![Row { at: 0, what: What::Blank }, Row { at: 0, what: What::Head }];
            if e.reread.is_some() {
                v.push(Row { at: 0, what: What::Reread });
            }
            e.heads[0].clear();
            add_rows(
                &mut v,
                &mut e.heads[0],
                &mut e.parts[0],
                1,
                false,
                prompt(t).iter().enumerate().map(|(i, p)| (look(false, i), p.1.as_str())),
                &|i| (before.get(&i).cloned(), paths.get(&i).cloned()),
                room,
                false,
            );
            e.rows[0] = v;
            e.files.0 = before;
        }
        // the answer can change its parts without a new length, so a running one is always looked at
        let growing = t.end.is_none();
        if e.made_for[1] != Some((room, raw, p + o)) || growing {
            if e.made_for[1].map(|m| (m.0, m.1)) != Some((room, raw)) {
                e.parts[1].clear();
            }
            e.made_for[1] = Some((room, raw, p + o));
            if e.files.1.is_none() && t.out.iter().any(|o| o.0 == Kind::Tool) {
                e.files.1 = Some(Arc::new(Files::of(&t.all)));
            }
            let known = e.files.1.clone();
            let mut v = vec![];
            e.heads[1].clear();
            let at = add_rows(
                &mut v,
                &mut e.heads[1],
                &mut e.parts[1],
                p,
                true,
                t.out.iter().enumerate().map(|(i, o)| (look(true, i), o.1.as_str())),
                &|_| (known.clone(), None),
                room,
                growing,
            );
            if t.end.is_some() && t.state != End::Done {
                v.push(Row { at, what: What::End });
            }
            e.own = v.len();
            e.rows[1] = v;
        }
        // these change all the time and are few, so they are always made again
        e.rows[1].truncate(e.own);
        e.boxes.clear();
        if let Some(r) = self.runs.get(&t.id).filter(|_| t.end.is_some()) {
            e.boxes.extend(r.iter().flat_map(|r| command_box(r, w, self.size.1, self.now)));
            e.rows[1].extend((0..e.boxes.len()).map(|n| Row { at: p + o - 1, what: What::Command(n) }));
        }
        e
    }

    pub fn draw(&mut self, f: &mut Frame, a: Rect, note: &Note, talks: &[Arc<Talk>], now: f64) {
        self.now = now;
        self.spots.clear();
        self.links.clear();
        self.bar = None;
        (self.sign, self.area) = (Rect::ZERO, Rect::ZERO);
        let v = self.sort(talks);
        let outline = !self.no_outline && !self.small && !v.is_empty() && a.width >= TEXT + OUTLINE;
        let [a, side] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(if outline { OUTLINE } else { 0 })]).areas(a);
        // inside the border, and a space on each side
        self.gutter = if self.why { (a.width.saturating_sub(4) / 3).min(28) } else { 0 };
        let size = (a.width.saturating_sub(4 + self.gutter) as usize, a.height.saturating_sub(2) as usize);
        if size.0 != self.size.0 {
            // the matches are on other rows now
            self.hit = None;
            self.matches.clear();
        }
        self.size = size;
        self.rows.retain(|id, _| v.iter().any(|t| t.id == *id));
        let Some(last) = v.last() else {
            self.starts.clear();
            self.marks.clear();
            return f.render_widget(
                Paragraph::new(explain(note)).wrap(Wrap { trim: false }).block(panel("Live".bold(), a.width).padding(Padding::horizontal(1))),
                a,
            );
        };
        let writing = v.iter().rfind(|t| is_writing(t));
        let focus = writing.unwrap_or(last);
        let title = Line::from(self.title(focus, &v, talks.len() - v.len(), note, now, a.width));
        // the server goes to the border below if there was no room for it
        let on = self.names.get(&focus.who.place).map(|n| format!(" on {n} ")).filter(|n| !title.to_string().contains(n.trim_end()));
        let b = panel(title, a.width);
        let inner = b.inner(a);
        let inner = Rect { x: inner.x + self.gutter.min(inner.width), width: inner.width.saturating_sub(self.gutter), ..inner };
        let rows = self.text(f, inner, &v, self.cursor.unwrap_or((last.id, usize::MAX)));
        self.area = inner;
        let side_line = self.side_line();
        self.sign = sign_at(a, &side_line);
        let mut place = self.place_line(&v, rows, a.width);
        if let Some(on) = on.filter(|n| place.width() + n.width() + side_line.width() + 4 <= a.width as usize) {
            place.push_span(format!("─{on}").fg(DIM));
        }
        let b = b.title_bottom(place).title_bottom(side_line.right_aligned());
        f.render_widget(b, a);
        self.draw_bar(f, a, &v, rows);
        self.outline(f, side, &v, now);
    }

    /// The mark of the part that is at the top of the screen, or the last one if the text is followed.
    fn current(&self) -> Option<usize> {
        match self.held {
            None => self.marks.len().checked_sub(1),
            // the head of a request has an empty row before it
            Some(_) => self.marks.iter().rposition(|m| m.row <= self.top + m.part.is_none() as usize).or(Some(0)).filter(|_| !self.marks.is_empty()),
        }
    }

    /// Where the screen is in the text: the part, the request and the line.
    fn place_line(&self, v: &[Arc<Talk>], rows: usize, w: u16) -> Line<'static> {
        let Some(m) = self.current().map(|i| self.marks[i]) else { return "".into() };
        let mut l = vec![" ".into()];
        if let Some((out, h)) = m.part {
            let (n, c) = name(&v[m.talk], out, h.part);
            l.push(n.to_string().fg(c).bold());
            l.push("  ".into());
        }
        l.push(format!("request {} of {}", m.talk + 1, v.len()).fg(DIM));
        if rows > self.size.1 && w > 70 {
            let to = (self.top + self.size.1).min(rows);
            l.push(format!("  row {to} of {rows}, {}%", to * 100 / rows).fg(DIM));
        }
        if !self.small && w > 90 {
            match crate::textlog::state() {
                Some(None) => l.push("  ● text log".fg(DIM)),
                Some(Some(e)) => l.push(format!("  text log: {}", shorten(&e, 40)).fg(WARN)),
                None => {}
            }
        }
        l.push(" ".into());
        l.into()
    }

    /// Shown only if some line goes on at the side.
    fn side_line(&self) -> Line<'static> {
        if self.side_most == 0 {
            return "".into();
        }
        let x = self.side.min(self.side_most);
        let arrow = |on: bool, s: &str| s.to_string().fg(if on { WARN } else { DIM });
        vec![arrow(x > 0, " ◀ "), format!("column {}", x + 1).fg(DIM), arrow(x < self.side_most, " ▶ ")].into()
    }

    /// The scroll bar on the right border: the colours of the parts, with a sign where a request
    /// begins, an error is, or the search found something.
    fn draw_bar(&mut self, f: &mut Frame, a: Rect, v: &[Arc<Talk>], rows: usize) {
        let area = Rect::new(a.right().saturating_sub(1), a.y + 1, 1, a.height.saturating_sub(2)).intersection(a);
        let vis = self.size.1;
        if rows <= vis || area.is_empty() {
            return;
        }
        let bar = Bar { area, from: self.top, vis, rows };
        let h = area.height as usize;
        // for each cell of the bar: its colour and its sign
        let mut cells = vec![(DIM, "│"); h];
        let cell = |row: usize| (row * h / rows).min(h - 1);
        for (i, m) in self.marks.iter().enumerate() {
            let c = m.part.map_or(DIM, |(out, p)| name(&v[m.talk], out, p.part).1);
            let to = self.marks.get(i + 1).map_or(rows, |n| n.row);
            cells[cell(m.row)..=cell(to.max(m.row + 1) - 1)].iter_mut().for_each(|x| x.0 = c);
        }
        let (a, b) = bar.thumb();
        cells[a..b].iter_mut().for_each(|x| x.1 = "█");
        for m in self.marks.iter().filter(|m| m.part.is_none()) {
            let bad = matches!(v[m.talk].state, End::Error(_) | End::Cut);
            let c = &mut cells[cell(m.row)];
            if bad {
                *c = (state_colour(&v[m.talk]), "✖");
            } else if c.1 == "│" {
                *c = (Color::Reset, "┤");
            }
        }
        for (id, k) in &self.matches {
            if let Some(s) = self.starts.iter().find(|s| s.0 == *id) {
                cells[cell(s.1 + k)] = (WARN, "◆");
            }
        }
        for (i, (c, s)) in cells.into_iter().enumerate() {
            f.buffer_mut()[(area.x, area.y + i as u16)].set_symbol(s).set_fg(c);
        }
        self.bar = Some(bar);
    }

    /// The list of requests and their parts. A click on one leads there.
    fn outline(&mut self, f: &mut Frame, a: Rect, v: &[Arc<Talk>], now: f64) {
        if a.width < 10 || a.height < 3 {
            return;
        }
        let b = panel(vec!["Outline".bold(), "  o hides it".fg(DIM)], a.width);
        let area = b.inner(a);
        f.render_widget(b, a);
        let (w, h) = (area.width as usize, area.height as usize);
        let cur = self.current().unwrap_or(0);
        let from = cur.saturating_sub(h * 2 / 3).min(self.marks.len().saturating_sub(h));
        for (y, (i, m)) in self.marks.iter().enumerate().skip(from).take(h).enumerate() {
            let t = &v[m.talk];
            let long = |s: f64| if s >= 0.05 { dur(s) } else { String::new() };
            let (left, c, right) = match m.part {
                None => {
                    let who = if program(&t.who, &t.from).is_empty() { "request" } else { program(&t.who, &t.from) };
                    (format!("● {} {who}", &clock(t.start)), state_colour(t), long(t.end.unwrap_or(now) - t.start))
                }
                Some((out, p)) => {
                    let (n, c) = name(t, out, p.part);
                    let time = time_of(t, out, p.part).map_or(String::new(), long);
                    (format!("  ▎{n}"), c, format!("{}w {time:>6}", count(p.words as u64)))
                }
            };
            let room = w.saturating_sub(right.width() + 1);
            let left = fit(&left, room);
            let gap = " ".repeat(w.saturating_sub(left.width() + right.width()));
            let l = if i == cur {
                Line::from(format!("{left}{gap}{right}")).fg(Color::Black).bg(c)
            } else {
                Line::from(vec![left.fg(c), gap.into(), right.fg(DIM)])
            };
            let r = Rect::new(area.x, area.y + y as u16, area.width, 1);
            f.render_widget(l, r);
            self.links.push((r, m.row));
        }
    }

    fn title(&self, t: &Talk, v: &[Arc<Talk>], waiting: usize, note: &Note, now: f64, width: u16) -> Vec<Span<'static>> {
        let part = self.part.filter(|_| t.first.is_none());
        let (st, c) = match (&t.state, t.out.last()) {
            (End::Done, _) => ("finished", OK),
            (End::Cut, _) => ("stopped early", WARN),
            (End::Error(_), _) => ("error", BAD),
            (_, None) if part.is_some() => ("reading", PROMPT),
            (_, None) if self.label.is_some() => ("waiting", PROMPT),
            (_, None) => (if t.streams { "waiting for the first word" } else { "working, the answer comes in one piece" }, PROMPT),
            (_, Some((Kind::Thinking, _))) => ("thinking", Color::Blue),
            (_, Some((Kind::Answer | Kind::Turn(_), _))) => ("writing", GEN),
            (_, Some((Kind::Tool, _))) => ("calling a tool", WARN),
        };
        let mut s = vec![format!("● {st}").fg(c).bold()];
        if let Some(p) = part.filter(|_| t.end.is_none()) {
            s.push(format!(" about {:.0}%", p * 100.0).fg(c));
        }
        s.push(format!("  {}", dur(t.end.unwrap_or(now) - t.start)).into());
        // what can be left out if there is no room, the first of it with the lowest number
        let mut least: Vec<(u8, usize)> = vec![];
        let label = self.label.as_ref().map(|l| {
            s.push("".into());
            (s.len() - 1, l)
        });
        if !t.from.is_empty() {
            least.push((2, s.len()));
            s.push(format!("  {}{}", if self.label.is_some() { "" } else { "for " }, program(&t.who, &t.from)).fg(DIM));
        }
        if let Some(n) = self.names.get(&t.who.place) {
            least.push((3, s.len()));
            s.push(format!("  on {n}").fg(DIM));
        }
        if let Some(o) = &self.only {
            s.push(format!("  only {}", o.chars().take(30).collect::<String>()).fg(WARN));
        }
        if let Some(how) = self.loops.get(&t.id) {
            s.push(format!("  goes round in circles: {how}").fg(BAD).bold());
        }
        if self.raw {
            s.push("  raw text, f formats it".fg(WARN));
        }
        if !self.search.is_empty() {
            let n = match self.hit {
                Some(h) => format!(" {} of {}", h.1, h.2),
                None if self.missed => " not found".into(),
                None => String::new(),
            };
            s.push(format!("  \"{}\"{n}", self.search).fg(WARN));
        }
        if waiting > 0 {
            s.push(format!("  +{waiting} waiting").fg(WARN));
        }
        if self.held.is_some() {
            s.push("  looking back, End follows".fg(WARN));
        } else if v.len() > 1 && self.small {
            least.push((0, s.len()));
            s.push(format!("  {} requests", v.len()).fg(DIM));
        } else if v.len() > 1 {
            least.push((1, s.len()));
            s.push(format!("  {} requests", v.len()).fg(DIM));
            least.push((0, s.len()));
            s.push(", ↑ to look back".fg(DIM));
        }
        if !matches!(note, Note::On | Note::Starting) {
            s.push("  not listening now".fg(WARN));
        }
        // the corners of the panel, and a space beside each
        let room = width.saturating_sub(4) as usize;
        let used = |s: &[Span]| s.iter().map(|s| s.width()).sum::<usize>();
        // the name of a session can be shortened, but not to nothing
        let named = |most: usize| label.map_or(0, |(_, l)| l.width().min(most) + 2);
        least.sort();
        for (n, i) in least {
            // the server is worth more than the end of the name
            if used(&s) + named(if n == 3 { 12 } else { 40 }) > room {
                s[i] = "".into();
            }
        }
        if let Some((i, l)) = label {
            let room = room.saturating_sub(used(&s) + 2);
            if room >= 6 {
                s[i] = format!("  {}", fit(l, room)).fg(Color::Reset).bold();
            }
        }
        s
    }

    /// Draws the talks as one text, up to the cursor. Returns the number of its rows.
    fn text(&mut self, f: &mut Frame, a: Rect, v: &[Arc<Talk>], cursor: (u64, usize)) -> usize {
        let (w, h) = self.size;
        if w == 0 || h == 0 {
            self.marks.clear();
            return 0;
        }
        let end = v.iter().position(|t| t.id == cursor.0).unwrap_or(v.len() - 1);
        // rows of each talk that are shown, and the units up to which they are
        let mut shown = vec![];
        let mut marks = vec![];
        let (mut n, mut starts) = (0usize, vec![]);
        for (i, t) in v[..=end].iter().enumerate() {
            let upto = if i == end { cursor.1.max(1) } else { usize::MAX };
            let e = self.rows_of(t, w);
            let k: [usize; 2] = [0, 1].map(|o| e.rows[o].partition_point(|r| r.at < upto));
            // an empty row comes first
            marks.push(Mark { row: n + 1, talk: i, part: None });
            for (o, before) in [(0, n), (1, n + k[0])] {
                let seen = e.heads[o].iter().filter(|h| h.row < k[o]);
                marks.extend(seen.map(|h| Mark { row: before + h.row, talk: i, part: Some((o == 1, *h)) }));
            }
            let k = k[0] + k[1];
            starts.push((t.id, n));
            shown.push((n, k, upto));
            n += k;
        }
        let follow = n.saturating_sub(h);
        let top = self.held.map_or(follow, |(id, row)| starts.iter().find(|s| s.0 == id).map_or(0, |s| s.1 + row).min(follow));
        (self.top, self.follow, self.starts, self.marks) = (top, follow, starts, marks);
        // how far the lines on the screen go on at the side
        let mut most = 0;
        for (t, (start, k, _)) in v.iter().zip(&shown) {
            let (from, to) = (top.saturating_sub(*start).min(*k), (top + h).saturating_sub(*start).min(*k));
            let e = &self.rows[&t.id];
            for r in e.rows.iter().flatten().take(to).skip(from) {
                if let What::Text(out, i, n) = r.what
                    && let row = &e.parts[out as usize][i].1.rows[n]
                    && row.slides.is_some()
                {
                    most = most.max(row.width(if out { &t.out[i].1 } else { &prompt(t)[i].1 }).saturating_sub(w));
                }
            }
        }
        self.side_most = most;
        let x = self.side.min(most);
        let mut lines = vec![];
        let mut strips = vec![];
        let mut whys: Vec<(String, bool)> = vec![];
        for (t, (start, k, upto)) in v.iter().zip(shown) {
            let from = top.saturating_sub(start).min(k);
            let to = (top + h).saturating_sub(start).min(k);
            let e = &self.rows[&t.id];
            for (n, r) in e.rows.iter().flatten().enumerate().take(to).skip(from) {
                // a colour at the edge tells whose text it is
                if let What::Title(out, i) | What::Text(out, i, _) = r.what {
                    f.buffer_mut()[(a.x, a.y + lines.len() as u16)].set_symbol("▎").set_fg(name(t, out, i).1);
                }
                if self.hit.is_some_and(|h| h.0 == (t.id, n)) {
                    f.buffer_mut()[(a.x, a.y + lines.len() as u16)].set_symbol("▶").set_fg(WARN);
                }
                if let What::Text(out, i, n) = r.what
                    && let Some(p) = &e.parts[out as usize][i].1.rows[n].pic
                {
                    strips.push((a.y + lines.len() as u16, p.clone()));
                }
                if self.gutter > 0 {
                    whys.push(match r.what {
                        What::Text(out, i, n) => {
                            let (mode, f) = &e.parts[out as usize][i];
                            let (row, s) = (&f.rows[n], if out { &t.out[i].1 } else { &prompt(t)[i].1 });
                            match row.gap(s, *mode) {
                                // the language is in the words already
                                Some(Gap::Lang) => (row.why.words(), true),
                                Some(g) => (format!("{} · {}", g.words(), row.why.what), true),
                                None => (row.why.words(), false),
                            }
                        }
                        _ => Default::default(),
                    });
                }
                let l = line(t, e, r, upto, w, x);
                if l.width() > w {
                    f.buffer_mut()[(a.right() - 1, a.y + lines.len() as u16)].set_symbol("›").set_fg(WARN);
                }
                lines.push(l);
            }
        }
        f.render_widget(Paragraph::new(lines), Rect::new(a.x + 1, a.y, w as u16, a.height));
        let mut last = "";
        for (i, (s, bad)) in whys.iter().enumerate() {
            // once for all rows that have the same
            if s != last {
                let room = self.gutter.saturating_sub(1);
                let l = shorten(s, room as usize).fg(if *bad { WARN } else { DIM });
                f.render_widget(Paragraph::new(Line::from(l)), Rect::new(a.x - self.gutter, a.y + i as u16, room, 1));
            }
            last = s;
        }
        if !self.search.is_empty() {
            mark(f.buffer_mut(), Rect::new(a.x + 1, a.y, w as u16, a.height), &self.search);
        }
        for (y, s) in strips {
            let cols = s.cols.min(w as u16);
            if !self.sharp {
                // two fields in each character, one above the other
                let fields = (s.cols as u32, s.rows as u32 * 2);
                for x in 0..cols {
                    let c = |half| {
                        let [r, g, b] = s.pic.colour(x as u32, s.row as u32 * 2 + half, fields);
                        Color::Rgb(r, g, b)
                    };
                    f.buffer_mut()[(a.x + 1 + x, y)].set_symbol("▀").set_fg(c(0)).set_bg(c(1));
                }
                continue;
            }
            match self.spots.last_mut() {
                Some(l) if l.pic.id == s.pic.id && l.y + l.count == y && l.from + l.count == s.row => l.count += 1,
                _ => self.spots.push(Spot { pic: s.pic, x: a.x + 1, y, cols, rows: s.rows, from: s.row, count: 1 }),
            }
        }
        n
    }
}

/// Where a sign at the right end of the bottom border is.
pub fn sign_at(panel: Rect, l: &Line) -> Rect {
    let w = (l.width() as u16).min(panel.width.saturating_sub(2));
    Rect::new(panel.right().saturating_sub(1 + w), panel.bottom().saturating_sub(1), w, 1)
}

/// The program that sent a request.
pub fn program<'a>(who: &'a crate::who::Who, from: &'a str) -> &'a str {
    if ["", "began earlier"].contains(&who.harness.as_str()) { from } else { &who.harness }
}

/// As much as there is room for, with a sign if something is missing.
fn fit(s: &str, w: usize) -> String {
    if s.width() > w { shorten(s, w.saturating_sub(1)) + "…" } else { s.to_string() }
}

/// The first `w` columns.
pub fn shorten(s: &str, w: usize) -> String {
    let mut n = 0;
    s.chars()
        .take_while(|c| {
            n += c.width().unwrap_or(0);
            n <= w
        })
        .collect()
}

/// Marks the searched text where it is on the screen.
fn mark(b: &mut Buffer, a: Rect, search: &str) {
    let q = search.to_lowercase();
    for y in a.top()..a.bottom() {
        // the text of the row, and the column of each of its bytes
        let (mut s, mut cols) = (String::new(), vec![]);
        for x in a.left()..a.right() {
            s.push_str(&b[(x, y)].symbol().to_lowercase());
            cols.resize(s.len(), x);
        }
        for (i, m) in s.match_indices(&q) {
            for &x in &cols[i..i + m.len()] {
                b[(x, y)].set_fg(Color::Black).set_bg(WARN);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// Formats the parts, with what is left of the last time, and lists their rows. Returns the units.
fn add_rows<'a>(
    v: &mut Vec<Row>,
    heads: &mut Vec<Head>,
    done: &mut Vec<(Mode, Formatter)>,
    mut at: usize,
    out: bool,
    parts: impl Iterator<Item = (Mode, &'a str)>,
    files: &dyn Fn(usize) -> (Option<Arc<Files>>, Option<String>),
    room: Room,
    growing: bool,
) -> usize {
    let mut n = 0;
    for (i, (mode, s)) in parts.enumerate() {
        n = i + 1;
        if done.get(i).is_none_or(|d| d.0 != mode) {
            done.truncate(i);
            let mut f = Formatter::new(mode, room);
            let (known, path) = files(i);
            f.files = known.filter(|_| mode == Mode::Call).unwrap_or_default();
            f.path = path;
            done.push((mode, f));
        }
        if s.is_empty() {
            continue;
        }
        let f = &mut done[i].1;
        f.update(s, growing);
        heads.push(Head { row: v.len(), part: i, words: s.split_ascii_whitespace().count(), lines: s.trim_end().bytes().filter(|&b| b == b'\n').count() + 1 });
        v.push(Row { at, what: What::Title(out, i) });
        v.extend(f.rows.iter().enumerate().map(|(n, r)| Row { at: at + 1 + r.at, what: What::Text(out, i, n) }));
        at += s.len() + 2;
    }
    done.truncate(n);
    at
}

/// What the conversation has shown of files, before each call in the prompt that may change one.
fn files_before(t: &Talk) -> HashMap<usize, Arc<Files>> {
    let edits = |m: &Msg| m.0 == "tool call" && ["\"input\"", "\"patch\"", "old", "diff"].iter().any(|k| m.1.contains(k));
    let Some(last) = prompt(t).iter().rposition(edits) else { return HashMap::new() };
    let mut f = Files::of(&t.all[..t.known.0.min(t.all.len())]);
    let mut out = HashMap::new();
    for (i, m) in prompt(t).iter().enumerate().take(last + 1) {
        if edits(m) {
            out.insert(i, Arc::new(f.clone()));
        }
        f.add(&m.0, &m.1);
    }
    out
}

/// The files that the answers of tools in the prompt are about, if the calls name them.
fn paths(t: &Talk) -> HashMap<usize, String> {
    let known = t.known.0.min(t.all.len());
    // the calls may be older than what is new in this prompt
    let from = t.all[..known].iter().rposition(|m| !["tool", "tool call"].contains(&m.0.as_str())).map_or(0, |n| n + 1);
    let (mut open, mut out) = (std::collections::VecDeque::new(), HashMap::new());
    let old = t.all[from..known].iter().map(|m| (None, m));
    for (i, m) in old.chain(prompt(t).iter().enumerate().map(|(i, m)| (Some(i), m))) {
        match m.0.as_str() {
            "tool call" => open.push_back(&m.1),
            "tool" => {
                let path = open.pop_front().and_then(|c| {
                    let v: serde_json::Value = serde_json::from_str(&c[c.find('{')?..]).ok()?;
                    ["path", "file_path", "filePath", "filepath", "target_file", "file"].iter().find_map(|k| v[*k].as_str()).map(String::from)
                });
                if let (Some(i), Some(p)) = (i, path) {
                    out.insert(i, p);
                }
            }
            _ => open.clear(),
        }
    }
    out
}

/// A row as it looks when the text is shown up to `upto`.
fn line(t: &Talk, e: &Rows, r: &Row, upto: usize, w: usize, x: usize) -> Line<'static> {
    let style = |k: Kind| if k == Kind::Thinking { Style::new().fg(Color::Gray).italic() } else { Style::new() };
    match r.what {
        What::Blank => "".into(),
        What::Head => {
            let mut s = format!("━━ {} ", clock(t.start));
            if !t.from.is_empty() {
                s.push_str(&format!("{} ", program(&t.who, &t.from)));
            }
            if t.prompt.is_none() {
                s.push_str("(the request was not seen) ");
            } else if t.known.0 > 0 {
                let (n, c, many) = (t.known.0, count(t.known.1 as u64), if t.known.0 == 1 { "" } else { "s" });
                let words = [
                    format!("({n} earlier message{many}, {c} characters, not repeated) "),
                    format!("({n} earlier message{many} not repeated) "),
                    format!("(+{n}) "),
                ];
                s.push_str(words.iter().find(|x| s.width() + x.width() <= w).unwrap_or(&words[2]));
            }
            let n = w.saturating_sub(s.width());
            Line::from(s + &"━".repeat(n)).fg(DIM)
        }
        What::Reread => e.reread.clone().unwrap_or_default().fg(WARN).into(),
        What::Title(out, i) => {
            let (n, c) = name(t, out, i);
            let mut notes = vec![];
            if let Some(h) = e.heads[out as usize].iter().find(|h| h.part == i) {
                let many = |n: usize, s: &str| format!("{} {s}{}", count(n as u64), if n == 1 { "" } else { "s" });
                notes.extend([format!("  {}", many(h.words, "word")), format!(", {}", many(h.lines, "line"))]);
            }
            if let Some(s) = time_of(t, out, i).filter(|s| *s >= 0.05) {
                notes.push(format!(", {}", dur(s)));
            }
            if let (true, 0, Some(first), true) = (out, i, t.first.filter(|f| f - t.start >= 0.05), t.streams) {
                notes.push(format!(", began after {}", dur(first - t.start)));
            }
            // the last ones matter least
            while !notes.is_empty() && 3 + n.width() + notes.iter().map(|n| n.width()).sum::<usize>() > w {
                notes.pop();
            }
            let note = notes.concat();
            Line::from(vec!["── ".fg(DIM), n.to_string().fg(c).bold(), note.fg(DIM)])
        }
        What::Text(out, i, n) => {
            let (s, st) = if out {
                (&t.out[i].1, style(t.out[i].0))
            } else {
                (&prompt(t)[i].1, style(if prompt(t)[i].0 == "thinking" { Kind::Thinking } else { Kind::Answer }))
            };
            let f = &e.parts[out as usize][i].1.rows[n];
            f.line(s, f.at.saturating_add(upto - r.at), st, x)
        }
        What::End => match &t.state {
            End::Error(e) => format!("── error: {e}").fg(BAD).into(),
            _ => "── stopped early".fg(WARN).into(),
        },
        What::Command(n) => e.boxes[n].clone(),
    }
}

/// A command at work, with the last lines of what it prints. Without those only one row.
fn command_box(r: &Run, w: usize, h: usize, now: f64) -> Vec<Line<'static>> {
    let time = dur((r.end.unwrap_or(now) - r.start).max(0.0));
    let turn = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][(now * 10.0) as usize % 10];
    let (sign, c) = match (r.end, r.ok) {
        (None, _) => (turn, WARN),
        (_, Some(false)) => ("✗", BAD),
        (_, Some(true)) => ("✓", DIM),
        _ => ("■", DIM),
    };
    let state = match (r.end, r.ok) {
        (None, _) if r.seen => format!("running {time}"),
        (None, _) => format!("asked for, {time} ago"),
        (_, Some(false)) => format!("failed after {time}"),
        _ => format!("ended after {time}"),
    };
    if !r.open {
        let first = fit(r.command.lines().next().unwrap_or(""), w.saturating_sub(state.width() + 6).max(12));
        let mut v = vec!["".into(), Line::from(vec![format!("{sign} ").fg(c), "$ ".fg(DIM), first.bold(), format!("  {state}").fg(c)])];
        if r.end.is_none() {
            let more = match crate::addon::missing(&r.harness) {
                Some(n) => format!("  to see its output here: llamatop --connect {n}"),
                None => "  its output comes with the next request".into(),
            };
            v.push(fit(&more, w).fg(DIM).into());
        }
        return v;
    }
    if w < 12 {
        return vec![];
    }
    let inner = w - 4;
    let edge = |a: &str, words: Vec<Span<'static>>, z: &str| {
        let n = w.saturating_sub(3 + words.iter().map(|s| s.width()).sum::<usize>());
        let mut v = vec![format!("{a}─").fg(c)];
        v.extend(words);
        v.push(format!("{}{z}", "─".repeat(n)).fg(c));
        Line::from(v)
    };
    let row = |s: Vec<Span<'static>>| {
        let n = inner.saturating_sub(s.iter().map(|s| s.width()).sum::<usize>());
        let mut v = vec!["│ ".fg(c)];
        v.extend(s);
        v.push(format!("{} │", " ".repeat(n)).fg(c));
        Line::from(v)
    };
    let mut v = vec!["".into(), edge("╭", vec![" running a command ".fg(c)], "╮")];
    if r.end.is_some() {
        v[1] = edge("╭", vec![" command ".fg(c)], "╮");
    }
    let command: Vec<&str> = r.command.lines().collect();
    for (i, l) in command.iter().take(4).enumerate() {
        let more = command.len().saturating_sub(4);
        let more = if i < 3 || more == 0 { String::new() } else { format!(" … {more} more line{}", if more == 1 { "" } else { "s" }) };
        let l = fit(&l.replace('\t', "    "), inner.saturating_sub(2 + more.width()).max(4));
        v.push(row(vec![if i == 0 { "$ " } else { "  " }.fg(DIM), l.bold(), more.fg(DIM)]));
    }
    v.push(edge("├", vec![" output ".fg(c)], "┤"));
    let most = (h / 2).clamp(4, 14);
    let hidden = r.lines.len().saturating_sub(most);
    if hidden + r.before > 0 {
        let n = hidden + r.before;
        v.push(row(vec![format!("… {} earlier line{}", count(n as u64), if n == 1 { "" } else { "s" }).fg(DIM).italic()]));
    }
    v.extend(r.lines[hidden..].iter().map(|l| row(vec![fit(l, inner).into()])));
    if r.lines.is_empty() {
        v.push(row(vec![if r.end.is_some() { "nothing" } else { "nothing yet" }.fg(DIM).italic()]));
    }
    v.push(edge("╰", vec![format!(" {sign} {state} ").fg(c)], "╯"));
    v
}

/// What is missing for a tab that shows the traffic.
pub fn explain_to(f: &mut Frame, a: Rect, title: &'static str, n: &Note) {
    f.render_widget(Paragraph::new(explain(n)).wrap(Wrap { trim: false }).block(panel(title.bold(), a.width).padding(Padding::horizontal(1))), a);
}

fn explain(n: &Note) -> Vec<Line<'static>> {
    let l = |t: &str| Line::from(t.to_string());
    match n {
        Note::On | Note::Starting => vec![
            l(if *n == Note::On { "Waiting for the next request." } else { "Starting…" }).fg(DIM),
            l("The prompt, the thinking and the answer show up here while they go through the server.").fg(DIM),
        ],
        Note::Elsewhere => vec![
            l("The programs that use this server do not reach it through your tunnel, which leads to another port.").fg(DIM),
            l("So their text does not come through this machine. What the server does shows below.").fg(DIM),
        ],
        Note::Off(why) => vec![l(&crate::logs::sanitize(why)).fg(WARN)],
        Note::NeedsGrant(p) => vec![
            l("To show the text, llamatop reads the network traffic of the server."),
            l("Its helper needs a permission for that. Give it once, in another terminal:"),
            "".into(),
            l(&format!("  sudo setcap cap_net_raw=ep {}", quoted(&p.display().to_string()))).fg(GEN).bold(),
            "".into(),
            l("This tab starts by itself afterwards. An update of the helper needs it again.").fg(DIM),
            l("The helper reads only the traffic of your own llama-server processes.").fg(DIM),
        ],
    }
}

fn quoted(p: &str) -> String {
    if p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) { p.into() } else { format!("'{}'", p.replace('\'', "'\\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tap::tests::talk;
    use std::time::Duration;

    struct Screen {
        feed: Feed,
        talks: Vec<Arc<Talk>>,
        part: Option<f64>,
        t: Instant,
        size: (u16, u16),
    }

    impl Screen {
        fn new(talks: Vec<Arc<Talk>>) -> Self {
            let mut s = Screen { feed: Feed::default(), talks, part: None, t: Instant::now(), size: (70, 20) };
            s.after(0.0);
            s
        }
        /// The screen after so many seconds, drawn 20 times a second.
        fn after(&mut self, sec: f64) -> String {
            for _ in 0..=(sec * 20.0) as usize {
                self.t += Duration::from_millis(50);
                self.feed.advance(&self.talks, self.part, self.t);
                self.draw();
            }
            self.draw()
        }
        fn draw(&mut self) -> String {
            let mut t = Terminal::new(ratatui::backend::TestBackend::new(self.size.0, self.size.1)).unwrap();
            t.draw(|f| self.feed.draw(f, f.area(), &Note::On, &self.talks, 100.0)).unwrap();
            let b = t.backend().buffer();
            (0..self.size.1).map(|y| (0..self.size.0).map(|x| b[(x, y)].symbol()).collect::<String>() + "\n").collect()
        }
        fn go(&mut self, m: Move) {
            self.feed.go(m, &self.talks);
        }
        fn say(&mut self, i: usize, s: &str) {
            Arc::make_mut(&mut self.talks[i]).out.last_mut().unwrap().1.push_str(s);
        }
    }

    fn lines(name: &str, n: usize) -> String {
        (0..n).map(|i| format!("{name}{i}.\n")).collect()
    }

    #[test]
    fn words_that_do_not_fit() {
        let f = Feed { names: [("".to_string(), "This machine".to_string())].into_iter().collect::<HashMap<_, _>>().into(), ..Feed::default() };
        let t = talk(1, vec![(Kind::Answer, "a".into())], vec![("user", "q".into())], End::Running);
        let v = vec![t.clone(); 12];
        let title = |w| f.title(&t, &v, 1, &Note::On, t.start + 2.0, w).iter().map(|s| s.content.as_ref()).collect::<String>();
        assert!(title(150).ends_with("for oh-my-pi  on This machine  +1 waiting  12 requests, ↑ to look back"), "{}", title(150));
        assert!(title(80).ends_with("+1 waiting  12 requests"), "{}", title(80));
        assert!(title(40).ends_with("+1 waiting"), "{}", title(40));
        for w in 40..150 {
            assert!(title(w).width() <= w as usize - 4, "{w}: {}", title(w));
        }
    }

    #[test]
    fn path_of_an_answer() {
        let call = |p: &str| ("tool call", format!("read {{\"path\": \"{p}\"}}"));
        let t = talk(
            1,
            vec![],
            vec![call("a.md"), call("b.rs"), ("tool", "1: x".into()), ("tool", "1: y".into()), ("user", "q".into()), ("tool", "z".into())],
            End::Done,
        );
        assert_eq!(paths(&t), [(2, "a.md".to_string()), (3, "b.rs".to_string())].into());
    }

    #[test]
    fn a_long_block_flows_in_and_stays() {
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Answer, "start\n".into())], vec![("user", "q".into())], End::Running)]);
        s.say(0, &lines("line", 300));
        let mut pictures = 0;
        let mut newest = 0;
        loop {
            let t = s.after(0.0);
            pictures += 1;
            let on = |i: &usize| t.contains(&format!("line{i}."));
            // the last whole line of the picture before is still there
            assert!(newest == 0 || on(&newest), "line {newest} was scrolled past:\n{t}");
            newest = (0..300).rfind(on).unwrap_or(0);
            if t.contains("line299.") {
                break;
            }
            assert!(pictures < 200, "{t}");
        }
        assert!(pictures > 40, "{pictures} pictures");
        // the next request comes: the text before it stays
        let mut done = (*s.talks[0]).clone();
        (done.state, done.end) = (End::Done, Some(2.0));
        s.talks[0] = Arc::new(done);
        s.talks.push(talk(2, vec![], vec![("tool", "result\n".into())], End::Running));
        let t = s.after(3.0);
        assert!(t.contains("line299.") && t.contains("── tool") && t.contains("result") && t.contains("waiting for the first word"), "{t}");
        s.go(Move::Top);
        let t = s.after(0.0);
        assert!(t.contains("── user") && t.contains("start") && t.contains("looking back"), "{t}");
    }

    #[test]
    fn a_command_shows_what_it_prints() {
        let call = "bash {\"command\": \"make all\"}".to_string();
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Tool, call)], vec![("user", "go".into())], End::Done)]);
        s.after(1.0);
        let mut r = Run { command: "make all".into(), harness: "Codex".into(), start: 90.0, ..Default::default() };
        Arc::make_mut(&mut s.feed.runs).insert(1, vec![r.clone()]);
        let t = s.after(0.1);
        assert!(t.contains("$ make all  asked for") && t.contains("comes with the next request"), "{t}");
        (r.seen, r.open, r.before) = (true, true, 2);
        r.lines = (0..40).map(|i| format!("part {i}.")).collect();
        Arc::make_mut(&mut s.feed.runs).insert(1, vec![r.clone()]);
        let t = s.after(0.1);
        assert!(t.contains("part 39.") && !t.contains("part 3.") && t.contains("earlier lines") && t.contains("running"), "{t}");
        // looking back holds still while it goes on
        s.go(Move::Top);
        let t = s.after(0.1);
        r.lines.push("part 40.".into());
        (r.end, r.ok) = (Some(95.0), Some(false));
        Arc::make_mut(&mut s.feed.runs).insert(1, vec![r]);
        let cut = |t: &str| t.lines().take(5).map(str::to_string).collect::<Vec<_>>();
        assert_eq!(cut(&s.after(0.1)), cut(&t));
        s.go(Move::Bottom);
        let t = s.after(0.1);
        assert!(t.contains("part 40.") && t.contains("✗ failed after 5s"), "{t}");
        for w in [1, 5, 13, 30] {
            command_box(&s.feed.runs[&1][0], w, 3, 0.0);
        }
    }

    #[test]
    fn the_first_request_flows_in_too() {
        let mut s = Screen::new(vec![]);
        s.after(1.0);
        s.talks.push(talk(1, vec![], vec![("user", lines("line", 60))], End::Running));
        let t = s.after(0.0);
        assert!(t.contains("── user") && !t.contains("line20."), "{t}");
        assert!(s.after(3.0).contains("line59."));
    }

    #[test]
    fn words_come_bit_by_bit() {
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Answer, "x".into())], vec![], End::Running)]);
        s.say(0, " one two three four five six seven eight nine ten");
        let len = |t: String| t.lines().find(|l| l.contains("x")).unwrap().trim_matches(['│', ' ', '▎']).len();
        let l: Vec<usize> = (0..12).map(|_| len(s.after(0.0))).collect();
        assert!(l.windows(2).all(|p| p[0] <= p[1] && p[1] - p[0] < 15) && l[0] < 20 && l[11] == 50, "{l:?}");
    }

    #[test]
    fn a_prompt_moves_with_the_server() {
        let mut s = Screen::new(vec![talk(1, vec![], vec![("system", "short".into()), ("user", lines("word", 1000))], End::Running)]);
        s.feed = Feed::default();
        s.part = Some(0.25);
        let t = s.after(0.0);
        assert!(t.contains("reading about 25%") && t.contains("word257.") && !t.contains("word260."), "{t}");
        s.part = Some(0.5);
        let t = s.after(12.0);
        assert!(t.contains("word504.") && !t.contains("word520."), "{t}");
        s.part = None;
        assert!(s.after(6.0).contains("word999."));
    }

    #[test]
    fn looking_back_holds_still() {
        let mut s = Screen::new(vec![talk(
            1,
            vec![(Kind::Thinking, "hmm".into()), (Kind::Answer, lines("line", 200))],
            vec![("user", "question".into())],
            End::Running,
        )]);
        let t = s.after(0.0);
        assert!(t.contains("● writing") && t.contains("line199.") && t.contains("for oh-my-pi") && !t.contains("question"), "{t}");
        s.go(Move::Page(-1));
        s.go(Move::Line(-1));
        // without the scroll bar, which gets shorter
        let body = |t: String| t.lines().skip(1).take(18).map(|l| l.chars().take(69).collect::<String>()).collect::<Vec<_>>();
        let was = body(s.after(0.0));
        assert!(!was.join("").contains("line199."));
        s.say(1 - 1, &lines("more", 50));
        s.talks.push(talk(2, vec![], vec![("user", "next".into())], End::Running));
        assert_eq!(body(s.after(2.0)), was);
        for _ in 0..40 {
            s.go(Move::Page(1));
            s.after(0.0);
        }
        let t = s.after(1.0);
        assert!(!t.contains("looking back") && t.contains("more49."), "{t}");
        s.go(Move::Top);
        s.go(Move::Bottom);
        assert!(s.after(0.0).contains("more49."));
    }

    #[test]
    fn waiting_and_parallel_requests() {
        let mut s =
            Screen::new(vec![talk(1, vec![(Kind::Answer, "aaa".into())], vec![], End::Running), talk(2, vec![], vec![("user", "later".into())], End::Running)]);
        let t = s.after(1.0);
        assert!(t.contains("+1 waiting") && !t.contains("later"), "{t}");
    }

    #[test]
    fn odd_sizes_and_states() {
        for state in [End::Running, End::Done, End::Cut, End::Error("bad \u{1F600}".into())] {
            for size in [(1, 1), (3, 5), (5, 8), (20, 10), (200, 60)] {
                let big = |n| vec![(Kind::Thinking, String::new()), (Kind::Tool, "日本語 \u{1F600}é".repeat(n))];
                let mut s = Screen::new(vec![talk(1, big(9), vec![("user", "ß日".repeat(9000))], state.clone())]);
                s.size = size;
                s.feed.search = "日".into();
                s.after(0.1);
                s.say(0, &"é日".repeat(5000));
                s.talks.push(talk(2, vec![], vec![("user", "日ß\n".repeat(900)), ("x", String::new())], state.clone()));
                for k in
                    [Move::Line(-1), Move::Page(1), Move::Match(1), Move::Part(-1), Move::Top, Move::Request(1), Move::Half(1), Move::Match(-1), Move::Bottom]
                {
                    for p in [None, Some(0.0), Some(0.3), Some(1.0)] {
                        s.part = p;
                        s.after(0.2);
                    }
                    s.go(k);
                }
                s.talks.remove(0);
                s.after(0.1);
                s.talks.clear();
                s.after(0.1);
            }
        }
    }

    #[test]
    fn text_is_formatted_and_f_turns_it_off() {
        let ans = "# Title\nSome **bold** and $x^2$\n```rust\nfn main() {}\n```\n".to_string();
        let call = "ls {\"path\": \"/tmp\"}".to_string();
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Answer, ans), (Kind::Tool, call)], vec![("user", "- q".into())], End::Done)]);
        let t = s.after(0.0);
        for x in ["│▎Title ", "Some bold and x² ", "┌─ rust", "│ fn main() {}", "  path: /tmp", "• q"] {
            assert!(t.contains(x), "{x} in\n{t}");
        }
        assert!(s.feed.key(KeyCode::Char('f')));
        let t = s.after(0.0);
        assert!(t.contains("# Title") && t.contains("**bold**") && t.contains("{\"path\"") && t.contains("raw text"), "{t}");
        s.feed.key(KeyCode::Char('f'));
        assert!(s.after(0.0).contains("┌─ rust"));
    }

    #[test]
    fn pictures_scroll_with_the_text() {
        use crate::pics::tests as p;
        let mark = pics::add(&p::b64(&p::png(80, 96)));
        p::wait(mark.trim_start_matches(pics::MARK));
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Answer, "ok\n".into())], vec![("user", format!("look\n{mark}"))], End::Running)]);
        let t = s.after(0.0);
        // 80 x 96 pixels are 10 x 6 characters
        assert!(t.contains("▣ 80 × 96") && t.matches('▀').count() == 60 && s.feed.spots.is_empty(), "{t}");
        s.feed.sharp = true;
        let t = s.after(0.0);
        let sp = s.feed.spots[0].clone();
        assert!(!t.contains('▀') && s.feed.spots.len() == 1 && (sp.x, sp.cols, sp.rows, sp.from, sp.count) == (2, 10, 6, 0, 6), "{sp:?}\n{t}");
        assert!(t.lines().nth(sp.y as usize - 1).unwrap().contains("80 × 96"));
        // each step up cuts it at the top by the rows that are gone
        let mut left = 6;
        for i in 0..20 {
            s.say(0, &format!("line{i}\n"));
            s.after(0.5);
            let n = s.feed.spots.first().map_or(0, |s| {
                assert_eq!((s.from + s.count, s.y == 1 || s.from == 0), (6, true));
                s.count
            });
            assert!(n <= left && left - n <= 2);
            left = n;
        }
        assert_eq!(left, 0);
        s.go(Move::Top);
        s.after(0.0);
        assert_eq!(s.feed.spots[0].count, 6);
        s.feed.key(KeyCode::Char('f'));
        s.go(Move::Top);
        let t = s.after(0.0);
        assert!(s.feed.spots.is_empty() && t.contains("[image]"), "{t}");
    }

    #[test]
    fn x_tells_which_rule_made_a_row() {
        let ans = "Some words.\n```\nfn main() {\n    let x = 1;\n}\n```\nSome words first, as a text.\nlet x = 5;\nAnd more words after that.\n".to_string();
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Answer, ans)], vec![("user", "q".into())], End::Done)]);
        let without = s.after(0.0);
        assert!(s.feed.key(KeyCode::Char('x')));
        let t = s.after(0.0);
        for x in ["│code · rust, guessed", "│text ", "looks like code"] {
            assert!(t.contains(x), "{x}\n{t}");
        }
        for size in [(20, 5), (3, 3), (8, 4), (200, 9)] {
            s.size = size;
            s.after(0.0);
        }
        s.size = (70, 20);
        s.feed.key(KeyCode::Char('x'));
        assert_eq!(s.after(0.0), without);
    }

    #[test]
    fn jumps_from_part_to_part() {
        let t =
            |id| talk(id, vec![(Kind::Thinking, lines("think", 30)), (Kind::Answer, lines("answer", 30))], vec![("user", format!("question{id}"))], End::Done);
        let mut s = Screen::new(vec![t(1), t(2)]);
        let top = |s: &mut Screen| s.after(0.0).lines().nth(1).unwrap().trim_matches(['│', ' ', '▎', '┤', '█']).split("  ").next().unwrap().to_string();
        for (m, x) in [(-1, "── answer"), (-1, "── thinking"), (-1, "── user"), (-1, "── answer"), (1, "── user"), (1, "── thinking")] {
            s.go(Move::Part(m));
            assert_eq!(top(&mut s), x);
        }
        s.go(Move::Request(-1));
        assert!(s.after(0.0).contains("question2"));
        s.go(Move::Request(-1));
        assert!(s.after(0.0).contains("question1"));
        for _ in 0..2 {
            s.go(Move::Request(1));
        }
        let t = s.after(0.0);
        assert!(t.contains("answer29.") && !t.contains("looking back"), "{t}");
        // half a page and a page
        s.go(Move::Half(-1));
        assert!(s.after(0.0).contains("answer20.") && !s.after(0.0).contains("answer21."));
        s.go(Move::Half(1));
        s.go(Move::Page(-1));
        assert!(s.after(0.0).contains("answer13.") && !s.after(0.0).contains("answer14."));
    }

    #[test]
    fn search_goes_from_match_to_match() {
        let mut text = lines("line", 100);
        text.push_str("the last Needle\n");
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Answer, text)], vec![("user", "find the needle".into())], End::Running)]);
        s.feed.search = "nEEDLE".into();
        // the one on the screen first, then round to the start
        for (m, n, x) in
            [(1, "2 of 2", "the last"), (1, "1 of 2", "find the"), (1, "2 of 2", "the last"), (-1, "1 of 2", "find the"), (-1, "2 of 2", "the last")]
        {
            s.go(Move::Match(m));
            let t = s.after(0.0);
            assert!(t.contains(n) && t.lines().any(|l| l.contains('▶') && l.contains(x)), "{m} {n}:\n{t}");
        }
        // it stays there while more is written
        s.say(0, &lines("more", 50));
        assert!(s.after(2.0).contains("▶"));
        s.feed.search = "nowhere".into();
        s.go(Move::Match(1));
        assert!(s.after(0.0).contains("\"nowhere\" not found"));
    }

    #[test]
    fn outline_and_bar_lead_to_the_parts() {
        let t =
            |id| talk(id, vec![(Kind::Thinking, lines("think", 30)), (Kind::Answer, lines("answer", 30))], vec![("user", format!("question{id}"))], End::Done);
        let mut s = Screen::new(vec![t(1), t(2)]);
        s.size = (120, 20);
        let p = s.after(0.0);
        for x in ["Outline", "● ", "▎user", "▎thinking", "▎answer", "30w", "request 2 of 2", "100%"] {
            assert!(p.contains(x), "{x} in\n{p}");
        }
        assert!(p.contains('█') && p.contains('┤'), "{p}");
        // a click on the first answer
        let y = p.lines().position(|l| l.contains("▎answer  ")).unwrap() as u16;
        let row = s.feed.link(100, y).unwrap();
        s.feed.show_row(row);
        let p = s.after(0.0);
        assert!(
            p.lines().nth(1).unwrap().contains("── answer  30 words, 30 lines, 1s") && p.contains("answer  request 1 of 2") && p.contains("30w     1s"),
            "{p}"
        );
        assert!(s.feed.key(KeyCode::Char('o')) && !s.after(0.0).contains("Outline"));
    }

    #[test]
    fn long_code_goes_on_at_the_side() {
        let code = format!("words\n```rust\nlet a = \"{}END\";\nlet b = 1;\n```\n", "x".repeat(100));
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Answer, code)], vec![], End::Done)]);
        let t = s.after(0.0);
        assert!(t.contains("column 1 ▶") && t.contains('›') && !t.contains("END") && t.contains("└─ 2 lines"), "{t}");
        s.go(Move::Side(isize::MAX));
        let t = s.after(0.0);
        assert!(t.contains("xxEND\";") && t.contains("words") && t.contains("│▎│ ") && !t.contains("let b") && !t.contains('›'), "{t}");
        s.go(Move::Side(isize::MIN));
        assert!(s.after(0.0).contains("let b"));
        // the search goes there by itself
        s.feed.search = "end".into();
        s.go(Move::Match(1));
        assert!(s.after(0.0).contains("END"));
        s.feed.key(KeyCode::Char('w'));
        let t = s.after(0.0);
        assert!(t.contains("END") && t.contains("let b") && !t.contains("column"), "{t}");
    }

    #[test]
    fn asks_for_the_permission() {
        let t: String = explain(&Note::NeedsGrant("/a b/llamatop-tap".into())).iter().map(|l| l.to_string()).collect();
        assert!(t.contains("sudo setcap cap_net_raw=ep '/a b/llamatop-tap'"));
    }

    #[test]
    fn an_edit_is_a_diff_while_it_is_written() {
        let read = format!("[a.txt#A1B2]\n{}", (1..80).map(|i| format!("{i}:line {i}\n")).collect::<String>());
        let prompt = vec![("user", "go".to_string()), ("tool call", "read {\"path\": \"a.txt\"}".into()), ("tool", read)];
        let mut s = Screen::new(vec![talk(1, vec![(Kind::Tool, "edit {\"input\": \"[a.txt#A1B2]\\n".into())], prompt, End::Running)]);
        s.after(4.0);
        s.say(0, "PUT 3.=60:\\n+first\\n+sec");
        let t = s.after(4.0);
        assert!(t.contains("-60│line 60") && t.contains("+3│first") && t.contains("+4│sec"), "{t}");
        s.say(0, "ond\\nCUT 70\"}");
        let t = s.after(4.0);
        assert!(t.contains("+4│second") && t.contains("⋯") && t.contains("-70│line 70") && t.contains("14│line 71"), "{t}");
    }

    #[test]
    fn copies_what_is_meant() {
        let many = "text\n".repeat(30);
        let a = talk(
            1,
            vec![(Kind::Answer, format!("```sh\nls -l\n```\n{many}\n```py\nx = 1\ny = 2\n```\nend"))],
            vec![("user", "```c\nint q;\n```".into())],
            End::Done,
        );
        let b = talk(2, vec![(Kind::Tool, "sh {\"command\": \"make\", \"n\": 1}".into())], vec![("user", format!("go\n{}k", pics::MARK))], End::Done);
        let mut s = Screen::new(vec![a, b]);
        s.after(0.2);
        let take = |s: &Screen, w| s.feed.take(w, &s.talks);
        // the last one while the text is followed
        assert_eq!(take(&s, Take::Code), Some(("make".into(), "1 line of code".into())));
        assert_eq!(take(&s, Take::Part).unwrap(), ("sh {\"command\": \"make\", \"n\": 1}".into(), "the text of \"tool call\"".into()));
        assert_eq!(s.feed.talk(&s.talks).unwrap().id, 2);
        s.feed.go(Move::Top, &s.talks);
        let t = s.draw();
        assert_eq!(take(&s, Take::Code).unwrap().0, "int q;");
        assert_eq!(s.feed.talk(&s.talks).unwrap().id, 1);
        // the mouse: code, and the part around it
        let at = |t: &str, w: &str| Take::At(5, t.lines().position(|l| l.contains(w)).unwrap() as u16);
        assert_eq!(take(&s, at(&t, "ls -l")).unwrap().0, "ls -l");
        assert!(take(&s, at(&t, "text")).unwrap().0.ends_with("end"));
        assert_eq!(take(&s, Take::At(0, 0)), None);
        // nothing on the screen: the one before
        s.feed.go(Move::Line(14), &s.talks);
        s.draw();
        assert_eq!(take(&s, Take::Code).unwrap().0, "ls -l");
        s.feed.go(Move::Request(1), &s.talks);
        s.draw();
        assert_eq!(Feed::default().take(Take::Code, &[]), None);
        assert_eq!(crate::save::no_pictures(&s.talks[1].all[0].1), "go\n[image]");
    }

    #[test]
    fn tells_why_it_was_read_again() {
        let mut t = (*talk(1, vec![], vec![("user", "q".into())], End::Done)).clone();
        t.change = Some(crate::cache::Change {
            since: 0.0,
            why: crate::cache::Why::Changed { msg: 0, role: "system".into(), at: 9, was: "a".into(), now: "b".into() },
            same: 9,
            all: 60_000,
        });
        t.usage = Some(crate::tap::Usage { cached: 4, read: 15_000, ..Default::default() });
        let mut s = Screen::new(vec![Arc::new(t)]);
        Arc::make_mut(&mut s.feed.loops).insert(1, "x".into());
        let d = s.after(0.2);
        assert!(d.contains("↻ 15.0k of 15.0k tokens read again: the system prompt changed"), "{d}");
        assert!(d.contains("goes round in circles"), "{d}");
    }
}
