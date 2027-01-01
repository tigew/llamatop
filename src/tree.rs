//! The tree at the left: whole system, programs, their sessions, and the subagents in those.
//! What is chosen in it is all that the tab beside it shows.

use crate::ui::{BAD, DIM, GEN, PROMPT, WARN, clock, day, panel};
use crate::who::Who;
use ratatui::prelude::*;
use std::collections::{HashMap, HashSet};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const WIDTH: u16 = 36;
/// the tab beside it needs this much, or else the tree is only there while it is used
pub const BESIDE: u16 = 70;
/// ids are untrusted, so a session may claim to be its own grandparent
const DEEPEST: usize = 16;

/// What somebody is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Stopped,
    Error,
    /// between two requests
    Tools,
    Wait,
    Read,
    Think,
    Write,
    Call,
}

impl State {
    fn look(self) -> (&'static str, Color) {
        match self {
            State::Idle => ("", DIM),
            State::Stopped => ("stopped", WARN),
            State::Error => ("error", BAD),
            State::Tools => ("tools", WARN),
            State::Wait => ("waiting", BAD),
            State::Read => ("reading", PROMPT),
            State::Think => ("thinking", Color::Blue),
            State::Write => ("writing", GEN),
            State::Call => ("calling", WARN),
        }
    }

    pub fn is_busy(self) -> bool {
        !matches!(self, State::Idle | State::Stopped | State::Error)
    }
}

/// The part of the tree that is shown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Pick {
    #[default]
    All,
    /// all of one server; the others begin with the server too
    Server(String),
    Harness(String, String),
    /// a session or subagent, with the subagents below it
    Node(String, String),
    /// without them
    Only(String, String),
}

impl Pick {
    pub fn server(&self) -> Option<&str> {
        match self {
            Pick::All => None,
            Pick::Server(p) | Pick::Harness(p, _) | Pick::Node(p, _) | Pick::Only(p, _) => Some(p),
        }
    }
}

/// A server, as the first layer of the tree. It is only there if there are several.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub id: String,
    pub name: String,
    /// its graphics card
    pub about: String,
    /// what it does
    pub state: (String, Color),
}

/// One request, as far as the tree cares.
pub struct Item<'a> {
    pub who: &'a Who,
    pub title: &'a str,
    /// a request with more tools tells better what a session is about
    pub rank: usize,
    pub start: f64,
    pub end: f64,
    pub state: State,
}

#[derive(Debug)]
struct Node {
    place: String,
    harness: String,
    id: String,
    parent: Option<String>,
    title: String,
    rank: usize,
    /// of the request that `state` is from: it still runs, it is real work, its start
    by: (bool, bool, f64),
    state: State,
    start: f64,
    end: f64,
    requests: usize,
}

#[derive(Default, Debug)]
pub struct Tree {
    nodes: Vec<Node>,
    /// server, id -> node
    at: HashMap<String, HashMap<String, usize>>,
    places: Vec<Place>,
    /// (node, the nodes below it), the newest first
    kids: HashMap<usize, Vec<usize>>,
    tops: Vec<usize>,
}

