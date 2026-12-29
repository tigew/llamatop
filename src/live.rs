//! The Live tab: all requests as one long text that flows in at the bottom.
//!
//! Nothing on it is ever replaced. A cursor runs along the text and shows it bit by bit, so that a
//! block that arrives in one piece scrolls by instead of jumping in.

use crate::format::{Formatter, Mode, Room};
use crate::pics;
use crate::sharp::Spot;
use crate::tap::{End, Kind, Note, Talk};
use crate::ui::{BAD, DIM, GEN, OK, PROMPT, WARN, clock, count, dur, panel};
use ratatui::crossterm::event::KeyCode;
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use unicode_width::UnicodeWidthStr;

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
    /// heading of a part: (it is output, number of the part)
    Title(bool, usize),
    /// (it is output, number of the part, number of its row)
    Text(bool, usize, usize),
    End,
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
}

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
}

/// The rows of a talk, for the prompt and for the output.
#[derive(Default)]
struct Rows {
    /// room, raw, units
    made_for: [Option<(Room, bool, usize)>; 2],
    /// the pictures were in this state
    pics: u64,
    parts: [Vec<(Mode, Formatter)>; 2],
    rows: [Vec<Row>; 2],
}

fn prompt(t: &Talk) -> &[(String, String)] {
    t.prompt.as_ref().map_or(&[], |p| p.as_slice())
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
    for (_, s) in prompt(t).iter().filter(|p| !p.1.is_empty()) {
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
        self.rest.1 = if stop.is_some() { step.fract() } else { 0.0 };

        let ahead = lim[i].saturating_sub(u) + lim[i + 1..].iter().sum::<usize>();
        let reading = part.is_some() && i + 1 == v.len();
        let speed = (ahead as f64 / if reading { CATCH_UP_READING } else { CATCH_UP }).max(SLOWEST);
        let step = speed * dt + self.rest.0;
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
            (i, u) = (i, u).min(stop);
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
                (self.held, self.hit) = (None, None);
            }
            _ => return false,
        }
        true
    }

    pub fn stop_search(&mut self) {
        self.search.clear();
        (self.hit, self.missed) = (None, false);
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
        };
        self.held = if back || to < self.follow { self.starts.iter().rev().find(|s| s.1 <= to).map(|s| (s.0, to - s.1)) } else { None };
        // several keys can come before the next picture
        self.top = to.min(self.follow);
    }

    /// The rows with a heading of a part.
    fn parts(&self) -> Vec<usize> {
        let mut v = vec![];
        for (id, start) in &self.starts {
            let rows = self.rows.get(id).into_iter().flat_map(|e| e.rows.iter().flatten());
            v.extend(rows.enumerate().filter(|r| matches!(r.1.what, What::Title(..))).map(|r| start + r.0));
        }
        v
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
                if matches!(r.what, What::Text(..)) && line(t, e, r, upto, w).to_string().to_lowercase().contains(&q) {
                    all.push((row, (t.id, k)));
                }
                row += 1;
            }
        }
        self.missed = all.is_empty();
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
        Some(all[i].0)
    }

    fn rows_of(&mut self, t: &Talk, w: usize) -> &Rows {
        let (p, o) = units(t);
        let raw = self.raw;
        let e = self.rows.entry(t.id).or_default();
        let mode = |m: Mode| if raw { Mode::Raw } else { m };
        // a picture takes at most a good half of the screen
        let room = Room { w, rows: (self.size.1 * 3 / 5).clamp(3, 40), cell: self.cell.unwrap_or(Room::default().cell) };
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
            let mut v = vec![Row { at: 0, what: What::Blank }, Row { at: 0, what: What::Head }];
            add_rows(&mut v, &mut e.parts[0], 1, false, prompt(t).iter().map(|p| (mode(Mode::of(&p.0, &p.1)), p.1.as_str())), room, false);
            e.rows[0] = v;
        }
        // the answer can change its parts without a new length, so a running one is always looked at
        let growing = t.end.is_none();
        if e.made_for[1] != Some((room, raw, p + o)) || growing {
            if e.made_for[1].map(|m| (m.0, m.1)) != Some((room, raw)) {
                e.parts[1].clear();
            }
            e.made_for[1] = Some((room, raw, p + o));
            let of = |k: Kind| mode(if k == Kind::Tool { Mode::Call } else { Mode::Markdown });
            let mut v = vec![];
            let at = add_rows(&mut v, &mut e.parts[1], p, true, t.out.iter().map(|o| (of(o.0), o.1.as_str())), room, growing);
            if t.end.is_some() && t.state != End::Done {
                v.push(Row { at, what: What::End });
            }
            e.rows[1] = v;
        }
        e
    }

    pub fn draw(&mut self, f: &mut Frame, a: Rect, note: &Note, talks: &[Arc<Talk>], now: f64) {
        self.spots.clear();
        // inside the border, and a space on each side
        self.size = (a.width.saturating_sub(4) as usize, a.height.saturating_sub(2) as usize);
        let v = self.sort(talks);
        self.rows.retain(|id, _| v.iter().any(|t| t.id == *id));
        let Some(last) = v.last() else {
            self.starts.clear();
            return f.render_widget(Paragraph::new(explain(note)).wrap(Wrap { trim: false }).block(panel("Live".bold())), a);
        };
        // several answers at once: one window each, unless the user looks back
        let writing: Vec<&Arc<Talk>> = v.iter().filter(|t| is_writing(t)).collect();
        let n = writing.len().min((a.height / 6) as usize);
        if n > 1 && self.held.is_none() {
            let areas = Layout::vertical(vec![Constraint::Fill(1); n]).split(a);
            for (t, a) in writing.iter().zip(areas.iter()) {
                let b = panel(self.title(t, &v, 0, note, now));
                self.text(f, b.inner(*a), &[(*t).clone()], None);
                f.render_widget(b, *a);
            }
            // `Up` from here starts in the whole text
            (self.cursor, self.top) = (Some((last.id, units(last).0 + units(last).1)), self.follow);
            return;
        }
        let focus = writing.last().copied().unwrap_or(last);
        let b = panel(self.title(focus, &v, talks.len() - v.len(), note, now));
        self.text(f, b.inner(a), &v, self.cursor.or(Some((last.id, usize::MAX))));
        f.render_widget(b, a);
    }

    fn title(&self, t: &Talk, v: &[Arc<Talk>], waiting: usize, note: &Note, now: f64) -> Vec<Span<'static>> {
        let part = self.part.filter(|_| t.first.is_none());
        let (st, c) = match (&t.state, t.out.last()) {
            (End::Done, _) => ("finished", OK),
            (End::Cut, _) => ("stopped early", WARN),
            (End::Error(_), _) => ("error", BAD),
            (_, None) if part.is_some() => ("reading", PROMPT),
            (_, None) => (if t.streams { "waiting for the first word" } else { "working, the answer comes in one piece" }, PROMPT),
            (_, Some((Kind::Thinking, _))) => ("thinking", Color::Blue),
            (_, Some((Kind::Answer, _))) => ("writing", GEN),
            (_, Some((Kind::Tool, _))) => ("calling a tool", WARN),
        };
        let mut s = vec![format!("● {st}").fg(c).bold()];
        if let Some(p) = part.filter(|_| t.end.is_none()) {
            s.push(format!(" about {:.0}%", p * 100.0).fg(c));
        }
        s.push(format!("  {}", dur(t.end.unwrap_or(now) - t.start)).into());
        if !t.from.is_empty() {
            s.push(format!("  for {}", t.from).fg(DIM));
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
        } else if v.len() > 1 {
            s.push(format!("  {} requests, ↑ to look back", v.len()).fg(DIM));
        }
        if !matches!(note, Note::On | Note::Starting) {
            s.push("  not listening now".fg(WARN));
        }
        s
    }

    /// Draws the talks as one text, up to the cursor.
    fn text(&mut self, f: &mut Frame, a: Rect, v: &[Arc<Talk>], cursor: Option<(u64, usize)>) {
        let (w, h) = (a.width.saturating_sub(2) as usize, a.height as usize);
        if w == 0 || h == 0 {
            return;
        }
        let end = cursor.and_then(|c| v.iter().position(|t| t.id == c.0)).unwrap_or(v.len() - 1);
        // rows of each talk that are shown, and the units up to which they are
        let mut shown = vec![];
        let (mut n, mut starts) = (0usize, vec![]);
        for (i, t) in v[..=end].iter().enumerate() {
            let upto = cursor.filter(|_| i == end).map_or(usize::MAX, |c| c.1.max(1));
            let k: usize = self.rows_of(t, w).rows.iter().map(|v| v.partition_point(|r| r.at < upto)).sum();
            starts.push((t.id, n));
            shown.push((n, k, upto));
            n += k;
        }
        let follow = n.saturating_sub(h);
        let mut top = follow;
        if cursor.is_some() {
            if let Some((id, row)) = self.held {
                top = starts.iter().find(|s| s.0 == id).map_or(0, |s| s.1 + row).min(follow);
            }
            (self.top, self.follow, self.starts) = (top, follow, starts);
        }
        let mut lines = vec![];
        let mut strips = vec![];
        for (t, (start, k, upto)) in v.iter().zip(shown) {
            let from = top.saturating_sub(start).min(k);
            let to = (top + h).saturating_sub(start).min(k);
            let e = &self.rows[&t.id];
            for (n, r) in e.rows.iter().flatten().enumerate().take(to).skip(from) {
                if self.hit.is_some_and(|h| h.0 == (t.id, n)) {
                    f.buffer_mut()[(a.x, a.y + lines.len() as u16)].set_symbol("▶").set_fg(WARN);
                }
                if let What::Text(out, i, n) = r.what
                    && let Some(p) = &e.parts[out as usize][i].1.rows[n].pic
                {
                    strips.push((a.y + lines.len() as u16, p.clone()));
                }
                lines.push(line(t, e, r, upto, w));
            }
        }
        f.render_widget(Paragraph::new(lines), Rect::new(a.x + 1, a.y, w as u16, a.height));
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
    }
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

