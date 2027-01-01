//! Edits of files as a diff: what a tool call takes out and puts in, with line numbers.
//!
//! Most calls hold only the new text and the numbers of the old lines. The old text is in the same
//! conversation, because a model has to read a file before it can change it, so `Files` collects
//! what tools have shown.

use crate::tap::Msg;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

/// unchanged lines around a change
const AROUND: usize = 2;
/// a bigger change is not compared line by line
const MOST: usize = 250_000;
/// no file has a line with this number, but a model can write anything
const MOST_LINES: usize = 10_000_000;

type Text = BTreeMap<usize, String>;

// ---------------------------------------------------------------- the files

#[derive(Clone, Debug, Default)]
struct File {
    path: String,
    /// oh-my-pi names each version of a file with four signs
    tag: String,
    /// the lines that were shown, by number
    lines: Arc<Text>,
}

/// What a conversation has shown of files, the newest last.
#[derive(Clone, Debug, Default)]
pub struct Files {
    seen: Vec<File>,
    /// calls whose results are still to come: name and arguments
    open: Vec<(String, Value)>,
}

fn base(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// One path can be the short form of the other.
fn same_path(a: &str, b: &str) -> bool {
    let bare = |p: &str| p.trim_start_matches("~/").trim_start_matches("./").trim_start_matches('/').to_string();
    let (a, b) = (bare(a), bare(b));
    let (long, short) = if a.len() > b.len() { (&a, &b) } else { (&b, &a) };
    long.strip_suffix(short.as_str()).is_some_and(|r| r.is_empty() || r.ends_with('/')) && !short.is_empty()
}

impl Files {
    pub fn of(msgs: &[Msg]) -> Files {
        let mut f = Files::default();
        msgs.iter().for_each(|m| f.add(&m.0, &m.1));
        f
    }

    fn find(&self, path: &str, tag: &str) -> Option<&File> {
        let mut new = self.seen.iter().rev();
        if tag.is_empty() { new.find(|f| same_path(&f.path, path)) } else { new.find(|f| f.tag == tag && base(&f.path) == base(path)) }
    }

    /// The next message of the conversation.
    pub fn add(&mut self, role: &str, text: &str) {
        match role {
            "tool call" => {
                let (name, args) = text.split_once(['{', '\n']).map_or((text, ""), |(n, _)| (n, &text[n.len()..]));
                self.open.push((name.trim().to_string(), serde_json::from_str(args.trim()).unwrap_or(Value::Null)));
            }
            "tool" => {
                let (name, args) = if self.open.is_empty() { Default::default() } else { self.open.remove(0) };
                self.result(&name, &args, text);
            }
            _ => self.open.clear(),
        }
    }

    fn result(&mut self, name: &str, args: &Value, text: &str) {
        let get = |keys: &[&str]| keys.iter().find_map(|k| args[*k].as_str());
        let path = get(&["path", "file_path", "filePath", "filepath", "target_file", "file"]).unwrap_or("").to_string();
        // what an edit made of the files that were known before
        let mut made: Vec<File> = vec![];
        let mut names: Vec<String> = vec![];
        if let Some(input) = get(&["input", "patch"]) {
            let lines: Vec<&str> = input.split('\n').collect();
            for s in sections(&lines) {
                names.push(s.path.clone());
                if let Some(f) = self.find(&s.path, &s.tag) {
                    made.push(File { path: s.path.clone(), tag: String::new(), lines: Arc::new(s.apply(&f.lines)) });
                }
            }
        }
        // rows with numbers, below the name of their file
        let (mut now, mut rows): (Option<(String, String)>, Text) = (None, Text::new());
        for l in text.lines() {
            if let Some((p, t)) = header(l).or_else(|| names.iter().find(|p| l.strip_suffix(':') == Some(p)).map(|p| (p.as_str(), ""))) {
                self.keep(now.take(), std::mem::take(&mut rows), &made);
                now = Some((p.to_string(), t.to_string()));
            } else if let Some((n, l)) = numbered(l, now.is_some()) {
                rows.insert(n, l.to_string());
            }
        }
        if now.is_some() {
            return self.keep(now, rows, &made);
        }
        let numbers = rows.len() > 1 || text.lines().count() == 1 && rows.len() == 1;
        if path.is_empty() {
            return;
        }
        let (old, new) = (get(&OLD), get(&NEW));
        let failed = text.trim_start().get(..5).is_some_and(|t| t.eq_ignore_ascii_case("error")) || text.contains("not found");
        if let (Some(old), Some(new)) = (old, new) {
            // tools that replace a text: carry the numbers on
            if let Some(f) = self.find(&path, "").filter(|_| !failed).cloned()
                && let Some(at) = place_of(&f.lines, &old.split('\n').collect::<Vec<_>>())
            {
                let old: Vec<&str> = old.split('\n').collect();
                let body = new.split('\n').map(String::from).collect();
                let lines = splice(&f.lines, &[(at, at + old.len(), body)]);
                self.seen.push(File { path, tag: String::new(), lines: Arc::new(lines) });
            }
        } else if let (Some(all), true) = (get(&["content", "file_text", "contents"]), name.contains("write") || name.contains("create")) {
            let lines = all.lines().enumerate().map(|(i, l)| (i + 1, l.to_string())).collect();
            self.seen.push(File { path, tag: String::new(), lines: Arc::new(lines) });
        } else if numbers {
            // another part of the same file
            let mut all = self.find(&path, "").map_or(Text::new(), |f| f.lines.as_ref().clone());
            all.extend(rows);
            self.seen.push(File { path, tag: String::new(), lines: Arc::new(all) });
        }
    }

    fn keep(&mut self, name: Option<(String, String)>, rows: Text, made: &[File]) {
        let Some((path, tag)) = name.filter(|_| !rows.is_empty()) else { return };
        // the numbers of an edit can be a guess: only good if it says the same as the result
        let fits = |t: &Text| rows.iter().all(|(n, l)| t.get(n).is_none_or(|o| o == l || l.ends_with('…')));
        let known = match tag.is_empty() {
            // only the path tells: an older version is no good
            true => self.seen.iter().rposition(|f| same_path(&f.path, &path)).filter(|i| fits(&self.seen[*i].lines)),
            false => self.seen.iter().rposition(|f| f.tag == tag && base(&f.path) == base(&path)),
        };
        let mut lines = match known {
            Some(i) => self.seen.remove(i).lines,
            None => made.iter().find(|f| base(&f.path) == base(&path) && fits(&f.lines)).map_or(Default::default(), |f| f.lines.clone()),
        };
        Arc::make_mut(&mut lines).extend(rows);
        self.seen.push(File { path, tag, lines });
    }
}

/// names of the fields with the old and the new text
pub const OLD: [&str; 6] = ["old_string", "old_text", "oldText", "oldString", "old_str", "old"];
pub const NEW: [&str; 6] = ["new_string", "new_text", "newText", "newString", "new_str", "new"];

/// "12:text" as oh-my-pi writes it, or "   12→text" and "12<tab>text" of others.
fn numbered(l: &str, colon: bool) -> Option<(usize, &str)> {
    // of a change only what is there now. Two letters can stand behind the number
    let s = l.trim_start_matches([' ', '*', '>', '+']);
    if let Some((k, t)) = s.split_once('|').filter(|x| x.0.len() > 2 && x.0.is_ascii())
        && let (n, a) = k.split_at(k.len() - 2)
        && a.bytes().all(|c| c.is_ascii_lowercase())
        && n.len() < 8
        && let Ok(n) = n.parse()
    {
        return (t != "...").then_some((n, t));
    }
    let n = s.find(|c: char| !c.is_ascii_digit()).filter(|&n| (1..8).contains(&n))?;
    let mark = s[n..].chars().next().filter(|&c| matches!(c, '→' | '\t' | '│' | '|') || c == ':' && colon)?;
    Some((s[..n].parse().ok()?, &s[n + mark.len_utf8()..]))
}

/// "[path#A1B2]" or "§path"
fn header(l: &str) -> Option<(&str, &str)> {
    let s = l.trim_end();
    // a form without a name for the version
    if let Some(p) = s.strip_prefix('§') {
        return (!p.is_empty()).then_some((p, ""));
    }
    let s = s.strip_prefix('[').and_then(|s| s.strip_suffix(']')).or_else(|| s.strip_prefix('¶'))?;
    let (path, tag) = s.rsplit_once('#')?;
    let ok = !path.is_empty() && (2..=8).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_alphanumeric());
    ok.then_some((path, tag))
}