impl Tree {
    pub fn new<'a>(items: impl Iterator<Item = Item<'a>>) -> Self {
        let mut t = Tree::default();
        for i in items {
            let n = t.node(&i.who.place, &i.who.id, &i.who.harness, i.start);
            let n = &mut t.nodes[n];
            n.parent = n.parent.take().or(i.who.parent.clone());
            if !i.title.is_empty() && (n.title.is_empty() || n.rank <= 1 && i.rank > n.rank) {
                (n.title, n.rank) = (i.title.to_string(), i.rank);
            }
            n.start = n.start.min(i.start);
            n.end = n.end.max(i.end);
            n.requests += 1;
            // what runs counts most, then real work before a request for a title or the like
            let by = (i.state.is_busy() && i.state != State::Tools, i.rank > 1, i.start);
            if n.requests == 1 || by >= n.by {
                (n.by, n.state) = (by, i.state);
            }
        }
        for i in 0..t.nodes.len() {
            // the parent may have been there before anybody looked
            if let Some(p) = t.nodes[i].parent.clone().filter(|p| t.find(&t.nodes[i].place, p).is_none()) {
                let (at, h, start) = (t.nodes[i].place.clone(), t.nodes[i].harness.clone(), t.nodes[i].start);
                let p = t.node(&at, &p, &h, start);
                t.nodes[p].end = t.nodes[i].end;
            }
        }
        for i in 0..t.nodes.len() {
            let up = t.nodes[i].parent.as_ref().and_then(|p| t.find(&t.nodes[i].place, p));
            match up.filter(|_| !t.in_circles(i)) {
                Some(p) => t.kids.entry(p).or_default().push(i),
                None => t.tops.push(i),
            }
        }
        let start = |i: &usize| t.nodes[*i].start;
        t.kids.values_mut().chain([&mut t.tops]).for_each(|v| v.sort_by(|a, b| start(b).total_cmp(&start(a))));
        t
    }

    /// The same with the servers, in this order.
    pub fn with(mut self, places: Vec<Place>) -> Self {
        self.places = places;
        self
    }

    fn find(&self, place: &str, id: &str) -> Option<usize> {
        self.at.get(place)?.get(id).copied()
    }

    fn node(&mut self, place: &str, id: &str, harness: &str, start: f64) -> usize {
        *self.at.entry(place.to_string()).or_default().entry(id.to_string()).or_insert_with(|| {
            self.nodes.push(Node {
                place: place.to_string(),
                harness: harness.to_string(),
                id: id.to_string(),
                parent: None,
                title: String::new(),
                rank: 0,
                by: (false, false, start),
                state: State::Idle,
                start,
                end: start,
                requests: 0,
            });
            self.nodes.len() - 1
        })
    }

    fn in_circles(&self, i: usize) -> bool {
        self.above(&self.nodes[i].place, &self.nodes[i].id, None).count() >= DEEPEST
    }

    /// The ids from this one up to its session. `parent` is for one that is not in the tree yet.
    fn above<'a>(&'a self, place: &'a str, id: &'a str, parent: Option<&'a str>) -> impl Iterator<Item = &'a str> {
        let up = move |x: &&'a str| {
            let known = self.find(place, x).and_then(|i| self.nodes[i].parent.as_deref());
            known.or(parent.filter(|_| *x == id))
        };
        std::iter::successors(Some(id), up).take(DEEPEST)
    }

    pub fn covers(&self, p: &Pick, w: &Who) -> bool {
        match p {
            Pick::All => true,
            Pick::Server(p) => *p == w.place,
            Pick::Harness(p, h) => (p, h) == (&w.place, &w.harness),
            Pick::Only(p, id) => (p, id) == (&w.place, &w.id),
            Pick::Node(p, id) => *p == w.place && self.above(&w.place, &w.id, w.parent.as_deref()).any(|x| x == id),
        }
    }

    /// The titles that are known, for a tree that has none.
    pub fn titles(&self) -> impl Iterator<Item = (&str, &str)> + Clone {
        self.nodes.iter().filter(|n| !n.title.is_empty()).map(|n| (n.id.as_str(), n.title.as_str()))
    }

    pub fn name_all<'a>(&mut self, titles: impl Iterator<Item = (&'a str, &'a str)>) {
        let titles: HashMap<&str, &str> = titles.collect();
        for n in &mut self.nodes {
            if let Some(t) = titles.get(n.id.as_str()) {
                n.title = t.to_string();
            }
        }
    }

    fn has(&self, p: &Pick) -> bool {
        match p {
            Pick::All => true,
            Pick::Server(p) => self.places.iter().any(|x| x.id == *p),
            Pick::Harness(p, h) => self.nodes.iter().any(|n| (&n.place, &n.harness) == (p, h)),
            Pick::Node(p, id) => self.find(p, id).is_some(),
            Pick::Only(p, id) => self.find(p, id).is_some_and(|i| self.kids.contains_key(&i)),
        }
    }

    fn label(&self, i: usize, now: f64) -> String {
        let n = &self.nodes[i];
        if !n.title.is_empty() {
            return n.title.clone();
        }
        let what = if n.parent.is_some() { "subagent" } else { "session" };
        let at = if day(n.start) == day(now) { clock(n.start).to_string() } else { format!("{} {}", day(n.start), &clock(n.start)) };
        format!("{what} {at}")
    }

    pub fn name(&self, p: &Pick, now: f64) -> String {
        match p {
            Pick::All => "whole system".into(),
            Pick::Server(p) => self.places.iter().find(|x| x.id == *p).map_or("a server".into(), |x| x.name.clone()),
            Pick::Harness(_, h) => h.clone(),
            Pick::Node(p, id) | Pick::Only(p, id) => self.find(p, id).map_or("a session".into(), |i| self.label(i, now)),
        }
    }

    /// How many work in this part, the subagents too.
    fn busy(&self, i: usize, deep: usize) -> usize {
        let below = self.kids.get(&i).filter(|_| deep < DEEPEST);
        self.nodes[i].state.is_busy() as usize + below.map_or(0, |k| k.iter().map(|&k| self.busy(k, deep + 1)).sum())
    }

    fn last(&self, i: usize, deep: usize) -> f64 {
        let below = self.kids.get(&i).filter(|_| deep < DEEPEST);
        below.into_iter().flatten().map(|&k| self.last(k, deep + 1)).fold(self.nodes[i].end, f64::max)
    }

    fn rows(&self, side: &Side, now: f64) -> Vec<Row> {
        let ago = |t: f64| {
            let s = (now - t).max(0.0);
            match s as u64 {
                0..60 => format!("{s:.0}s"),
                60..3600 => format!("{:.0}m", (s / 60.0).floor()),
                3600..172_800 => format!("{:.0}h", (s / 3600.0).floor()),
                _ => format!("{:.0}d", (s / 86400.0).floor()),
            }
        };
        let many = |n: usize| if n > 0 { (format!("{n} busy"), GEN) } else { (String::new(), DIM) };
        let sum = |v: &[usize]| v.iter().map(|&i| self.busy(i, 0)).sum::<usize>();
        let layer = self.places.len() > 1;
        let label = if layer { "All servers" } else { "Whole system" };
        let mut out = vec![Row { pick: Pick::All, depth: 0, open: None, label: label.into(), state: None, right: many(sum(&self.tops)) }];
        if !layer {
            let mut all: Vec<&String> = self.nodes.iter().map(|n| &n.place).collect();
            all.sort();
            all.dedup();
            all.iter().for_each(|p| self.programs(&mut out, p, 0, side, now, &many, &ago));
            return out;
        }
        for p in &self.places {
            let pick = Pick::Server(p.id.clone());
            let has = self.nodes.iter().any(|n| n.place == p.id);
            let open = side.is_open(&pick);
            out.push(Row {
                pick,
                depth: 0,
                open: has.then_some(open),
                label: if p.about.is_empty() { p.name.clone() } else { format!("{} · {}", p.name, p.about) },
                state: None,
                right: p.state.clone(),
            });
            if open {
                self.programs(&mut out, &p.id, 1, side, now, &many, &ago);
            }
        }
        out
    }

    /// The programs that use one server, with what is below them.
    #[allow(clippy::too_many_arguments)]
    fn programs(
        &self,
        out: &mut Vec<Row>,
        place: &str,
        depth: usize,
        side: &Side,
        now: f64,
        many: &dyn Fn(usize) -> (String, Color),
        ago: &dyn Fn(f64) -> String,
    ) {
        let sum = |v: &[usize]| v.iter().map(|&i| self.busy(i, 0)).sum::<usize>();
        let mut names: Vec<&String> = self.nodes.iter().filter(|n| n.place == place).map(|n| &n.harness).collect();
        names.sort();
        names.dedup();
        for h in names {
            let mine: Vec<usize> = self.tops.iter().copied().filter(|&i| self.nodes[i].harness == *h && self.nodes[i].place == place).collect();
            if mine.is_empty() {
                continue;
            }
            let pick = Pick::Harness(place.to_string(), h.clone());
            let open = side.is_open(&pick);
            let n = many(sum(&mine));
            let right = if n.0.is_empty() { (mine.len().to_string(), DIM) } else { n };
            out.push(Row { pick, depth, open: Some(open), label: h.clone(), state: None, right });
            if open {
                mine.iter().for_each(|&i| self.add(out, i, depth + 1, side, now, ago));
            }
        }
    }

    fn add(&self, out: &mut Vec<Row>, i: usize, depth: usize, side: &Side, now: f64, ago: &dyn Fn(f64) -> String) {
        let n = &self.nodes[i];
        let kids = self.kids.get(&i).filter(|_| depth < DEEPEST);
        let pick = Pick::Node(n.place.clone(), n.id.clone());
        let own = |s: State| {
            let (t, c) = s.look();
            if s == State::Idle { (ago(n.end), DIM) } else { (t.to_string(), c) }
        };
        let open = kids.map(|_| side.is_open(&pick));
        let busy = self.busy(i, 0);
        let below = busy - n.state.is_busy() as usize;
        // a session that waits for its subagents shows them
        let (state, right) = match n.state {
            s if below > 0 && (!s.is_busy() || s == State::Tools) => (State::Tools, (format!("{below} agent{}", if below == 1 { "" } else { "s" }), GEN)),
            State::Idle => (State::Idle, (ago(self.last(i, 0)), DIM)),
            s => (s, own(s)),
        };
        out.push(Row { pick, depth, open, label: self.label(i, now), state: Some(state), right });
        if let Some(kids) = kids.filter(|_| open == Some(true)) {
            let pick = Pick::Only(n.place.clone(), n.id.clone());
            out.push(Row { pick, depth: depth + 1, open: None, label: "main agent".into(), state: Some(n.state), right: own(n.state) });
            kids.iter().for_each(|&k| self.add(out, k, depth + 1, side, now, ago));
        }
    }
}