/// Formats the parts, with what is left of the last time, and lists their rows. Returns the units.
fn add_rows<'a>(
    v: &mut Vec<Row>,
    done: &mut Vec<(Mode, Formatter)>,
    mut at: usize,
    out: bool,
    parts: impl Iterator<Item = (Mode, &'a str)>,
    room: Room,
    growing: bool,
) -> usize {
    let mut n = 0;
    for (i, (mode, s)) in parts.enumerate() {
        n = i + 1;
        if done.get(i).is_none_or(|d| d.0 != mode) {
            done.truncate(i);
            done.push((mode, Formatter::new(mode, room)));
        }
        if s.is_empty() {
            continue;
        }
        let f = &mut done[i].1;
        f.update(s, growing);
        v.push(Row { at, what: What::Title(out, i) });
        v.extend(f.rows.iter().enumerate().map(|(n, r)| Row { at: at + 1 + r.at, what: What::Text(out, i, n) }));
        at += s.len() + 2;
    }
    done.truncate(n);
    at
}

/// A row as it looks when the text is shown up to `upto`.
fn line(t: &Talk, e: &Rows, r: &Row, upto: usize, w: usize) -> Line<'static> {
    let kind = |k: Kind| match k {
        Kind::Thinking => ("thinking", Color::Blue, Style::new().fg(Color::Gray).italic()),
        Kind::Answer => ("answer", GEN, Style::new()),
        Kind::Tool => ("tool call", WARN, Style::new()),
    };
    match r.what {
        What::Blank => "".into(),
        What::Head => {
            let mut s = format!("━━ {} ", clock(t.start));
            if !t.from.is_empty() {
                s.push_str(&format!("{} ", t.from));
            }
            if t.prompt.is_none() {
                s.push_str("(the request was not seen) ");
            } else if t.known.0 > 0 {
                s.push_str(&format!("({} earlier messages, {} characters, not repeated) ", t.known.0, count(t.known.1 as u64)));
            }
            let n = w.saturating_sub(s.width());
            Line::from(s + &"━".repeat(n)).fg(DIM)
        }
        What::Title(out, i) => {
            let (name, c) = if out { (kind(t.out[i].0).0, kind(t.out[i].0).1) } else { (prompt(t)[i].0.as_str(), PROMPT) };
            Line::from(vec!["── ".fg(DIM), name.to_string().fg(c).bold()])
        }
        What::Text(out, i, n) => {
            let (s, st) = if out { (&t.out[i].1, kind(t.out[i].0).2) } else { (&prompt(t)[i].1, Style::new()) };
            let f = &e.parts[out as usize][i].1.rows[n];
            f.line(s, f.at.saturating_add(upto - r.at), st)
        }
        What::End => match &t.state {
            End::Error(e) => format!("── error: {e}").fg(BAD).into(),
            _ => "── stopped early".fg(WARN).into(),
        },
    }
}