/// The number of the line where these lines are, if all of them are known.
fn place_of(t: &Text, find: &[&str]) -> Option<usize> {
    let whole = |at: usize| find.iter().enumerate().all(|(i, l)| t.get(&(at + i)).is_some_and(|x| x.trim_end() == l.trim_end()));
    let part = |at: usize| {
        let last = find.len() - 1;
        find.iter().enumerate().all(|(i, l)| {
            t.get(&(at + i)).is_some_and(|x| match i {
                _ if last == 0 => x.contains(l),
                0 => x.ends_with(l),
                i if i == last => x.starts_with(l),
                _ => x == l,
            })
        })
    };
    if find.iter().all(|l| l.trim().is_empty()) || t.is_empty() {
        return None;
    }
    t.keys().copied().find(|&n| whole(n)).or_else(|| t.keys().copied().find(|&n| part(n)))
}

/// Replaces lines `from..to` (old numbers) by others, for each change. Later lines move.
fn splice(t: &Text, changes: &[(usize, usize, Vec<String>)]) -> Text {
    let mut out = Text::new();
    for (&n, l) in t {
        if changes.iter().any(|c| (c.0..c.1).contains(&n)) {
            continue;
        }
        let by: isize = changes.iter().filter(|c| c.1 <= n).map(|c| c.2.len() as isize - (c.1 - c.0) as isize).sum();
        out.insert(n.saturating_add_signed(by), l.clone());
    }
    for (i, c) in changes.iter().enumerate() {
        // changes at one place follow each other
        let before = |(k, o): &(usize, &(usize, usize, Vec<String>))| o.1 <= c.0 && (*k < i || o.0 < c.0);
        let by: isize = changes.iter().enumerate().filter(before).map(|(_, o)| o.2.len() as isize - (o.1 - o.0) as isize).sum();
        out.extend(c.2.iter().enumerate().map(|(k, l)| ((c.0 + k).saturating_add_signed(by), l.clone())));
    }
    out
}

// ---------------------------------------------------------------- the patch language of oh-my-pi

#[derive(Clone, Debug, PartialEq)]
enum Op {
    /// these lines go, and the body comes in their place: from, to (not included)
    Lines(usize, usize),
    /// the block that begins here, however long it is
    Block(usize),
    /// the body comes after it
    BehindBlock(usize),
    End,
    Remove,
    Move(String),
}

struct Hunk {
    op: Op,
    /// where its first line is in the input
    at: usize,
    /// lines that were cut elsewhere come here, by the name they got
    from: Option<String>,
    /// new lines: place in the input, bytes before the text
    body: Vec<(usize, usize, String)>,
}

struct Section {
    path: String,
    tag: String,
    at: usize,
    hunks: Vec<Hunk>,
}