struct Row {
    pick: Pick,
    depth: usize,
    /// None: there is nothing below it
    open: Option<bool>,
    label: String,
    state: Option<State>,
    right: (String, Color),
}

/// The tree on the screen: what is chosen, folded and scrolled.
#[derive(Default)]
pub struct Side {
    pub tree: Tree,
    pub pick: Pick,
    /// the programs begin folded, as for a long history
    folded: bool,
    /// folded, or not folded, against the rule
    turned: HashSet<Pick>,
    /// first row on the screen, after the wheel was used
    top: Option<usize>,
    /// from the last drawing
    area: Rect,
    from: usize,
}

/// A step through the tree.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    By(isize),
    First,
    Last,
    /// fold, or go up
    Out,
    /// unfold, or go down
    In,
}

impl Side {
    /// With the programs folded, for a long history.
    pub fn folded() -> Self {
        Side { folded: true, ..Default::default() }
    }

    fn is_open(&self, p: &Pick) -> bool {
        let closed = self.folded && matches!(p, Pick::Harness(..));
        closed == self.turned.contains(p)
    }

    fn turn(&mut self, p: &Pick) {
        if !self.turned.remove(p) {
            self.turned.insert(p.clone());
        }
    }

    /// A new state of things. True if what was chosen is not there any more.
    pub fn set(&mut self, t: Tree) -> bool {
        self.tree = t;
        let gone = !self.tree.has(&self.pick);
        if gone {
            self.pick = match std::mem::take(&mut self.pick) {
                // its subagents are gone, but it is still there
                Pick::Only(p, id) if self.tree.find(&p, &id).is_some() => Pick::Node(p, id),
                p => p.server().map(|s| Pick::Server(s.to_string())).filter(|p| self.tree.has(p)).unwrap_or_default(),
            };
        }
        gone
    }