fn explain(n: &Note) -> Vec<Line<'static>> {
    let l = |t: &str| Line::from(format!(" {t}"));
    match n {
        Note::On | Note::Starting => vec![
            l(if *n == Note::On { "Waiting for the next request." } else { "Starting…" }).fg(DIM),
            l("The prompt, the thinking and the answer show up here while they go through the server.").fg(DIM),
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
        let len = |t: String| t.lines().find(|l| l.contains("x")).unwrap().trim_matches(['│', ' ']).len();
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
        assert!(t.contains("● writing") && t.contains("line199.") && t.contains("for omp/1") && !t.contains("question"), "{t}");
        s.go(Move::Page(-1));
        s.go(Move::Line(-1));
        let body = |t: String| t.lines().skip(1).map(String::from).collect::<Vec<_>>();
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
        s.talks[1] = talk(2, vec![(Kind::Answer, "bbb".into())], vec![("user", "later".into())], End::Running);
        let t = s.after(0.0);
        assert!(t.matches("● writing").count() == 2 && t.contains("aaa") && t.contains("bbb"), "{t}");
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
        for x in ["│ Title ", "Some bold and x² ", "┌─ rust", "│ fn main() {}", "  path: /tmp", "• q"] {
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
    fn jumps_from_part_to_part() {
        let t =
            |id| talk(id, vec![(Kind::Thinking, lines("think", 30)), (Kind::Answer, lines("answer", 30))], vec![("user", format!("question{id}"))], End::Done);
        let mut s = Screen::new(vec![t(1), t(2)]);
        let top = |s: &mut Screen| s.after(0.0).lines().nth(1).unwrap().trim_matches(['│', ' ']).to_string();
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
    fn asks_for_the_permission() {
        let t: String = explain(&Note::NeedsGrant("/a b/llamatop-tap".into())).iter().map(|l| l.to_string()).collect();
        assert!(t.contains("sudo setcap cap_net_raw=ep '/a b/llamatop-tap'"));
    }
}