/// `PUT 3.=5:`, `PUT >3:`, `CUT 3*`, and what these were called in other versions: `SWAP`, `INS.POST`, `DEL.BLK`,
/// `replace 3..5:`, `insert after 3:`. The second value is a name for the lines, to put them elsewhere.
fn op(l: &str) -> Option<(Op, Option<&str>)> {
    let l = l.trim();
    // an early form: only the numbers
    if let Some((a, b)) =
        l.split_once(' ').and_then(|(a, b)| Some((a.parse().ok()?, b.parse::<usize>().ok()?))).filter(|(a, b): &(usize, usize)| *a.max(b) < MOST_LINES)
    {
        return Some((Op::Lines(a, b.max(a) + 1), None));
    }
    let (l, name) = l.split_once(" @").map_or((l, None), |(l, n)| (l, Some(n.trim_end_matches(':'))));
    let word = l.split([' ', '.', ':']).next()?;
    let rest = &l[word.len()..];
    let up = rest.to_ascii_uppercase();
    let mut n = rest.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).filter_map(|s| s.parse::<usize>().ok()).filter(|n| *n < MOST_LINES);
    let (a, b) = (n.next(), n.next());
    let to = |a: usize| b.unwrap_or(a).max(a) + 1;
    let block = up.contains("BLK") || up.contains("BLOCK") || up.trim_end_matches(':').ends_with('*');
    let after = up.contains('>') || up.contains("POST") || up.contains("AFTER");
    let before = up.contains('<') || up.contains("PRE") || up.contains("BEFORE");
    let op = match word {
        "REM" => Op::Remove,
        "MV" => Op::Move(rest.trim().trim_matches('"').to_string()),
        "PUT" | "SWAP" | "INS" | "replace" | "insert" if rest.starts_with([' ', '.']) => match a {
            Some(a) if block && after => Op::BehindBlock(a),
            Some(a) if after => Op::Lines(a + 1, a + 1),
            Some(a) if before => Op::Lines(a, a),
            Some(a) if block => Op::Block(a),
            Some(a) => Op::Lines(a, to(a)),
            None if up.contains("HEAD") || before => Op::Lines(1, 1),
            None if up.contains("TAIL") || after => Op::End,
            None => return None,
        },
        "CUT" | "DEL" | "delete" if rest.starts_with([' ', '.']) => match a {
            Some(a) if block => Op::Block(a),
            Some(a) => Op::Lines(a, to(a)),
            None => return None,
        },
        _ => return None,
    };
    Some((op, name))
}

/// `≔3ab..5cd` puts the lines below it in the place of 3 to 5, `»3ab` and `«3ab` put them after and before 3.
fn sign_op(l: &str) -> Option<Op> {
    let l = l.trim_end();
    let mark = l.chars().next().filter(|c| "≔»«".contains(*c))?;
    let r = &l[mark.len_utf8()..];
    // the number, and two letters that stand for what is in the line
    let line = |s: &str| {
        let n = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        let ok = s[n..].is_empty() || s.len() == n + 2 && s[n..].bytes().all(|c| c.is_ascii_lowercase());
        s[..n].parse::<usize>().ok().filter(|n| ok && *n < MOST_LINES)
    };
    match (mark, r) {
        ('≔', _) => {
            let (a, b) = r.split_once("..").unwrap_or((r, r));
            let (a, b) = (line(a)?, line(b)?);
            Some(Op::Lines(a, b.max(a) + 1))
        }
        ('»', "BOF") | ('«', "BOF") => Some(Op::Lines(1, 1)),
        (_, "EOF") => Some(Op::End),
        ('»', _) => line(r).map(|n| Op::Lines(n + 1, n + 1)),
        _ => line(r).map(|n| Op::Lines(n, n)),
    }
}

fn sections(input: &[&str]) -> Vec<Section> {
    let mut out: Vec<Section> = vec![];
    for (i, l) in input.iter().enumerate() {
        if let Some((path, tag)) = header(l) {
            out.push(Section { path: path.into(), tag: tag.into(), at: i, hunks: vec![] });
            continue;
        }
        let Some(s) = out.last_mut() else { continue };
        // here the new lines have no mark
        if input[s.at].starts_with('§') {
            if let Some(op) = sign_op(l) {
                s.hunks.push(Hunk { op, at: i, from: None, body: vec![] });
            } else if let Some(h) = s.hunks.last_mut()
                // the line break at the end is no line
                && !(l.is_empty() && i + 1 == input.len())
            {
                h.body.push((i, 0, l.to_string()));
            }
            continue;
        }
        if let Some(t) = l.strip_prefix('+') {
            if let Some(h) = s.hunks.last_mut() {
                h.body.push((i, 1, t.to_string()));
            }
        } else if let Some((op, name)) = op(l) {
            let from = name.filter(|_| !l.starts_with("CUT") && !l.starts_with("DEL")).map(String::from);
            s.hunks.push(Hunk { op, at: i, from, body: vec![] });
        } else if !l.is_empty()
            && !l.starts_with("***")
            && let Some(h) = s.hunks.last_mut().filter(|h| !h.body.is_empty() || l.starts_with([' ', '\t']))
        {
            // the + was forgotten
            h.body.push((i, 0, l.to_string()));
        }
    }
    out
}