    fn chosen(&self, rows: &[Row]) -> usize {
        rows.iter().position(|r| r.pick == self.pick).unwrap_or(0)
    }

    pub fn go(&mut self, s: Step, now: f64) {
        self.top = None;
        let rows = self.tree.rows(self, now);
        let i = self.chosen(&rows);
        let to = match (s, rows[i].open) {
            (Step::By(n), _) => i.saturating_add_signed(n).min(rows.len() - 1),
            (Step::First, _) => 0,
            (Step::Last, _) => rows.len() - 1,
            (Step::Out, Some(true)) | (Step::In, Some(false)) => return self.turn(&rows[i].pick),
            (Step::Out, _) => (0..i).rev().find(|&k| rows[k].depth < rows[i].depth).unwrap_or(0),
            (Step::In, _) => (i + 1).min(rows.len() - 1),
        };
        self.pick = rows[to].pick.clone();
    }

    pub fn hide(&mut self) {
        self.area = Rect::ZERO;
    }

    pub fn contains(&self, x: u16, y: u16) -> bool {
        self.area.contains((x, y).into())
    }

    pub fn wheel(&mut self, n: isize) {
        self.top = Some(self.from.saturating_add_signed(n));
    }

    pub fn click(&mut self, x: u16, y: u16, now: f64) {
        let rows = self.tree.rows(self, now);
        let inner = self.area.inner(Margin::new(1, 1));
        let Some(i) = y.checked_sub(inner.y).filter(|_| inner.contains((x, y).into())).map(|y| self.from + y as usize).filter(|&i| i < rows.len()) else {
            return;
        };
        self.top = Some(self.from);
        let arrow = inner.x + rows[i].depth as u16 * 2;
        let on_arrow = rows[i].open.is_some() && (arrow..arrow + 2).contains(&x);
        if !on_arrow {
            self.pick = rows[i].pick.clone();
            return;
        }
        let chosen = self.chosen(&rows);
        let below = rows[i + 1..].iter().take_while(|r| r.depth > rows[i].depth).count();
        self.turn(&rows[i].pick);
        // it must not be hidden
        if (i + 1..=i + below).contains(&chosen) {
            self.pick = rows[i].pick.clone();
        }
    }

    pub fn draw(&mut self, f: &mut Frame, a: Rect, focus: bool, now: f64) {
        self.area = a;
        let rows = self.tree.rows(self, now);
        let cur = self.chosen(&rows);
        let mut b = panel(vec!["Who".bold(), if focus { "  j k h l, Enter" } else { "  t to choose" }.fg(DIM)], a.width);
        if focus {
            b = b.border_style(Style::new().fg(GEN));
        }
        let inner = b.inner(a);
        let (w, h) = (inner.width as usize, inner.height as usize);
        let most = rows.len().saturating_sub(h);
        self.from = self.top.unwrap_or(cur.saturating_sub(h * 2 / 3)).min(most);
        if most > 0 {
            b = b.title_bottom(Line::from(format!(" {} of {} ", (self.from + h).min(rows.len()), rows.len())).fg(DIM).right_aligned());
        }
        f.render_widget(b, a);
        for (y, r) in rows.iter().skip(self.from).take(h).enumerate() {
            let arrow = match r.open {
                Some(true) => "▾ ",
                Some(false) => "▸ ",
                None => "  ",
            };
            let dot = if r.state.is_some() { "● " } else { "" };
            let head = "  ".repeat(r.depth) + if r.depth == 0 && r.open.is_none() { "" } else { arrow };
            let room = w.saturating_sub(head.width() + dot.width() + r.right.0.width() + 1);
            let label = shorten(&r.label, room);
            let gap = " ".repeat(w.saturating_sub(head.width() + dot.width() + label.width() + r.right.0.width()));
            let c = r.state.map_or(DIM, |s| s.look().1);
            let l = if self.from + y == cur {
                Line::from(format!("{head}{dot}{label}{gap}{}", r.right.0)).reversed()
            } else {
                let label = match r.state {
                    None => label.bold(),
                    Some(s) if s.is_busy() => label.into(),
                    _ => label.fg(Color::Gray),
                };
                Line::from(vec![head.fg(DIM), dot.fg(c), label, gap.into(), r.right.0.clone().fg(r.right.1)])
            };
            f.render_widget(l, Rect::new(inner.x, inner.y + y as u16, inner.width, 1));
        }
    }
}