/// Where a block ends that begins on line `n`, by its indentation: the line behind it. None if not
/// all of it was shown.
fn block_end(t: &Text, n: usize) -> Option<usize> {
    let first = t.get(&n)?;
    let indent = |s: &str| s.len() - s.trim_start().len();
    let deep = indent(first);
    let level = |s: &str| s.bytes().take_while(|&b| b == b'#').count();
    let heading = level(first) > 0 && first[level(first)..].starts_with(' ') && !first.contains("](") && t.get(&(n + 1)).is_none_or(|l| l.is_empty());
    let more = ["else", "elif", "catch", "except", "finally", "rescue", "ensure", "#[", "@"];
    let mut end = n + 1;
    // before the block itself: marks such as #[test] or @cache
    let mut marks = more[7..].iter().any(|m| first.trim_start().starts_with(m));
    for m in n + 1.. {
        let Some(l) = t.get(&m) else {
            // the last line of the file, or of what was shown
            return (t.keys().next_back() == Some(&(m - 1)) && end == m).then_some(end);
        };
        let s = l.trim_start();
        if heading {
            if level(l) > 0 && level(l) <= level(first) {
                return Some(m);
            }
        } else if s.is_empty() {
            continue;
        } else if indent(l) == deep && marks {
            marks = more[7..].iter().any(|m| s.starts_with(m));
        } else if indent(l) == deep && (s.starts_with(['}', ')', ']']) || s == "end" || s.starts_with("</")) {
            if !s.ends_with(['{', '(', '[']) {
                return Some(m + 1);
            }
        } else if indent(l) == deep && s == "{" || indent(l) == deep && more[..7].iter().any(|m| s.starts_with(m)) {
        } else if indent(l) <= deep {
            return Some(end);
        }
        end = m + 1;
    }
    None
}

impl Section {
    /// The hunks as changes of lines, in the order of the file: (from, to, hunk). None for a block of unknown length.
    fn changes(&self, t: &Text) -> Vec<(usize, Option<usize>, &Hunk)> {
        let last = t.keys().next_back().map_or(1, |n| n + 1);
        let place = |h: &Hunk| match h.op {
            Op::Lines(a, b) => Some((a, Some(b))),
            Op::Block(a) => Some((a, block_end(t, a))),
            Op::BehindBlock(a) => Some(block_end(t, a).map_or((a + 1, Some(a + 1)), |e| (e, Some(e)))),
            Op::End => Some((last, Some(last))),
            Op::Remove | Op::Move(_) => None,
        };
        let mut v: Vec<_> = self.hunks.iter().filter_map(|h| place(h).map(|(a, b)| (a, b, h))).collect();
        v.sort_by_key(|c| c.0);
        v
    }

    fn apply(&self, t: &Text) -> Text {
        let v = self.changes(t);
        if v.iter().any(|c| c.1.is_none()) {
            return Text::new();
        }
        splice(t, &v.iter().map(|(a, b, h)| (*a, b.unwrap_or(*a), h.body.iter().map(|b| b.2.clone()).collect())).collect::<Vec<_>>())
    }
}

// ---------------------------------------------------------------- what is shown

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sign {
    /// the name of a file
    File,
    Same,
    Old,
    New,
    /// lines were left out
    Gap,
    /// old lines that nobody has seen, or another remark
    Note,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub sign: Sign,
    pub no: Option<usize>,
    pub text: String,
    /// place in the input: line, byte in it
    pub at: (usize, usize),
    /// the text stands there, letter by letter
    pub typed: bool,
    /// the words that differ from the other line of a pair
    pub marks: Vec<Range<usize>>,
}

impl Line {
    fn new(sign: Sign, no: Option<usize>, text: impl Into<String>, at: (usize, usize), typed: bool) -> Line {
        Line { sign, no, text: text.into(), at, typed, marks: vec![] }
    }
}