/// Cut to `w` columns, with a sign that something is missing.
fn shorten(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    let mut n = 1;
    let cut: String = s
        .chars()
        .take_while(|c| {
            n += c.width().unwrap_or(0);
            n <= w
        })
        .collect();
    if w == 0 { cut } else { cut + "…" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(h: &str, id: &str, parent: Option<&str>) -> Who {
        Who { harness: h.into(), id: id.into(), parent: parent.map(String::from), ..Default::default() }
    }

    fn tree(v: &[(Who, &str, usize, f64, State)]) -> Tree {
        Tree::new(v.iter().map(|(who, title, rank, start, state)| Item { who, title, rank: *rank, start: *start, end: *start + 1.0, state: *state }))
    }

    fn sample() -> Tree {
        tree(&[
            (who("Claude Code", "s1", None), "fix it", 9, 10.0, State::Tools),
            (who("Claude Code", "a1", Some("s1")), "look around", 8, 12.0, State::Think),
            (who("Claude Code", "a2", Some("a1")), "deeper", 8, 13.0, State::Idle),
            (who("Codex", "t1", None), "", 5, 50.0, State::Error),
            (who("Codex", "t3", Some("before")), "a child", 5, 55.0, State::Idle),
            // the title is asked for first, by a request without tools
            (who("Claude Code", "s2", None), "Generate a title", 0, 20.0, State::Idle),
            (who("Claude Code", "s2", None), "second", 9, 20.1, State::Idle),
        ])
    }

    fn text(s: &mut Side) -> String {
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(WIDTH, 16)).unwrap();
        t.draw(|f| s.draw(f, f.area(), false, 100.0)).unwrap();
        let b = t.backend().buffer();
        (1..15).map(|y| (1..WIDTH - 1).map(|x| b[(x, y)].symbol()).collect::<String>().trim_end().to_string() + "\n").collect::<String>().trim_end().into()
    }

    #[test]
    fn shows_who_works_for_whom() {
        let mut s = Side { tree: sample(), ..Default::default() };
        let t = text(&mut s);
        let l: Vec<String> = t.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
        assert_eq!(
            l[..8],
            [
                "Whole system 2 busy",
                "▾ Claude Code 2 busy",
                "● second 1m",
                "▾ ● fix it 1 agent",
                "● main agent tools",
                "▾ ● look around thinking",
                "● main agent thinking",
                "● deeper 1m",
            ],
            "{t}"
        );
        assert!(l[8] == "▾ Codex 2" && l[9].contains("session") && l[11].contains("a child") && l[12].ends_with("error"), "{t}");
    }

    #[test]
    fn covers_what_is_below() {
        let t = sample();
        let all = [who("Claude Code", "s1", None), who("Claude Code", "a2", Some("a1")), who("Codex", "t1", None), who("Claude Code", "new", Some("a1"))];
        let n = |p: Pick| all.iter().map(|w| t.covers(&p, w)).collect::<Vec<_>>();
        assert_eq!(n(Pick::All), [true; 4]);
        assert_eq!(n(Pick::Harness("".into(), "Codex".into())), [false, false, true, false]);
        assert_eq!(n(Pick::Node("".into(), "s1".into())), [true, true, false, true]);
        assert_eq!(n(Pick::Only("".into(), "s1".into())), [true, false, false, false]);
        assert_eq!(n(Pick::Node("".into(), "a1".into())), [false, true, false, true]);
    }

    #[test]
    fn keys_and_clicks_choose_and_fold() {
        let mut s = Side { tree: sample(), ..Default::default() };
        s.go(Step::By(3), 100.0);
        assert_eq!(s.pick, Pick::Node("".into(), "s1".into()));
        s.go(Step::By(1), 100.0);
        assert_eq!(s.pick, Pick::Only("".into(), "s1".into()));
        s.go(Step::Out, 100.0);
        s.go(Step::Out, 100.0);
        assert_eq!((s.pick.clone(), text(&mut s).contains("look around")), (Pick::Node("".into(), "s1".into()), false));
        s.go(Step::In, 100.0);
        assert!(text(&mut s).contains("look around"));
        s.go(Step::Out, 100.0);
        s.go(Step::Out, 100.0);
        assert_eq!(s.pick, Pick::Harness("".into(), "Claude Code".into()));
        s.go(Step::Last, 100.0);
        assert_eq!(s.pick, Pick::Node("".into(), "t1".into()));
        // the arrow of Codex hides what is chosen, so Codex is chosen then
        let y = text(&mut s).lines().position(|l| l.contains("Codex")).unwrap() as u16 + 1;
        s.click(1, y, 100.0);
        assert_eq!((s.pick.clone(), text(&mut s).contains("a child")), (Pick::Harness("".into(), "Codex".into()), false));
        s.click(8, 3, 100.0);
        assert_eq!(s.pick, Pick::Node("".into(), "s2".into()));
        s.click(8, 15, 100.0);
        assert!(s.set(Tree::default()) && s.pick == Pick::All);
        s.go(Step::Out, 1.0);
        s.go(Step::In, 1.0);
    }

    #[test]
    fn the_last_request_tells_the_state() {
        let w = || who("x", "a", None);
        let state = |v: &[(usize, f64, State)]| tree(&v.iter().map(|x| (w(), "t", x.0, x.1, x.2)).collect::<Vec<_>>()).nodes[0].state;
        // the answer after the tools ends it
        assert_eq!(state(&[(9, 1.0, State::Tools), (9, 5.0, State::Idle)]), State::Idle);
        // a request for a title that came later says nothing
        assert_eq!(state(&[(9, 1.0, State::Tools), (0, 5.0, State::Idle)]), State::Tools);
        assert_eq!(state(&[(9, 1.0, State::Write), (9, 5.0, State::Idle)]), State::Write);
    }

    #[test]
    fn circles_end() {
        let t = tree(&[(who("x", "a", Some("b")), "a", 2, 1.0, State::Idle), (who("x", "b", Some("a")), "b", 2, 2.0, State::Write)]);
        let mut s = Side { tree: t, ..Default::default() };
        assert!(text(&mut s).contains("1 busy"));
        assert!(!s.tree.covers(&Pick::Node("".into(), "c".into()), &who("x", "a", Some("b"))));
    }
}