/// How two lists of lines differ: true for lines of the first that are in both, and the same for the second.
fn common<T: PartialEq>(a: &[T], b: &[T]) -> (Vec<bool>, Vec<bool>) {
    let (mut x, mut y) = (vec![false; a.len()], vec![false; b.len()]);
    let front = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let back = a[front..].iter().rev().zip(b[front..].iter().rev()).take_while(|(a, b)| a == b).count();
    x[..front].fill(true);
    y[..front].fill(true);
    x[a.len() - back..].fill(true);
    y[b.len() - back..].fill(true);
    let (p, q) = (&a[front..a.len() - back], &b[front..b.len() - back]);
    if p.is_empty() || q.is_empty() || p.len() * q.len() > MOST {
        return (x, y);
    }
    // the length of the longest common part from here on
    let w = q.len() + 1;
    let mut len = vec![0u32; (p.len() + 1) * w];
    for i in (0..p.len()).rev() {
        for j in (0..q.len()).rev() {
            len[i * w + j] = if p[i] == q[j] { len[(i + 1) * w + j + 1] + 1 } else { len[(i + 1) * w + j].max(len[i * w + j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < p.len() && j < q.len() {
        if p[i] == q[j] {
            (x[front + i], y[front + j]) = (true, true);
            (i, j) = (i + 1, j + 1);
        } else if len[(i + 1) * w + j] >= len[i * w + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    (x, y)
}

type Ranges = Vec<Range<usize>>;

/// The words in which two lines differ, if they have enough in common.
fn words(a: &str, b: &str) -> Option<(Ranges, Ranges)> {
    if a.len().max(b.len()) > 2000 {
        return None;
    }
    let split = |s: &str| {
        let mut v: Vec<Range<usize>> = vec![];
        let mut was = ' ';
        for (i, c) in s.char_indices() {
            let word = |c: char| c.is_alphanumeric() || c == '_';
            match v.last_mut() {
                Some(l) if word(c) && word(was) || c == ' ' && was == ' ' => l.end = i + c.len_utf8(),
                _ => v.push(i..i + c.len_utf8()),
            }
            was = c;
        }
        v
    };
    let (x, y) = (split(a), split(b));
    let (p, q) = (x.iter().map(|r| &a[r.clone()]).collect::<Vec<_>>(), y.iter().map(|r| &b[r.clone()]).collect::<Vec<_>>());
    let (p, q) = common(&p, &q);
    let same: usize = x.iter().zip(&p).filter(|(r, s)| **s && !a[(*r).clone()].trim().is_empty()).map(|(r, _)| r.len()).sum();
    if same * 5 < a.trim().len().max(b.trim().len()) * 2 {
        return None;
    }
    let join = |s: &str, v: Vec<Range<usize>>, same: Vec<bool>| {
        let mut out: Vec<Range<usize>> = vec![];
        for (r, _) in v.into_iter().zip(same).filter(|x| !x.1) {
            match out.last_mut() {
                // only a space between two changes: one change
                Some(l) if s[l.end..r.start].trim().is_empty() => l.end = r.end,
                _ => out.push(r),
            }
        }
        // the indentation is no word
        let from = s.len() - s.trim_start().len();
        out.iter_mut().for_each(|r| r.start = r.start.max(from).min(r.end));
        out.retain(|r| !r.is_empty());
        out
    };
    Some((join(a, x, p), join(b, y, q)))
}

/// Marks the words that changed wherever as many lines come as go.
fn mark(v: &mut [Line]) {
    let mut i = 0;
    while i < v.len() {
        let n = v[i..].iter().take_while(|l| l.sign == Sign::Old).count();
        let m = v[i + n..].iter().take_while(|l| l.sign == Sign::New).count();
        if n > 0 && n == m {
            for k in i..i + n {
                if let Some((a, b)) = words(&v[k].text, &v[k + n].text) {
                    (v[k].marks, v[k + n].marks) = (a, b);
                }
            }
        }
        i += (n + m).max(1);
    }
}

/// Old and new lines of one place, mixed: what is in both appears once.
fn mix(old: Vec<Line>, new: Vec<Line>, whole: bool, out: &mut Vec<Line>) {
    let text = |v: &[Line]| v.iter().map(|l| l.text.trim_end().to_string()).collect::<Vec<_>>();
    let (x, y) = if whole {
        common(&text(&old), &text(&new))
    } else {
        // more is to come: only the start is certain
        let n = old.iter().zip(&new).take_while(|(a, b)| a.text == b.text).count();
        ((0..old.len()).map(|i| i < n).collect(), (0..new.len()).map(|i| i < n).collect())
    };
    let mut new = new.into_iter().zip(y).peekable();
    for (l, same) in old.into_iter().zip(x) {
        if !same {
            out.push(l);
            continue;
        }
        while let Some((l, _)) = new.next_if(|n| !n.1) {
            out.push(l);
        }
        if let Some((l, _)) = new.next() {
            out.push(Line { sign: Sign::Same, ..l });
        }
    }
    out.extend(new.map(|n| n.0));
}

/// A patch as a diff. None if it is something else. `closed`: nothing follows.
pub fn patch(input: &[&str], closed: bool, files: &Files) -> Option<Vec<Line>> {
    let first = input.iter().position(|l| !l.trim().is_empty() && !l.starts_with("*** Begin"))?;
    let l = input[first];
    if ["*** Update", "*** Add", "*** Delete", "--- ", "diff --git", "@@"].iter().any(|m| l.starts_with(m)) {
        return Some(unified(input));
    }
    if header(l).is_none() {
        // the name of the file is just being written
        return (!closed && first + 1 == input.len() && l.starts_with(['[', '¶', '§']))
            .then(|| vec![Line::new(Sign::File, None, l.trim_matches(['[', '¶', '§']), (first, 0), false)]);
    }
    let all = sections(input);
    let mut out = vec![];
    for (i, s) in all.iter().enumerate() {
        let file = files.find(&s.path, &s.tag);
        let none = Arc::default();
        let known: &Text = file.map_or(&none, |f| &f.lines);
        let head = out.len();
        out.push(Line::new(Sign::File, None, s.path.as_str(), (s.at, 0), false));
        let last = s.hunks.last().map(|h| h.at);
        let changes = s.changes(known);
        // the next old line that was not shown yet, and how far new numbers are ahead
        let (mut next, mut by) = (0usize, 0isize);
        for (k, (a, b, h)) in changes.iter().enumerate() {
            let (a, at) = (*a, (h.at, 0));
            let done = closed || i + 1 < all.len() || last != Some(h.at);
            let same = |n: usize, by: isize, at| known.get(&n).map(|l| Line::new(Sign::Same, Some(n.saturating_add_signed(by)), l.as_str(), at, false));
            let from = a.saturating_sub(AROUND).max(next);
            if k > 0 && from > next {
                out.push(Line::new(Sign::Gap, None, "", at, false));
            }
            out.extend((from..a).filter_map(|n| same(n, by, at)));
            let end = b.unwrap_or(a + 1).max(a);
            let mut old: Vec<Line> = known.range(a..end).map(|(&n, l)| Line::new(Sign::Old, Some(n), l.as_str(), at, false)).collect();
            let missing = end - a - old.len();
            let new: Vec<Line> = (h.body.iter().enumerate())
                .map(|(i, (l, skip, t))| Line::new(Sign::New, Some((a + i).saturating_add_signed(by)), t.as_str(), (*l, *skip), true))
                .collect();
            let grow = new.len() as isize - (end - a) as isize;
            if missing > 0 || b.is_none() {
                old.clear();
                let what = match (b, end - a) {
                    (None, _) => format!("the block at line {a}, not shown in this conversation"),
                    (_, 1) => format!("line {a}, not shown in this conversation"),
                    _ => format!("lines {a} to {}, not shown in this conversation", end - 1),
                };
                out.push(Line::new(Sign::Note, None, what, at, false));
                out.extend(new);
            } else {
                mix(old, new, done, &mut out);
            }
            if let Some(n) = h.from.as_ref().filter(|_| h.body.is_empty()) {
                out.push(Line::new(Sign::Note, None, format!("the lines that were cut as @{n}"), at, false));
            }
            by += grow;
            next = end;
            if done {
                let at = h.body.last().map_or(at, |b| (b.0, b.1 + b.2.len()));
                let stop = changes.get(k + 1).map_or(usize::MAX, |c| c.0).min(end + AROUND);
                out.extend((end..stop).filter_map(|n| same(n, by, at)));
                next = stop.max(end);
            }
        }
        for h in &s.hunks {
            match &h.op {
                Op::Remove => out.push(Line::new(Sign::Note, None, "the file is deleted", (h.at, 0), false)),
                Op::Move(to) => out.push(Line::new(Sign::Note, None, format!("the file moves to {to}"), (h.at, 0), false)),
                _ => {}
            }
        }
        count(&mut out[head..]);
    }
    mark(&mut out);
    Some(out)
}

/// Writes behind the name of the file how many lines come and go.
fn count(v: &mut [Line]) {
    let n = |s: Sign| v.iter().filter(|l| l.sign == s).count();
    let (new, old) = (n(Sign::New), n(Sign::Old));
    v[0].no = Some(new << 32 | old);
}

/// Lines that come and go in a file, from the first line of `count`.
pub fn counts(l: &Line) -> (usize, usize) {
    l.no.map_or((0, 0), |n| (n >> 32, n & 0xffff_ffff))
}

/// The usual diff, and the patches of Codex.
fn unified(input: &[&str]) -> Vec<Line> {
    let mut out: Vec<Line> = vec![];
    let mut head = None;
    let (mut old, mut new): (Option<usize>, Option<usize>) = (None, None);
    for (i, l) in input.iter().enumerate() {
        let line = |s, no, skip: usize| Line::new(s, no, &l[skip..], (i, skip), true);
        let step = |n: &mut Option<usize>| n.as_mut().map(|n| std::mem::replace(n, *n + 1));
        let named = ["*** Update File: ", "*** Add File: ", "*** Delete File: ", "+++ b/", "+++ "].iter().find_map(|m| l.strip_prefix(m));
        if let Some(p) = named.filter(|p| *p != "/dev/null") {
            if let Some(h) = head.replace(out.len()) {
                count(&mut out[h..]);
            }
            out.push(Line::new(Sign::File, None, p, (i, 0), false));
            (old, new) = (None, None);
        } else if let Some(s) = l.strip_prefix("@@") {
            let mut n = s.split("@@").next().unwrap_or("").split([' ', ',']).filter_map(|w| w.strip_prefix(['-', '+'])?.parse().ok());
            (old, new) = (n.next(), n.next());
            if out.last().is_some_and(|l| l.sign != Sign::File) {
                out.push(Line::new(Sign::Gap, None, "", (i, 0), false));
            }
        } else if l.starts_with("--- ") || l.starts_with("***") || l.starts_with("diff --git") || l.starts_with("index ") || l.starts_with("+++ ") {
        } else if l.starts_with('+') {
            out.push(line(Sign::New, step(&mut new), 1));
        } else if l.starts_with('-') {
            out.push(line(Sign::Old, step(&mut old), 1));
        } else if i + 1 < input.len() || !l.is_empty() {
            step(&mut old);
            out.push(line(Sign::Same, step(&mut new), l.starts_with(' ') as usize));
        }
    }
    if let Some(h) = head {
        count(&mut out[h..]);
    }
    mark(&mut out);
    out
}

/// One text that is replaced by another. `new`: its lines, and whether all of them are there. The places of
/// old lines are those in the old text.
pub fn replace(old: &[&str], new: Option<(&[&str], bool)>, path: &str, files: &Files) -> Vec<Line> {
    let known = files.find(path, "").map(|f| f.lines.clone()).unwrap_or_default();
    let a = place_of(&known, old);
    let lines = |v: &[&str], sign| v.iter().enumerate().map(|(i, l)| Line::new(sign, a.map(|a| a + i), *l, (i, 0), true)).collect::<Vec<_>>();
    let gone = lines(old, Sign::Old);
    let around = |from: usize, to: usize, by: isize, at| {
        (from.max(1)..to).filter_map(|n| Some(Line::new(Sign::Same, Some(n.saturating_add_signed(by)), known.get(&n)?.as_str(), at, false))).collect::<Vec<_>>()
    };
    let mut out = a.map_or(vec![], |a| around(a.saturating_sub(AROUND), a, 0, (0, 0)));
    match new {
        None => out.extend(gone),
        Some((new, done)) => {
            mix(gone, lines(new, Sign::New), done, &mut out);
            if let Some(a) = a.filter(|_| done) {
                let end = a + old.len();
                out.extend(around(
                    end,
                    end + AROUND,
                    new.len() as isize - old.len() as isize,
                    (new.len().saturating_sub(1), new.last().map_or(0, |l| l.len())),
                ));
            }
        }
    }
    mark(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msgs(v: &[(&str, &str)]) -> Vec<Msg> {
        v.iter().map(|m| Arc::new((m.0.to_string(), m.1.to_string()))).collect()
    }

    /// The form in which oh-my-pi keeps a diff.
    fn shown(v: &[Line]) -> Vec<String> {
        let row = |l: &Line| {
            let no = l.no.map_or(String::new(), |n| n.to_string());
            match l.sign {
                Sign::File => format!("{} +{} -{}", l.text, counts(l).0, counts(l).1),
                Sign::Gap => "…".into(),
                Sign::Note => format!("? {}", l.text),
                Sign::Same => format!(" {no}|{}", l.text),
                Sign::Old => format!("-{no}|{}", l.text),
                Sign::New => format!("+{no}|{}", l.text),
            }
        };
        v.iter().map(row).collect()
    }

    const READ: &str = "[src/a.py#A1B2]\n1:def greet(name):\n2:    msg = \"Hello, \" + name\n3:    print(msg)\n4:greet(\"world\")\n5:\n6:end()";

    fn edit(input: &str) -> Vec<String> {
        let f = Files::of(&msgs(&[("tool call", "read {\"path\": \"src/a.py\"}"), ("tool", READ)]));
        shown(&patch(&input.split('\n').collect::<Vec<_>>(), true, &f).unwrap())
    }

    #[test]
    fn the_patches_of_oh_my_pi() {
        let want = [
            "src/a.py +1 -1",
            " 1|def greet(name):",
            "-2|    msg = \"Hello, \" + name",
            "+2|    msg = \"Hi, \" + name",
            " 3|    print(msg)",
            " 4|greet(\"world\")",
        ];
        for op in ["PUT 2.=2:", "PUT 2:", "SWAP 2.=2:", "replace 2..2:"] {
            assert_eq!(edit(&format!("*** Begin Patch\n[src/a.py#A1B2]\n{op}\n+    msg = \"Hi, \" + name\n*** End Patch")), want, "{op}");
        }
        for op in ["PUT >1:", "PUT <2:", "INS.POST 1:", "INS.PRE 2:", "insert after 1:"] {
            let l = edit(&format!("[src/a.py#A1B2]\n{op}\n+    x = 1"));
            assert_eq!(l, ["src/a.py +1 -0", " 1|def greet(name):", "+2|    x = 1", " 3|    msg = \"Hello, \" + name", " 4|    print(msg)"], "{op}");
        }
        for op in ["CUT 2.=3", "DEL 2.=3", "DEL 2-3", "delete 2..3"] {
            assert_eq!(edit(&format!("[src/a.py#A1B2]\n{op}")).len(), 1 + 1 + 2 + 2, "{op}");
        }
        for op in ["PUT 1*:", "SWAP.BLK 1:"] {
            let l = edit(&format!("[src/a.py#A1B2]\n{op}\n+def greet(name):\n+    pass"));
            assert_eq!(l[..5], ["src/a.py +1 -2", " 1|def greet(name):", "-2|    msg = \"Hello, \" + name", "-3|    print(msg)", "+2|    pass"], "{op}");
        }
        // two places, and what the numbers become
        let l = edit("[src/a.py#A1B2]\nPUT <1:\n+a\n+b\nCUT 6");
        assert_eq!(
            l,
            ["src/a.py +2 -1", "+1|a", "+2|b", " 3|def greet(name):", " 4|    msg = \"Hello, \" + name", "…", " 6|greet(\"world\")", " 7|", "-6|end()"]
        );
        assert_eq!(edit("[src/a.py#A1B2]\nREM"), ["src/a.py +0 -0", "? the file is deleted"]);
        // another version of the file: its lines are not known
        assert_eq!(edit("[src/a.py#0000]\nPUT 2.=3:\n+x"), ["src/a.py +1 -0", "? lines 2 to 3, not shown in this conversation", "+2|x"]);
        // half of it
        let f = Files::default();
        for n in 0..40 {
            let s = &"[a.py#A1B2]\nPUT 1.=1:\n+text\nCUT 4\n"[..n.min(34)];
            patch(&s.split('\n').collect::<Vec<_>>(), false, &f);
        }
        assert!(patch(&["words"], true, &f).is_none());
        for s in
            ["[a.py#A1B2]\nPUT 1.=18446744073709551615:\n+x", "§a.py\n≔1..999999999999\nx", "[a.py#A1B2]\n5 18446744073709551615\n+x", "§a.py\n≔1..9999999\nx"]
        {
            patch(&s.split('\n').collect::<Vec<_>>(), true, &f);
        }
    }

    #[test]
    fn edits_with_signs() {
        let read = " 1ab|def greet(name):\n 2cd|    msg = name\n 3ef|    print(msg)\n 4gh|greet(1)\n 5ij|end()";
        let call = "edit {\"input\": \"§src/a.py\\n≔2cd..3ef\\n    print(name)\\n»5ij\\nmore()\\n\"}";
        let mut f = Files::of(&msgs(&[("tool call", "read {\"path\": \"src/a.py\"}"), ("tool", read)]));
        let of = |s: &str, f: &Files| shown(&patch(&s.split('\n').collect::<Vec<_>>(), true, f).unwrap());
        assert_eq!(
            of("§src/a.py\n≔2cd..3ef\n    print(name)\n»5ij\nmore()\n", &f),
            ["src/a.py +2 -2", " 1|def greet(name):", "-2|    msg = name", "-3|    print(msg)", "+2|    print(name)", " 3|greet(1)", " 4|end()", "+5|more()"]
        );
        // what the tool answers has the new numbers
        f.add("tool call", call);
        f.add("tool", "src/a.py:\n 1ab|def greet(name):\n-2--|    msg = name\n-3--|    print(msg)\n+2xy|    print(name)\n 3gh|greet(1)\n 4cn|...");
        assert_eq!(of("§src/a.py\n«5zz\nx = 1", &f), ["src/a.py +1 -0", " 3|greet(1)", " 4|end()", "+5|x = 1", " 6|more()"]);
        for n in 0..30 {
            let s: String = "§a.py\n≔1ab..2cd\ntext\n«EOF\n".chars().take(n).collect();
            patch(&s.split('\n').collect::<Vec<_>>(), false, &f);
        }
    }

    #[test]
    fn an_edit_makes_the_next_version() {
        let call = "edit {\"input\": \"[src/a.py#A1B2]\\nPUT 2.=3:\\n+    print(name)\"}";
        let f = Files::of(&msgs(&[
            ("tool call", "read {\"path\": \"src/a.py\"}"),
            ("tool", READ),
            ("tool call", call),
            ("tool", "[src/a.py#C3D4]\n1:def greet(name):\n2:    print(name)"),
        ]));
        // line 5 was not in the result, but is known
        let l = shown(&patch(&["[src/a.py#C3D4]", "CUT 5"], true, &f).unwrap());
        assert_eq!(l, ["src/a.py +0 -1", " 3|greet(\"world\")", " 4|", "-5|end()"]);
    }

    #[test]
    fn a_text_that_is_replaced() {
        let read = "     1\tone\n     2\ttwo\n     3\tthree\n     4\tfour\n     5\tfive";
        let f = Files::of(&msgs(&[("tool call", "Read {\"file_path\": \"/x/a.txt\"}"), ("tool", read)]));
        let l = replace(&["two", "three"], Some((&["two", "drei", "vier"], true)), "/x/a.txt", &f);
        assert_eq!(shown(&l), [" 1|one", " 2|two", "-3|three", "+3|drei", "+4|vier", " 5|four", " 6|five"]);
        assert_eq!(shown(&replace(&["a b c d", "x"], Some((&["a b e d"], false)), "", &f)), ["-|a b c d", "-|x", "+|a b e d"]);
        let three = Vec::from([Range { start: 4, end: 7 }]);
        let l = replace(&["let abc = 1;"], Some((&["let abd = 1;"], true)), "", &f);
        assert_eq!((l[0].marks.clone(), l[1].marks.clone()), (three.clone(), three));
        assert!(replace(&[], Some((&[], true)), "", &f).is_empty());
    }

    #[test]
    fn usual_diffs() {
        let s = "--- a/x.c\n+++ b/x.c\n@@ -3,2 +3,3 @@ f\n a\n-b\n+c\n+d\n@@ -9 +10 @@\n-e";
        let l = patch(&s.split('\n').collect::<Vec<_>>(), true, &Files::default()).unwrap();
        assert_eq!(shown(&l), ["x.c +2 -2", " 3|a", "-4|b", "+4|c", "+5|d", "…", "-9|e"]);
        let l = patch(&["*** Begin Patch", "*** Update File: a.rs", "@@ fn x", "-a", "+b", "*** End Patch"], true, &Files::default()).unwrap();
        assert_eq!(shown(&l), ["a.rs +1 -1", "-|a", "+|b"]);
    }

    /// Compares with the diffs that oh-my-pi made itself, for all sessions of this user:
    /// cargo test --release against_oh_my_pi -- --ignored --nocapture
    #[test]
    #[ignore]
    fn against_oh_my_pi() {
        fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out)
                } else if p.extension().is_some_and(|e| e == "jsonl") {
                    out.push(p)
                }
            }
        }
        let mut files = vec![];
        walk(&std::path::Path::new(&std::env::var("HOME").unwrap()).join(".omp/agent/sessions"), &mut files);
        let changed = |v: &[String]| v.iter().filter(|l| l.starts_with(['+', '-'])).cloned().collect::<Vec<_>>();
        let mut by = std::collections::HashMap::new();
        // what is left when a line that goes and one that comes with the same text cancel out
        let net = |v: &[String]| {
            let mut m = BTreeMap::new();
            for l in v.iter().filter(|l| l.starts_with(['+', '-'])) {
                *m.entry(l.split_once('|').map_or("", |x| x.1).trim_end().to_string()).or_insert(0) += if l.starts_with('+') { 1 } else { -1 };
            }
            m.retain(|_, n| *n != 0);
            m
        };
        let mut alike = 0;
        let (mut same, mut unseen, mut other, mut bad) = (0, 0, 0, vec![]);
        for p in files {
            let Ok(s) = std::fs::read_to_string(&p) else { continue };
            let (mut f, mut calls) = (Files::default(), std::collections::HashMap::new());
            for v in s.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
                let m = &v["message"];
                for c in m["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "toolCall") {
                    calls.insert(c["id"].as_str().unwrap_or("").to_string(), (c["name"].as_str().unwrap_or("").to_string(), c["arguments"].clone()));
                }
                if m["role"] != "toolResult" {
                    continue;
                }
                let Some((name, args)) = calls.remove(m["toolCallId"].as_str().unwrap_or("")) else { continue };
                let input = args["input"].as_str().unwrap_or("").to_string();
                let want: Vec<String> = m["details"]["diff"].as_str().unwrap_or("").split('\n').map(String::from).collect();
                if name == "edit" && !changed(&want).is_empty() && header(input.trim_start_matches("*** Begin Patch\n").lines().next().unwrap_or("")).is_some()
                {
                    let got = shown(&patch(&input.split('\n').collect::<Vec<_>>(), true, &f).unwrap_or_default());
                    if got.iter().any(|l| l.starts_with("? line") || l.starts_with("? the block")) {
                        unseen += 1;
                    } else if changed(&got) == changed(&want) {
                        same += 1;
                    } else if net(&got) == net(&want) {
                        alike += 1;
                    } else {
                        other += 1;
                        let new = input.contains("PUT ") || input.contains("CUT ");
                        *by.entry(new).or_insert(0) += 1;
                        if new && input.len() < 1200 {
                            bad.push(format!("{}\n{input}\n--- got\n{}\n--- want\n{}\n", p.display(), got.join("\n"), want.join("\n")))
                        }
                    }
                }
                let text: String = m["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
                f.add("tool call", &format!("{name} {args}"));
                f.add("tool", &text);
            }
        }
        println!("same {same}, same effect {alike}, not shown before {unseen}, different {other} {by:?}");
        bad.iter().rev().step_by((bad.len() / 14).max(1)).take(14).for_each(|b| println!("=======\n{}", b.chars().take(2500).collect::<String>()));
    }
}
