//! Turns the text of a model into styled rows: Markdown with code, math and tables, or a tool call.
//!
//! Text arrives bit by bit, so the work is kept: rows of finished lines are never made again, only
//! the end of the text (an open line, a growing table). Every piece of a row knows which bytes of
//! the text it stands for, so that the cursor of the Live tab can run through it.

use crate::code::{self, Lang, Named, Open};
use crate::edits::{self, Files, Sign};
use crate::guess::{self, Looks};
use crate::latex;
use crate::pics::{self, MARK, Picture, State};
use ratatui::prelude::*;
use std::sync::Arc;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const DIM: Style = Style::new().fg(Color::DarkGray);
const CODE: Style = Style::new().fg(Color::Yellow);
const MATH: Style = Style::new().fg(Color::LightMagenta);
const LINK: Style = Style::new().fg(Color::Blue).add_modifier(Modifier::UNDERLINED);
const HEAD: Style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
/// a longer line is shown without looking for styles in it
const LONG_LINE: usize = 20_000;
/// how far the end of **bold** and the like is looked for
const REACH: usize = 2000;
/// a longer tool call is shown as it is
const LONG_CALL: usize = 300_000;
/// JSON up to this length fits on one line
const SHORT_JSON: usize = 76;
/// a line of code up to this width is not wrapped, but can be scrolled sideways
const WIDE: usize = 500;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// as it is, without pictures
    Raw,
    Plain,
    Markdown,
    /// "name {json}"
    Call,
    /// JSON without line breaks: its fields, one below the other
    Json,
    Code(&'static str),
}

impl Mode {
    /// For a message of the prompt. Results of tools are files and listings more often than Markdown.
    pub fn of(role: &str, text: &str) -> Mode {
        let t = text.trim_start();
        match role {
            "tools" => Mode::Json,
            "tool call" => Mode::Call,
            "tool" if t.len() > SHORT_JSON && ["{\"", "[{", "[\""].iter().any(|s| t.starts_with(s)) && !t.trim_end().contains('\n') => Mode::Json,
            "tool" if t.starts_with("{\"") || t.starts_with("[{") || t.starts_with("{\n") => Mode::Code("json"),
            "tool" | "before" | "after" => Mode::Plain,
            _ => Mode::Markdown,
        }
    }
}

/// A part of a row: bytes `a..b` of the text, or `own` in their place.
#[derive(Clone, Debug)]
pub struct Piece {
    a: usize,
    b: usize,
    own: Option<Box<str>>,
    st: Style,
}

#[derive(Clone, Debug, Default)]
pub struct Row {
    /// the first byte of the text that this row stands for
    pub at: usize,
    pieces: Vec<Piece>,
    pub pic: Option<Strip>,
    /// It moves sideways, behind this many pieces that stay.
    pub slides: Option<usize>,
    pub why: Why,
}

/// Which rule made a row, for the `x` key and `llamatop gaps`.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Why {
    /// empty: the usual for this kind of text
    pub what: &'static str,
    pub name: Name,
}

/// A language, and how it was found.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Name {
    pub lang: &'static str,
    pub by: By,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum By {
    #[default]
    Nothing,
    /// the text or the field says so
    Said,
    Path,
    Looks,
}

impl Name {
    fn of(path: Option<Named>, looks: impl FnOnce() -> Option<Named>) -> (Option<Named>, Name) {
        let by = if path.is_some() { By::Path } else { By::Looks };
        let n = path.or_else(looks);
        (n, n.map_or(Name::default(), |n| Name { lang: n.1, by }))
    }
    fn said(l: Option<&'static Lang>) -> Name {
        l.map_or(Name::default(), |l| Name { lang: l.name(), by: By::Said })
    }
}

impl Why {
    fn code(what: &'static str, name: Name) -> Why {
        Why { what, name }
    }

    /// "code · rust, guessed"
    pub fn words(&self) -> String {
        let how = match self.name.by {
            _ if self.name.lang == "?" => return format!("{} · language?", self.what),
            By::Nothing => return self.what.to_string(),
            By::Said => "",
            By::Path => ", by file",
            By::Looks => ", guessed",
        };
        format!("{} · {}{how}", self.what, self.name.lang)
    }
}

/// What may have gone wrong with a row.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Gap {
    /// looks like code and is shown as text
    Code,
    /// words that are shown as code
    Words,
    /// nobody knows this language
    Lang,
    /// marks of a chat template in the text
    Marks,
    /// marks of Markdown or of formulas that were left in the text
    Styles,
    /// the arguments of a call cannot be read
    Call,
    /// too long to be formatted
    Long,
}

impl Gap {
    pub fn words(self) -> &'static str {
        match self {
            Gap::Code => "looks like code",
            Gap::Words => "looks like words",
            Gap::Lang => "language?",
            Gap::Marks => "template marks",
            Gap::Styles => "marks left",
            Gap::Call => "broken call",
            Gap::Long => "too long",
        }
    }
}

/// One row of a picture that takes `cols` x `rows` on the screen.
#[derive(Clone, Debug)]
pub struct Strip {
    pub pic: Arc<Picture>,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
}

/// The room for the text: its width, the most rows for a picture, and the size of a character in
/// pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Room {
    pub w: usize,
    pub rows: usize,
    pub cell: (u16, u16),
    /// long lines of code are wrapped
    pub wrap: bool,
}

impl Default for Room {
    fn default() -> Self {
        Room { w: 80, rows: 20, cell: (8, 16), wrap: true }
    }
}

impl Row {
    pub fn width(&self, text: &str) -> usize {
        width(text, &self.pieces)
    }

    /// The row as it looks when the text is shown up to byte `upto`, without its first `x` columns if it slides.
    pub fn line(&self, text: &str, upto: usize, base: Style, x: usize) -> Line<'static> {
        let mut skip = if self.slides.is_some() { x } else { 0 };
        let shown = self.pieces.iter().enumerate().filter(|(_, p)| p.a < upto || p.a == p.b && p.a <= upto).map(|(i, p)| {
            let s = p.text(text);
            let mut n = if p.b <= upto { s.len() } else { (upto - p.a).min(s.len()) };
            while !s.is_char_boundary(n) {
                n -= 1;
            }
            let s = if self.slides.is_some_and(|k| i >= k) { cut(&s[..n], &mut skip) } else { s[..n].to_string() };
            Span::styled(s, base.patch(p.st))
        });
        Line::from(shown.collect::<Vec<_>>())
    }
}

/// Leaves out the first `skip` columns, and counts them off.
fn cut(s: &str, skip: &mut usize) -> String {
    if *skip == 0 {
        return s.to_string();
    }
    for (i, c) in s.char_indices() {
        let w = c.width().unwrap_or(0);
        if *skip == 0 {
            return s[i..].to_string();
        }
        if w > *skip {
            // half of a wide character is left
            let half = " ".repeat(w - std::mem::take(skip));
            return half + &s[i + c.len_utf8()..];
        }
        *skip -= w;
    }
    String::new()
}

impl Piece {
    fn src(a: usize, b: usize, st: Style) -> Self {
        Piece { a, b, own: None, st }
    }
    fn own(a: usize, b: usize, s: impl Into<Box<str>>, st: Style) -> Self {
        Piece { a, b, own: Some(s.into()), st }
    }
    fn text<'a>(&'a self, text: &'a str) -> &'a str {
        self.own.as_deref().unwrap_or_else(|| text.get(self.a..self.b).unwrap_or(""))
    }
}

impl Row {
    /// The row as plain text.
    pub fn plain(&self, text: &str) -> String {
        self.pieces.iter().map(|p| p.text(text)).collect()
    }

    /// What is suspicious about this row of `text`.
    pub fn gap(&self, text: &str, mode: Mode) -> Option<Gap> {
        let what = self.why.what;
        match what {
            "too long" => return Some(Gap::Long),
            "call, not JSON" => return Some(Gap::Call),
            "picture" | "raw" => return None,
            _ => {}
        }
        if self.why.name.lang == "?" {
            return Some(Gap::Lang);
        }
        // in a call the text has escapes, so only the row itself says something
        let (own, src);
        let line = if matches!(mode, Mode::Call | Mode::Json) {
            own = self.pieces.iter().filter(|p| !p.text(text).ends_with("│ ")).map(|p| p.text(text)).collect::<String>();
            own.as_str()
        } else {
            let at = code::floor(text, self.at);
            let a = text[..at].rfind('\n').map_or(0, |n| n + 1);
            src = &text[a..text[at..].find('\n').map_or(text.len(), |n| at + n)];
            src
        };
        let looks = || guess::line(&line[guess::number(line).0..]);
        let is_code = |l: &str| {
            let t = l[guess::number(l).0..].trim();
            // a note of a program in brackets, or only signs
            let note = t.starts_with('[') && t.ends_with(']') || !t.contains(char::is_alphabetic);
            // <word>: a mark around a part of the text
            let note = note || what == "text" && t.starts_with('<') && t.ends_with('>') && !t.contains([' ', '=']);
            !note && !t.starts_with("```") && matches!(guess::line(t), Looks::Code | Looks::SureCode)
        };
        // what tools print is full of single lines that look like code
        let more = || {
            let at = code::floor(text, self.at);
            let b = text[at..].find('\n').map_or(text.len(), |n| at + n);
            let a = text[..at].rfind('\n').unwrap_or(0);
            let next = text[b..].lines().find(|l| !l.trim().is_empty());
            next.is_some_and(is_code) || text[..a].lines().next_back().is_some_and(is_code)
        };
        match what {
            "text" | "plain" => {
                // in quotes it is talked about
                let bare: String = self.pieces.iter().filter(|p| p.st.fg != CODE.fg && p.st.fg != MATH.fg).map(|p| p.text(text)).collect();
                if bare.char_indices().any(|(i, c)| c == '<' && crate::template::barred_len(&bare[i..]).is_some()) {
                    Some(Gap::Marks)
                } else if is_code(line) && (what == "text" || more()) {
                    Some(Gap::Code)
                } else if what == "text" && (bare.contains("**") || ["\\frac", "\\text{", "\\begin{", "\\cdot", "$$"].iter().any(|m| bare.contains(m))) {
                    Some(Gap::Styles)
                } else {
                    None
                }
            }
            // words in a comment or in quotes belong there
            "code, no marks" => {
                let quiet = self.pieces.last().is_some_and(|p| [Some(Color::DarkGray), Some(Color::Green)].contains(&p.st.fg));
                // one line in the middle of code can have words only
                let next = || {
                    let at = code::floor(text, self.at);
                    let b = text[at..].find('\n').map_or(text.len(), |n| at + n);
                    text[b..].lines().find(|l| !l.trim().is_empty()).is_none_or(|l| guess::line(&l[guess::number(l).0..]) == Looks::Prose)
                };
                (!quiet && looks() == Looks::Prose && next()).then_some(Gap::Words)
            }
            _ => None,
        }
    }
}

/// What is open at the start of a line.
#[derive(Clone, Default)]
enum Block {
    #[default]
    Text,
    Fence {
        mark: char,
        len: usize,
        indent: usize,
        lang: Option<&'static Lang>,
        name: Name,
        open: Open,
        lines: usize,
    },
    /// code without marks around it
    Loose {
        lang: Option<&'static Lang>,
        name: Name,
        open: Open,
    },
    /// until this closes it
    Math(String),
    /// a file with the number of each line before it
    Listing {
        file: File,
        name: Name,
        open: Open,
        /// in Markdown: the mark that ends the block of code, and its language
        fence: Option<(char, usize, Option<&'static Lang>)>,
        /// only some lines of the file, as a search finds them
        hits: bool,
    },
    /// what a compiler shows of a file: `12 | code`, `   |  ^^^^`
    Message(Option<&'static Lang>, Name),
    /// what `diff` and git print, without marks around it
    Diff {
        /// lines that are still to come in this part
        left: (usize, usize),
        /// of a text, so that its long lines are wrapped
        words: bool,
    },
}

impl Block {
    fn why(&self, mode: Mode) -> Why {
        match self {
            Block::Text => Why::code(
                match mode {
                    Mode::Raw => "raw",
                    Mode::Plain => "plain",
                    Mode::Call | Mode::Json => "too long",
                    _ => "text",
                },
                Name::default(),
            ),
            Block::Fence { name, .. } => Why::code("code", *name),
            Block::Loose { name, .. } => Why::code("code, no marks", *name),
            Block::Math(_) => Why::code("formula", Name::default()),
            Block::Listing { name, hits, .. } => Why::code(if *hits { "search" } else { "file" }, *name),
            Block::Message(_, name) => Why::code("message", *name),
            Block::Diff { .. } => Why::code("diff", Name::default()),
        }
    }
}

#[derive(Clone, Copy)]
enum File {
    Markdown,
    Code(Option<&'static Lang>),
}

/// A piece of code in a text: its bytes there, and how it reads without marks, line numbers and
/// escapes.
#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    pub a: usize,
    pub b: usize,
    pub text: String,
}

/// All the code in a finished text.
pub fn code_blocks(text: &str, mode: Mode) -> Vec<Code> {
    let mut f = Formatter::new(mode, Room::default());
    f.blocks = Some(vec![]);
    f.update(text, false);
    let mut v = f.blocks.unwrap_or_default();
    v.retain(|c| !c.text.trim().is_empty());
    v.iter_mut().for_each(|c| c.text.truncate(c.text.trim_end().len()));
    v
}

pub struct Formatter {
    mode: Mode,
    room: Room,
    w: usize,
    /// there are pictures, or places for them
    pub pictures: bool,
    /// what is known of the files that a call may change
    pub files: Arc<Files>,
    /// the file that was asked for, if the text is the answer to that
    pub path: Option<String>,
    pub rows: Vec<Row>,
    /// the text up to here is done: that many rows, and this block goes on
    done: usize,
    kept: usize,
    block: Block,
    seen: usize,
    growing: bool,
    /// the text was cut out of the middle: a block that has no start begins here
    inside: Option<usize>,
    /// links to pictures stay links
    no_pictures: bool,
    /// the last ``` in the text
    last_fence: usize,
    /// the language of the last block, now and where the text is done
    lang: [Option<Named>; 2],
    /// collects the code, for `code_blocks`
    blocks: Option<Vec<Code>>,
    /// places of the lines that were coloured as code
    #[cfg(test)]
    code_at: Vec<(usize, bool)>,
}

impl Formatter {
    pub fn new(mode: Mode, room: Room) -> Self {
        Formatter {
            mode,
            room,
            w: room.w.max(1),
            pictures: false,
            files: Arc::default(),
            path: None,
            rows: vec![],
            done: 0,
            kept: 0,
            block: Block::Text,
            seen: 0,
            growing: false,
            inside: None,
            no_pictures: false,
            last_fence: 0,
            lang: [None; 2],
            blocks: None,
            #[cfg(test)]
            code_at: vec![],
        }
    }

    /// `growing`: more text can follow.
    pub fn update(&mut self, text: &str, growing: bool) {
        // with the end in sight some things look different, so all of it is done once more
        if text.len() < self.seen || matches!(self.mode, Mode::Call | Mode::Json) || self.growing && !growing {
            *self = Formatter {
                blocks: self.blocks.take().map(|_| vec![]),
                files: self.files.clone(),
                path: self.path.take(),
                ..Formatter::new(self.mode, self.room)
            };
        }
        if self.seen == 0 && !growing && matches!(self.mode, Mode::Markdown | Mode::Plain) {
            self.inside = starts_inside(text);
        }
        self.growing = growing;
        self.last_fence = text.rfind("```").or(text.rfind("~~~")).unwrap_or(0);
        self.seen = text.len();
        self.rows.truncate(self.kept);
        self.lang[0] = self.lang[1];
        match self.mode {
            Mode::Call if text.len() <= LONG_CALL => self.rows = named(call(text, self.room, &self.files, self.blocks.as_mut()), "call"),
            Mode::Json if text.len() <= LONG_CALL => {
                self.rows = named(values(text, self.room), "fields");
                if let Some(v) = &mut self.blocks {
                    v.push(Code { a: 0, b: text.len(), text: text.to_string() });
                }
            }
            Mode::Code(l) => self.lines(text, growing, code::find(l)),
            _ => self.lines(text, growing, None),
        }
    }

    fn lines(&mut self, text: &str, growing: bool, lang: Option<&'static Lang>) {
        let mut block = self.block.clone();
        if let (Mode::Code(_), Block::Text) = (self.mode, &block) {
            block = Block::Fence { mark: '\0', len: 0, indent: 0, lang, name: Name::said(lang), open: Open::No, lines: 0 };
        }
        // once something is not final, nothing after it is
        let mut firm = true;
        let mut at = self.done;
        while at < text.len() {
            let end = text[at..].find('\n').map(|i| at + i);
            let to = end.unwrap_or(text.len());
            let mut next = end.map_or(to, |e| e + 1);
            firm &= end.is_some();
            let line = &text[at..to];
            let first = self.rows.len();
            let marks = matches!(self.mode, Mode::Markdown | Mode::Plain);
            if marks {
                firm &= self.turn(text, at, to, &mut block);
            }
            let mut why = block.why(self.mode);
            if let Some(key) = line.strip_prefix(MARK) {
                if self.mode == Mode::Raw {
                    self.rows.push(Row { at, pieces: vec![Piece::own(at, to, "[image]", Style::new())], ..Row::default() });
                } else {
                    self.picture(key, at, to);
                }
            } else if matches!(self.mode, Mode::Raw | Mode::Call | Mode::Json) {
                self.rows.extend(plain(text, at, to, self.w));
            } else if self.mode == Mode::Markdown
                && matches!(block, Block::Text)
                && line.contains('|')
                && table_starts(text, at, to, next, |_| 0) != Some(false)
            {
                if table_starts(text, at, to, next, |_| 0).is_none() && growing {
                    // the line below will tell
                    firm = false;
                    self.rows.extend(text_line(text, at, to, self.w, true));
                } else if table_starts(text, at, to, next, |_| 0) == Some(true) {
                    let (rows, after) = table(text, at, self.w, |_| 0);
                    why = Why::code("table", Name::default());
                    self.rows.extend(rows);
                    next = after;
                    // more rows can follow, and make the columns wider
                    firm &= after < text.len();
                } else {
                    self.rows.extend(text_line(text, at, to, self.w, false));
                }
            } else if matches!(block, Block::Listing { file: File::Markdown, fence: None, .. })
                && line.contains('|')
                && table_starts(text, at, to, next, listed) == Some(true)
            {
                let (rows, after) = table(text, at, self.w, listed);
                why = Why::code("table", Name::default());
                self.rows.extend(rows);
                next = after;
                firm &= after < text.len();
            } else {
                let text_before = matches!(block, Block::Text);
                self.line(text, at, to, &mut block, growing && end.is_none());
                // the line that begins a block
                if text_before && !matches!(block, Block::Text) {
                    why = block.why(self.mode);
                }
            }
            for r in self.rows[first..].iter_mut() {
                r.why = if r.pic.is_some() { Why::code("picture", Name::default()) } else { why };
            }
            at = next;
            if firm {
                self.done = at;
                self.kept = self.rows.len();
                self.block = block.clone();
                self.lang[1] = self.lang[0];
            }
        }
    }

    /// The language of a block, by a path or by its looks. If neither tells, it is that of the file
    /// or of the block before.
    fn name_block(&mut self, path: Option<Named>, looks: impl FnOnce() -> Option<Named>) -> (Option<Named>, Name) {
        let (n, name) = Name::of(path, looks);
        if n.is_some_and(|n| n.1 == "?") {
            return match self.path.as_deref().and_then(code::named_path).or(self.lang[0]) {
                Some(l) => (Some(l), Name { lang: l.1, by: By::Looks }),
                None => (n, name),
            };
        }
        self.lang[0] = n.or(self.lang[0]);
        (n, name)
    }

    /// Before a line: does code without marks begin or end here? False if what follows can still
    /// change the answer.
    fn turn(&mut self, text: &str, a: usize, b: usize, block: &mut Block) -> bool {
        let s = &text[a..b];
        let blank = |l: Option<&str>| l.is_none_or(|l| l.trim().is_empty());
        let before = text[..a].strip_suffix('\n').map(|t| t.rsplit('\n').next().unwrap());
        if self.inside == Some(a) {
            let end = fences(&text[a..]).next().map_or(text.len(), |f| a + f.0);
            let (named, name) = self.name_block(before_path(text, a), || guess::lang(&text[a..end]));
            self.say_lang("┌─", named, a, a);
            let lang = named.map(|n| n.0);
            *block = Block::Fence { mark: '`', len: 3, indent: 0, lang, name, open: lang.map_or(Open::No, |l| l.opening(&text[a..end])), lines: 0 };
            return true;
        }
        let below = text[b..].strip_prefix('\n').and_then(|t| t.split('\n').next());
        match block {
            Block::Diff { left, .. } => {
                let inside = *left != (0, 0) && (s.is_empty() || s.starts_with([' ', '+', '-', '\\']));
                if inside || s.starts_with("\\ ") || diff_at(text, a) || *left == (0, 0) && DIFF_HEADS.iter().any(|h| s.starts_with(h)) {
                    return true;
                }
                *block = Block::Text;
            }
            Block::Message(..) => {
                if message(s).is_some() {
                    return true;
                }
                *block = Block::Text;
            }
            Block::Listing { hits: true, open, .. } => {
                *open = Open::No;
                if s.trim().is_empty() || hit(s).is_some() || is_left_out(s) && after_gap(text, b) {
                    return true;
                }
                *block = Block::Text;
            }
            Block::Listing { .. } => {
                if numbered(s).is_some() || is_left_out(s) && after_gap(text, b) {
                    return true;
                }
                *block = Block::Text;
            }
            _ => {}
        }
        if matches!(block, Block::Text | Block::Loose { .. }) && diff_at(text, a) {
            self.rows.push(Row { at: a, pieces: vec![Piece::own(a, a, "── diff", DIM)], ..Row::default() });
            *block = Block::Diff { left: (0, 0), words: false };
            return true;
        }
        if matches!(block, Block::Text | Block::Loose { .. })
            && let Some(p) = place(s)
            && below.is_some_and(|l| matches!(message(l), Some((_, Shown::Code | Shown::Marks))))
        {
            let named = code::named_path(p);
            *block = Block::Message(named.map(|n| n.0), named.map_or(Name::default(), |n| Name { lang: n.1, by: By::Path }));
            return true;
        }
        if self.mode == Mode::Plain
            && matches!(block, Block::Text | Block::Loose { .. })
            && let Some(file) = below.and_then(|l| found_in(s, l, &text[b + 1 + l.len()..]))
        {
            let name = match file {
                File::Code(l) => l.map_or(Name::default(), |l| Name { lang: l.name(), by: By::Path }),
                File::Markdown => Name { lang: "markdown", by: By::Path },
            };
            *block = Block::Listing { file, name, open: Open::No, fence: None, hits: true };
            return true;
        }
        if matches!(block, Block::Text)
            && let Some((file, name)) = self.listing(text, a, b)
        {
            let open = match file {
                File::Markdown => {
                    self.rows.push(Row { at: a, pieces: vec![Piece::own(a, a, "── markdown", DIM)], ..Row::default() });
                    Open::No
                }
                File::Code(l) => {
                    let all = &text[a..a + code::floor(&text[a..], 20_000)];
                    l.map_or(Open::No, |l| l.opening(&all.lines().map(|l| &l[numbered(l).map_or(0, |n| n.0)..]).collect::<Vec<_>>().join("\n")))
                }
            };
            *block = Block::Listing { file, name, open, fence: None, hits: false };
            return true;
        }
        // a block without the name of a language: some of its lines have to be there to tell
        if matches!(block, Block::Text) && self.growing && s.trim().len() > 2 && ['`', '~'].iter().any(|c| s.trim().trim_matches(*c).is_empty()) {
            let body = text[b..].strip_prefix('\n').unwrap_or("");
            return body.matches('\n').count() > 8 || fences(body).next().is_some();
        }
        match block {
            Block::Loose { lang, open, .. } => {
                let t = s.trim_start();
                let looks = guess::line(&s[guess::number(s).0..]);
                let hash = t.starts_with('#') && t.trim_start_matches('#').starts_with(' ') && looks == Looks::Unclear;
                // `# words` is a heading if it stands alone
                let heading = hash
                    && (!lang.is_some_and(|l| l.hash_comments())
                        || blank(before) && blank(text[b..].strip_prefix('\n').map(|t| t.split('\n').next().unwrap())));
                // words in the middle of code: a text over several lines
                let within = s.starts_with("  ") && !blank(before);
                if *open == Open::No && (looks == Looks::Prose && !within || heading) {
                    *block = Block::Text;
                }
                true
            }
            // the last words after a block that was never closed, as in "code, cut off\n\nExplain this."
            Block::Fence { len, .. } if *len > 0 && !self.growing && self.last_fence < a && blank(before) && guess::line(s) == Looks::Prose => {
                let rest = || text[a..].lines().filter(|l| !l.trim().is_empty());
                if rest().take(5).count() < 5 && rest().all(|l| guess::line(l) == Looks::Prose) {
                    self.rows.push(Row { at: a, pieces: vec![Piece::own(a, a, "└─ (not closed)", DIM)], ..Row::default() });
                    *block = Block::Text;
                }
                true
            }
            Block::Text => {
                let begins = guess::begins(&text[a..], self.growing);
                if begins.unwrap_or(false) || begins.is_none() && !self.growing && guess::line(s) == Looks::SureCode {
                    let rest = &text[a..a + code::floor(&text[a..], 6000)];
                    let path = &s[..guess::number(s).0];
                    let by_path = code::named_path(path.split(':').next().unwrap_or(""));
                    let (named, name) = self.name_block(by_path.or_else(|| before_path(text, a)), || guess::lang(rest));
                    self.say_lang("──", named, a, a);
                    let lang = named.map(|n| n.0);
                    *block = Block::Loose { lang, name, open: Open::No };
                }
                // the language gets clearer with some more lines
                !self.growing
                    || begins == Some(false) && !(s.starts_with("--- ") && below.is_none_or(|l| "+++ ".starts_with(l)))
                    || begins == Some(true) && text[a..].matches('\n').count() > 8
            }
            _ => true,
        }
    }

    /// Does a file with numbered lines begin here, and which kind is it?
    fn listing(&mut self, text: &str, a: usize, b: usize) -> Option<(File, Name)> {
        let (len, n) = numbered(&text[a..b])?;
        // one number alone can be anything, unless it is all there is
        let below = text[b..].strip_prefix('\n').and_then(|t| t.lines().next());
        // right below the name of a file it is clear
        let head =
            text[..a].lines().next_back().map(str::trim).is_some_and(|l| !l.contains(' ') && (is_markdown(bare(l)) || code::find_path(bare(l)).is_some()));
        match below {
            Some(l) if head && (numbered(l).is_some() || l.trim().is_empty() || is_left_out(l)) => {}
            // a search in this file, or the file itself
            Some(l) => {
                let m = numbered(l)?.1;
                let all = || text[a..a + code::floor(&text[a..], 2000)].lines().map_while(|l| Some(&l[numbered(l)?.0..])).collect::<Vec<_>>().join("\n");
                // with jumps it can be words about the file
                (m == n + 1 || m > n && guess::share(&all()).is_some_and(|s| s > 0.5)).then_some(())?
            }
            None if head => {}
            None => (!self.growing && self.path.is_some()).then_some(())?,
        }
        // the text itself knows best
        let above: Vec<&str> = text[..a].lines().rev().filter(|l| !l.trim().is_empty() && l.len() < 500).take(2).collect();
        let words = above.iter().flat_map(|l| l.split_whitespace().rev()).map(bare);
        let file = words.chain(self.path.as_deref()).find_map(|p| match is_markdown(p) {
            true => Some((File::Markdown, "")),
            false => code::named_path(p).map(|n| (File::Code(Some(n.0)), n.1)),
        });
        // lines around a hit: nothing but `grep` writes them like this
        let around = text[a..a + len].ends_with('-') || below.is_some_and(|l| numbered(l).is_some_and(|n| l[..n.0].ends_with('-')));
        let by = if file.is_some() { By::Path } else { By::Looks };
        let file = match file {
            None if around => {
                let all = &text[a..a + code::floor(&text[a..], 6000)];
                let all: Vec<&str> = all.lines().map_while(|l| Some(&l[numbered(l)?.0..])).collect();
                guess::lang(&all.join("\n")).map_or((File::Code(None), ""), |n| (File::Code(Some(n.0)), n.1))
            }
            None => {
                // once for lines that belong together
                if text[..a].lines().next_back().is_some_and(|l| numbered(l).is_some()) {
                    return None;
                }
                let words = above.iter().flat_map(|l| l.split_whitespace().rev()).map(bare);
                let is_text = words.chain(self.path.as_deref()).any(|p| [".txt", ".log", ".csv", ".out"].iter().any(|e| p.ends_with(e)));
                let all = &text[a..a + code::floor(&text[a..], 6000)];
                let all: Vec<&str> = all.lines().map_while(|l| Some(&l[numbered(l)?.0..])).collect();
                let all = all.join("\n");
                match is_text {
                    true => (File::Code(None), ""),
                    // the looks have to do, and some lines
                    false if !self.growing && all.lines().take(3).count() > 2 && guess::share(&all).is_some_and(|s| s > 0.5) => {
                        let n = guess::lang(&all).filter(|n| n.1 != "?")?;
                        (File::Code(Some(n.0)), n.1)
                    }
                    false => return None,
                }
            }
            f => f?,
        };
        if let (File::Code(Some(l)), name) = file {
            self.say_lang("──", Some((l, name)), a, a);
        }
        let name = match file {
            (File::Markdown, _) => Name { lang: "markdown", by },
            (File::Code(Some(_)), lang) => Name { lang, by },
            _ => Name::default(),
        };
        Some((file.0, name))
    }

    /// A line of a diff without marks around it.
    fn changed(&mut self, text: &str, a: usize, b: usize, block: &mut Block) {
        let Block::Diff { left, words } = block else { return };
        let s = &text[a..b];
        if *left == (0, 0) {
            if let Some(n) = hunk(s) {
                *left = n;
            } else if let Some(p) = s.strip_prefix("+++ ").or(s.strip_prefix("diff ").and_then(|p| p.rsplit(' ').next())) {
                *words = is_markdown(p.split('\t').next().unwrap_or(p));
            }
        } else {
            let (old, new) = match s.as_bytes().first() {
                Some(b'-') => (1, 0),
                Some(b'+') => (0, 1),
                Some(b'\\') => (0, 0),
                _ => (1, 1),
            };
            *left = (left.0.saturating_sub(old), left.1.saturating_sub(new));
        }
        let room = self.room;
        self.room.wrap |= *words;
        self.code(text, a, a, b, code::find("diff"), &mut Open::No, &[]);
        self.room = room;
    }

    /// A line of a file with numbers.
    fn listed(&mut self, text: &str, a: usize, b: usize, block: &mut Block) {
        let Block::Listing { file, open, fence, hits, .. } = block else { return };
        let s = &text[a..b];
        let n = match hits {
            true => hit(s),
            false => numbered(s).map(|n| n.0),
        };
        let Some(n) = n else {
            // the name of the file, or nothing between two lines
            let st = if *hits { Style::new().fg(Color::Blue).bold() } else { DIM };
            return self.rows.extend(flow(text, vec![Piece::src(a, b, st)], &[], &[], self.w, true, a));
        };
        let md = match file {
            File::Code(l) => {
                let front = [Piece::own(a, a + n, s[..n].replace('\t', " "), number_style(s))];
                return self.code(text, a, a + n, b, *l, open, &front);
            }
            File::Markdown => a + n + s[n..].starts_with(' ') as usize,
        };
        let front = Piece::own(a, md, number_of(&text[a..md]), number_style(s));
        let t = text[md..b].trim();
        let mark = t.chars().next().filter(|c| "`~".contains(*c)).unwrap_or(' ');
        let len = t.chars().take_while(|c| *c == mark).count();
        let edge = |s: String| Row { at: a, pieces: vec![front.clone(), Piece::own(md, b, s, DIM)], ..Row::default() };
        match fence {
            Some((m, l, _)) if *m == mark && len >= *l && t.len() == len => {
                self.rows.push(edge("└─".into()));
                *fence = None;
            }
            Some((_, _, lang)) => {
                let lang = *lang;
                self.code(text, a, md, b, lang, open, &[front, Piece::own(md, md, "│ ", DIM)]);
            }
            None if len >= 3 && mark != ' ' && !t[len..].contains('`') => {
                let name = t[len..].trim();
                self.rows.push(edge(format!("┌─ {name}")));
                *open = Open::No;
                *fence = Some((mark, len, code::find(name)));
            }
            None => {
                let w = self.w.saturating_sub(front.text("").width());
                if w < 20 {
                    return self.rows.extend(plain(text, a, b, self.w));
                }
                let rest = Piece::own(a, a, " ".repeat(self.w - w), DIM);
                for (i, mut r) in text_line(text, md, b, w, false).into_iter().enumerate() {
                    if i == 0 {
                        r.at = a;
                    }
                    let mut p = if i == 0 { front.clone() } else { rest.clone() };
                    if i > 0 {
                        (p.a, p.b) = (r.at, r.at);
                    }
                    r.pieces.insert(0, p);
                    self.rows.push(r);
                }
            }
        }
    }

    /// The head of a piece of code, with the language that was found by the looks of it.
    fn say_lang(&mut self, line: &str, l: Option<Named>, a: usize, b: usize) {
        let s = match l {
            Some((_, "?")) => format!("{line} code, language not clear"),
            Some((_, n)) => format!("{line} {n} (detected)"),
            None => line.to_string(),
        };
        let s: String = s.chars().take(self.w).collect();
        self.rows.push(Row { at: a, pieces: vec![Piece::own(a, b, s, DIM)], ..Row::default() });
    }

    /// A line of code. `front` goes before it.
    #[allow(clippy::too_many_arguments)]
    fn code(&mut self, text: &str, a: usize, from: usize, b: usize, lang: Option<&'static Lang>, open: &mut Open, front: &[Piece]) {
        let s = &text[from..b];
        if let Some(v) = &mut self.blocks {
            match v.last_mut() {
                Some(c) if c.b + 1 == a => {
                    c.text.push('\n');
                    c.text.push_str(s);
                    c.b = b;
                }
                _ => v.push(Code { a, b, text: s.to_string() }),
            }
        }
        let rest = &text[b..];
        let rest = &rest[..code::floor(rest, 20_000)];
        let rest = &rest[..rest.find("\n```").unwrap_or(rest.len())];
        #[cfg(test)]
        self.code_at.push((a, lang.is_some()));
        let mut p: Vec<Piece> = match lang.filter(|_| s.len() < LONG_LINE) {
            Some(l) => {
                let v = code::colour(l, s, open, (!self.growing).then_some(rest));
                v.into_iter().map(|x| Piece::src(from + x.0, from + x.1, x.2)).collect()
            }
            None => vec![Piece::src(from, b, Style::new())],
        };
        tabs(text, &mut p);
        self.rows.extend(code_rows(text, p, front, self.room, a));
    }

    fn line(&mut self, text: &str, a: usize, b: usize, block: &mut Block, open_end: bool) {
        let s = &text[a..b];
        let t = s.trim();
        let lead = s.len() - s.trim_start().len();
        match block {
            Block::Fence { mark, len, indent, lang, open, lines, .. } => {
                let ticks = t.chars().take_while(|c| *c == *mark).count();
                if *len > 0 && ticks >= *len {
                    let name = t[ticks..].trim();
                    if name.is_empty() || !is_name(name) {
                        self.rows.push(Row { at: a, pieces: vec![Piece::own(a, b, ending(*lines, name, self.w), DIM)], ..Row::default() });
                        *block = Block::Text;
                        return;
                    }
                    // a new block, so the end of this one is missing. Markdown may hold blocks
                    if ticks == *len && !name.contains('`') {
                        *block = Block::Text;
                        return self.line(text, a, b, block, open_end);
                    }
                }
                let from = a + lead.min(*indent);
                // the mark that ends the block, behind the last line of code
                if *len > 0 && !open_end && t.len() > *len && t.ends_with("```") && *mark == '`' && t.matches("```").count() == 1 {
                    let end = a + s.trim_end().len() - 3;
                    self.code(text, a, from, end.max(from), *lang, open, &[Piece::own(a, a, "│ ", DIM)]);
                    self.rows.push(Row { at: end.max(a), pieces: vec![Piece::own(end, b, ending(*lines + 1, "", self.w), DIM)], ..Row::default() });
                    *block = Block::Text;
                    return;
                }
                *lines += 1;
                let bar: &[Piece] = if *len > 0 { &[Piece::own(a, a, "│ ", DIM)] } else { &[] };
                // a letter or a report in a block: nobody wants to scroll sideways to read it
                let wrap = self.room.wrap;
                self.room.wrap |= lang.is_none() && is_sentence(s);
                self.code(text, a, from, b, *lang, open, bar);
                self.room.wrap = wrap;
            }
            Block::Loose { lang, open, .. } => {
                let ticks = t.bytes().take_while(|c| *c == b'`').count();
                if ticks >= 3 {
                    let after = &text[b..];
                    let after = &after[..fences(after).next().map_or(after.len(), |f| f.0)];
                    if ticks == t.len() && guess::share(after).is_none_or(|c| c < 0.5) && !self.growing {
                        // the end of a block whose start is missing
                        self.rows.push(Row { at: a, pieces: vec![Piece::own(a, b, "└─", DIM)], ..Row::default() });
                        *block = Block::Text;
                        return;
                    }
                    *block = Block::Text;
                    return self.line(text, a, b, block, open_end);
                }
                let (n, by_path) = guess::number(s);
                let front: &[Piece] = if n > 0 { &[Piece::own(a, a + n, s[..n].replace('\t', " "), number_style(s))] } else { &[] };
                self.code(text, a, a + n, b, by_path.or(*lang), open, front);
            }
            Block::Listing { .. } => self.listed(text, a, b, block),
            Block::Message(lang, _) => {
                let (n, kind) = message(s).unwrap_or((0, Shown::Words));
                let has = |c| s[n..].contains(c);
                let st = match kind {
                    Shown::Code => {
                        let front = match s[..n].trim_end().chars().next_back() {
                            Some('+') => Style::new().fg(Color::Green),
                            Some('-') => Style::new().fg(Color::Red),
                            _ => DIM,
                        };
                        return self.code(text, a, a + n, b, *lang, &mut Open::No, &[Piece::own(a, a + n, &s[..n], front)]);
                    }
                    Shown::Marks if has('^') => Style::new().fg(Color::Red),
                    Shown::Marks if has('+') => Style::new().fg(Color::Green),
                    Shown::Marks => Style::new().fg(Color::Blue),
                    Shown::Words => DIM,
                };
                let mut p = vec![Piece::src(a + n, b, st)];
                tabs(text, &mut p);
                self.rows.extend(match kind {
                    Shown::Words => flow(text, p, &[], &[], self.w, true, a),
                    _ => code_rows(text, p, &[Piece::own(a, a + n, &s[..n], DIM)], self.room, a),
                });
            }
            Block::Diff { .. } => self.changed(text, a, b, block),
            Block::Math(close) => {
                let (inner, ends) = match s.find(close.as_str()) {
                    Some(i) => (a + i, true),
                    None => (b, false),
                };
                self.math(text, a, inner, b);
                if ends {
                    *block = Block::Text;
                }
            }
            Block::Text => {
                let mark = t.chars().next().unwrap_or(' ');
                let len = t.chars().take_while(|c| *c == mark).count();
                if (mark == '`' || mark == '~') && len >= 3 && !(mark == '`' && t[len..].contains('`')) {
                    let name = t[len..].trim();
                    let short: String = format!("┌─ {name}").chars().take(self.w).collect();
                    let head = Row { at: a, pieces: vec![Piece::own(a, b, short, DIM)], ..Row::default() };
                    if !name.is_empty() {
                        self.rows.push(head);
                    }
                    *block = match name.to_ascii_lowercase().as_str() {
                        "math" => Block::Math(mark.to_string().repeat(len)),
                        n => {
                            let body = &text[(b + 1).min(text.len())..];
                            let body = &body[..code::floor(body, 20_000)];
                            let body = &body[..fences(body).next().map_or(body.len(), |f| f.0)];
                            let (lang, name) = if n.is_empty() {
                                let (named, name) = self.name_block(before_path(text, a), || guess::lang(body));
                                self.say_lang("┌─", named, a, b);
                                (named.map(|n| n.0), name)
                            } else {
                                let l = code::find(n);
                                // its own name if it shares an entry with others
                                let name = code::named(n).map_or(Name::said(l), |n| Name { lang: n.1, by: By::Said });
                                (l, if l.is_some() { name } else { Name::default() })
                            };
                            Block::Fence { mark, len, indent: lead, lang, name, open: lang.map_or(Open::No, |l| l.opening(body)), lines: 0 }
                        }
                    };
                    return;
                }
                // a block that starts behind some words: "Here it is: ```python"
                if !open_end
                    && let Some(n) = s.rfind("```").filter(|&n| n > lead && s.matches("```").count() == 1 && !s.contains("````"))
                    && (s[n + 3..].trim().is_empty() || is_name(s[n + 3..].trim()))
                {
                    self.rows.extend(if self.mode == Mode::Plain { plain(text, a, a + n, self.w) } else { text_line(text, a, a + n, self.w, false) });
                    return self.line(text, a + n, b, block, open_end);
                }
                if self.mode == Mode::Plain {
                    return self.rows.extend(plain(text, a, b, self.w));
                }
                let env = t.strip_prefix("\\begin{").and_then(|r| r.split_once('}')).map(|r| r.0);
                let math = match t {
                    _ if t.starts_with("$$") => Some((2, "$$".to_string())),
                    _ if t.starts_with("\\[") => Some((2, "\\]".to_string())),
                    _ => env.map(|e| (0, format!("\\end{{{e}}}"))),
                };
                if let Some((skip, close)) = math {
                    let from = a + lead + skip;
                    match text[from..b].find(&close) {
                        // more behind it: a line of text with math in it
                        Some(i) if !text[from + i + close.len()..b].trim_matches(['.', ',', ' ']).is_empty() => {
                            self.rows.extend(text_line(text, a, b, self.w, open_end))
                        }
                        Some(i) => self.math(text, from, from + i, b),
                        None => {
                            self.math(text, from, b, b);
                            *block = Block::Math(close);
                        }
                    }
                    return;
                }
                let links = if open_end { vec![] } else { links(s) };
                if links.iter().any(|l| l.starts_with("data:")) {
                    // nobody wants to read that
                    self.rows.push(Row { at: a, pieces: vec![Piece::own(a, b, "[image]", DIM)], ..Row::default() });
                } else {
                    self.rows.extend(text_line(text, a, b, self.w, open_end));
                }
                for l in links {
                    let from = self.rows.last().map_or(a, |r| r.at);
                    self.picture(l, from, b);
                }
            }
        }
    }

    /// The rows of a picture, spread over the bytes `a..b` so that it scrolls in row by row.
    fn picture(&mut self, key: &str, a: usize, b: usize) {
        if self.no_pictures {
            return;
        }
        self.pictures = true;
        let mut say = |s: String| {
            let p = vec![Piece::own(a, a, format!("▣ {s}"), DIM)];
            self.rows.extend(flow("", p, &[], &[], self.w, true, a));
        };
        let p = match pics::get(key) {
            State::Loading => return say("loading the picture…".into()),
            State::Failed(e) => return say(format!("picture: {e}")),
            State::Asks => {
                let host = key.split('/').nth(2).unwrap_or("the web");
                return say(format!("picture on {}, i loads pictures from the web", crate::logs::sanitize(host)));
            }
            State::Ready(p) => p,
        };
        say(format!("{} × {}", p.size.0, p.size.1));
        let (cols, rows) = fit(p.size, self.room);
        for row in 0..rows {
            let at = a + (b - a) * row as usize / rows as usize;
            self.rows.push(Row { at, pieces: vec![], pic: Some(Strip { pic: p.clone(), row, cols, rows }), ..Row::default() });
        }
    }

    /// One line of a formula; `b..end` is what closes it.
    fn math(&mut self, text: &str, a: usize, b: usize, end: usize) {
        let s = latex::to_unicode(text[a..b].trim());
        if s.is_empty() {
            return;
        }
        let p = vec![Piece::own(a, end, s, MATH)];
        let pad = [Piece::own(a, a, "    ", Style::new())];
        self.rows.extend(flow(text, p, &pad, &pad, self.w, true, a));
    }
}

fn named(mut v: Vec<Row>, what: &'static str) -> Vec<Row> {
    v.iter_mut().filter(|r| r.why.what.is_empty()).for_each(|r| r.why.what = what);
    v
}

/// The last row of a block of code.
fn ending(lines: usize, name: &str, w: usize) -> String {
    let n = match lines {
        0 => String::new(),
        1 => "1 line".into(),
        n => format!("{n} lines"),
    };
    format!("└─ {n} {name}").trim_end().chars().take(w).collect()
}

/// The lines with ``` marks: (place, name).
pub fn fences(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut at = 0;
    text.split('\n').filter_map(move |l| {
        let from = at;
        at += l.len() + 1;
        let t = l.trim();
        let name = t.strip_prefix("```").or(t.strip_prefix("~~~"))?.trim_start_matches(['`', '~']).trim();
        (!name.contains('`')).then_some((from, name))
    })
}

/// Is this line made of words, and not a column of a table, a drawing or a command?
fn is_sentence(s: &str) -> bool {
    let t = s.trim();
    if ["// ", " = ", "/*"].iter().any(|m| t.contains(m)) || guess::line(s) == Looks::SureCode {
        return false;
    }
    let all = t.split(' ').count();
    let words =
        t.split(' ').filter(|w| bare(w).trim_end_matches(['.', ';', '!', '?']).chars().all(|c| c.is_alphabetic() || "-'’/".contains(c)) && w.len() > 1).count();
    all >= 8 && words * 3 >= all * 2 && !t.contains("   ") && !t.starts_with(['|', '$', '>', '│', '+'])
}

/// Can this be the name of a language behind a mark?
fn is_name(s: &str) -> bool {
    let first = s.split([' ', '{', ',']).next().unwrap_or("");
    !first.is_empty()
        && first.len() < 60
        && first.chars().any(char::is_alphanumeric)
        && !first.ends_with(['.', ':', '!', '?'])
        && (!s.contains(' ') || s.contains(['=', '{']) || code::is_known(first))
}

/// A text that was cut out of the middle can start within a block. Then its first mark is the end
/// of that block, and all the others would be taken for their opposite too. Returns the place
/// where the code begins.
fn starts_inside(text: &str) -> Option<usize> {
    // the marks in a diff belong to the file
    let mut at = 0;
    for l in text.split_inclusive('\n') {
        if diff_at(text, at) {
            break;
        }
        at += l.len();
    }
    let text = &text[..at];
    let mut f = fences(text);
    let (first, name) = f.next()?;
    if !name.is_empty() {
        return None;
    }
    let next = f.next();
    // words that a program put before the snippet
    let mut from = 0;
    for l in text[..first].split_inclusive('\n') {
        if !matches!(guess::line(l), Looks::Prose | Looks::Empty) {
            break;
        }
        from += l.len();
    }
    if from >= first {
        return None;
    }
    let after = text[first..].find('\n').map_or(text.len(), |n| first + n + 1);
    let after = &text[after..next.map_or(text.len(), |n| n.0.max(after))];
    let (a, b) = (guess::share(&text[from..first]), guess::share(after));
    let (before, behind) = (a.unwrap_or(0.0), b.unwrap_or(0.0));
    let cut = match next {
        // a block starts there, so the one before had to end
        Some((_, n)) if !n.is_empty() => behind < 0.5 || before > behind,
        _ => before >= 0.5 && behind < 0.5,
    };
    cut.then_some(from)
}

/// A word without the marks around it.
fn bare(w: &str) -> &str {
    let w = w.trim_matches(['`', '*', ':', '(', ')', '"', '\'', ',', '[', ']', '=', '§', '¶']);
    // oh-my-pi writes [path#A1B2], with a name for this version of the file
    w.rsplit_once('#').filter(|(p, t)| p.contains('.') && (2..=8).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_alphanumeric())).map_or(w, |x| x.0)
}

/// Lines were left out of a listing here.
fn is_left_out(s: &str) -> bool {
    ["...", "…", "⋮", "⋯", "--"].contains(&s.trim())
}

/// How the number of a line looks: in colour if the line came or went.
fn number_style(s: &str) -> Style {
    match guess::sign(s) {
        Some('+') => Style::new().fg(Color::Green),
        Some(_) => Style::new().fg(Color::Red),
        None => DIM,
    }
}

fn is_markdown(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [".md", ".mdx", ".markdown"].iter().any(|e| p.len() > e.len() && p.ends_with(e))
}

/// Lines of a diff before its first part.
const DIFF_HEADS: &[&str] = &[
    "index ",
    "--- ",
    "+++ ",
    "new file mode ",
    "deleted file mode ",
    "old mode ",
    "new mode ",
    "similarity index ",
    "dissimilarity index ",
    "rename from ",
    "rename to ",
    "copy from ",
    "copy to ",
    "Binary files ",
    "GIT binary patch",
    "=====",
];

/// How many old and new lines follow: `@@ -1,7 +1,9 @@`.
fn hunk(s: &str) -> Option<(usize, usize)> {
    let (old, new) = s.strip_prefix("@@ -")?.split_once(" @@")?.0.split_once(" +")?;
    let n = |s: &str| {
        let (a, b) = s.split_once(',').unwrap_or((s, "1"));
        a.parse::<usize>().ok().and(b.parse().ok())
    };
    Some((n(old)?, n(new)?))
}

/// Does a diff begin or go on with the line at `a`?
fn diff_at(text: &str, a: usize) -> bool {
    let t = &text[a..];
    if !t.starts_with(['d', '-', '@', 'I']) {
        return false;
    }
    let mut l = t.split('\n');
    let s = l.next().unwrap_or("");
    let next = l.next().unwrap_or("");
    s.starts_with("diff --git ")
        || hunk(s).is_some()
        || s.starts_with("--- ") && next.starts_with("+++ ")
        || s.starts_with("Index: ") && next.starts_with("=====")
}

/// The number before a line, and how long it is with its mark: `12:`, `12|`, and `12-` as `grep`
/// has it around a hit.
fn numbered(s: &str) -> Option<(usize, usize)> {
    if let Some(n) = guess::count(s) {
        return Some((guess::number(s).0, n));
    }
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    ((1..=7).contains(&n) && s[n..].starts_with('-')).then(|| Some((n + 1, s[..n].parse().ok()?)))?
}

/// What is before a line that a search found: `  Line 12: ` or `12:`.
fn hit(s: &str) -> Option<usize> {
    let t = s.trim_start();
    let Some(r) = t.strip_prefix("Line ") else { return numbered(s).filter(|_| t.len() + 1 >= s.len()).map(|n| n.0) };
    let n = r.bytes().take_while(u8::is_ascii_digit).count();
    let end = s.len() - r.len() + n + 1;
    (n > 0 && r[n..].starts_with(':')).then(|| end + s[end..].starts_with(' ') as usize)
}

#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Code,
    /// what stands below the code, and points at it
    Marks,
    Words,
}

/// A line in the message of a compiler: what is before the code in it, and what it is.
fn message(s: &str) -> Option<(usize, Shown)> {
    let t = s.trim_start();
    let lead = s.len() - t.len();
    let n = t.bytes().take_while(u8::is_ascii_digit).count();
    let mut r = &t[n..];
    if n > 0 {
        // `12 |`, and `12 -` and `12 +` of a proposal
        let change = [" - ", " + "].iter().any(|m| r.starts_with(m)) || r == " -" || r == " +";
        if change || r.starts_with(" ~ ") {
            return Some(((lead + n + 3).min(s.len()), Shown::Code));
        }
        r = r.trim_start();
    }
    if let Some(mut c) = r.strip_prefix('|') {
        // the bar of a place over several lines
        while let Some(t) = c.trim_start().strip_prefix('|').filter(|t| t.is_empty() || t.starts_with([' ', '_'])) {
            c = t;
        }
        return Some((s.len() - c.len(), if n > 0 { Shown::Code } else { Shown::Marks }));
    }
    let words = ["= ", "--> ", "::: ", "help: ", "note: "].iter().any(|m| t.starts_with(m)) || t == "..." || t.starts_with("...") && t.ends_with('|');
    (n == 0 && words).then_some((0, Shown::Words))
}

/// The file in `--> src/a.rs:12:5` and `src/a.c:12:5: error: …`.
fn place(s: &str) -> Option<&str> {
    let t = s.trim_start();
    let t = t.strip_prefix("--> ").unwrap_or(t);
    let mut w = t.split(':');
    let (p, a, b) = (w.next()?, w.next()?, w.next()?);
    let number = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    (p.contains('.') && !p.contains(' ') && number(a) && number(b.trim_end())).then_some(p)
}

/// Do lines with numbers go on below the line that ends at `b`?
fn after_gap(text: &str, b: usize) -> bool {
    text[b..].lines().skip(1).find(|l| !l.trim().is_empty()).is_some_and(|l| numbered(l).is_some())
}

/// Is this the name of a file, with the lines below it that a search found there?
fn found_in(s: &str, below: &str, rest: &str) -> Option<File> {
    let p = s.trim_end().trim_end_matches(':');
    let p = if p.contains(' ') { p } else { bare(p) };
    hit(below).filter(|_| p.len() > 2 && !p.contains([' ', '`', '<', '"']) && p.contains(['/', '.']) && hit(s).is_none())?;
    // a whole file is something else
    let next = rest.strip_prefix('\n').and_then(|t| t.split('\n').next()).and_then(numbered);
    if numbered(below).is_some_and(|n| n.1 == 1 || next.is_some_and(|m| m.1 == n.1 + 1)) {
        return None;
    }
    Some(if is_markdown(p) { File::Markdown } else { File::Code(code::find_path(p)) })
}

/// The number before a line of a file, with the space behind it.
fn listed(s: &str) -> usize {
    let n = guess::number(s).0;
    n + s[n..].starts_with(' ') as usize
}

/// How that looks.
fn number_of(s: &str) -> String {
    let s = s.replace('\t', " ");
    if s.ends_with(' ') { s } else { s + " " }
}

/// The language that a file name in the lines before tells, as in "# FILE src/main.rs". A whole
/// sentence may speak of any file.
fn before_path(text: &str, a: usize) -> Option<Named> {
    let l = text[..a].rsplit('\n').filter(|l| !l.trim().is_empty()).take(2);
    let words = l.filter(|l| l.len() < 300 && l.split_whitespace().count() < 7).flat_map(|l| l.split_whitespace().rev());
    words.map(bare).filter(|w| w.len() > 3 && w.contains('.')).find_map(code::named_path)
}

/// Columns and rows for a picture: its own size, or as much of it as there is room for.
fn fit(size: (u32, u32), r: Room) -> (u16, u16) {
    let (cw, ch) = (r.cell.0.max(1) as f64, r.cell.1.max(1) as f64);
    let (w, h) = (size.0 as f64 / cw, size.1 as f64 / ch);
    let s = (r.w.max(1) as f64 / w).min(r.rows.max(1) as f64 / h).min(1.0);
    let whole = |x: f64, most: usize| (x.round() as usize).clamp(1, most.clamp(1, 1000)) as u16;
    (whole(w * s, r.w), whole(h * s, r.rows))
}

/// The pictures that a line of Markdown links to: ![name](address) and <img src="address">.
fn links(s: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut i = 0;
    while let Some(n) = s[i..].find(['!', '<']).map(|n| i + n) {
        i = n + 1;
        let r = &s[n..];
        // in `code` it is only an example
        if !(r.starts_with("![") || r.starts_with("<img ")) || s[..n].matches('`').count() % 2 == 1 {
            continue;
        }
        let url = if r.starts_with('<') {
            r.split_once("src=\"").and_then(|r| r.1.split_once('"')).map(|r| r.0)
        } else {
            // the address may be in <>, and a title may follow
            r.split_once("](").and_then(|(_, u)| match u.strip_prefix('<') {
                Some(u) => u.split_once('>').map(|u| u.0),
                None => u.split_once(')').and_then(|u| u.0.trim().split(" \"").next()),
            })
        };
        out.extend(url.filter(|u| !u.is_empty() && out.len() < 20));
    }
    out
}

fn plain(text: &str, a: usize, b: usize, w: usize) -> Vec<Row> {
    let row = |r: (usize, usize)| Row { at: a + r.0, pieces: vec![Piece::src(a + r.0, a + r.1, Style::new())], ..Row::default() };
    wrap(&text[a..b], w).into_iter().map(row).collect()
}

/// A terminal does not know the width of a tab.
fn tabs(text: &str, p: &mut [Piece]) {
    for p in p.iter_mut() {
        if p.text(text).contains('\t') {
            p.own = Some(p.text(text).replace('\t', "    ").into());
        }
    }
}

/// Each character and its columns. A sign that asks for the picture of a letter makes it wider.
fn columns(l: &str) -> impl Iterator<Item = (usize, char, usize)> {
    l.char_indices().map(|(i, c)| {
        let w = c.width().unwrap_or(0);
        (i, c, if w == 1 && !c.is_ascii() && l[i + c.len_utf8()..].starts_with('\u{fe0f}') { 2 } else { w })
    })
}

/// The rows of one line of text, as byte ranges. Breaks at spaces where that is possible.
fn wrap(l: &str, w: usize) -> Vec<(usize, usize)> {
    let mut out = vec![];
    // start of the row, place after its last space, width up to there, width so far
    let (mut start, mut space, mut at_space, mut width) = (0, 0, 0, 0);
    // the same for the last / in a long path
    let (mut slash, mut at_slash) = (0, 0);
    for (i, c, cw) in columns(l) {
        if width + cw > w {
            if c == ' ' {
                // a space at the edge is the break itself
                out.push((start, i));
                (start, width) = (i + 1, 0);
                continue;
            }
            let (end, before) = match () {
                _ if space > start => (space, at_space),
                _ if slash > start && at_slash * 2 > w => (slash, at_slash),
                _ => (i, width),
            };
            out.push((start, end));
            width -= before;
            at_slash = at_slash.saturating_sub(before);
            start = end;
        }
        width += cw;
        if c == ' ' {
            (space, at_space) = (i + 1, width);
        } else if c == '/' {
            (slash, at_slash) = (i + 1, width);
        }
    }
    out.push((start, l.len()));
    out
}

fn width(text: &str, p: &[Piece]) -> usize {
    p.iter().map(|p| p.text(text).width()).sum()
}

/// The rows of a line of code: one that slides, or several if it is very long.
fn code_rows(text: &str, p: Vec<Piece>, front: &[Piece], r: Room, at: usize) -> Vec<Row> {
    if r.wrap || width(text, &p) > WIDE {
        // a number belongs to the first row only
        let blank = |c: char| if c == '│' { c } else { ' ' };
        let rest: Vec<Piece> = front.iter().map(|p| Piece::own(p.a, p.b, p.text(text).chars().map(blank).collect::<String>(), p.st)).collect();
        return flow(text, p, front, &rest, r.w.max(1), false, at);
    }
    let pieces = front.iter().cloned().chain(p).collect();
    vec![Row { at, pieces, slides: Some(front.len()), ..Row::default() }]
}

/// Puts pieces on rows of width `w`, with something in front of the first row and of the others.
fn flow(text: &str, p: Vec<Piece>, first: &[Piece], rest: &[Piece], w: usize, words: bool, at: usize) -> Vec<Row> {
    // no room for what goes in front: leave it out
    let (first, rest) = if w < width(text, first).max(width(text, rest)) + 4 { (&[][..], &[][..]) } else { (first, rest) };
    let all: String = p.iter().map(|p| p.text(text)).collect();
    let room = w - width(text, first).max(width(text, rest));
    let cuts = if words { wrap(&all, room) } else { hard_wrap(&all, room) };
    let mut out: Vec<Row> = vec![];
    // the piece that is being placed, and where its text starts in `all`
    let (mut n, mut base) = (0, 0);
    for (a, b) in cuts {
        let mut pieces = if out.is_empty() { first.to_vec() } else { rest.to_vec() };
        let fixed = pieces.len();
        while let Some(x) = p.get(n) {
            let len = x.text(text).len();
            let (from, to) = (a.max(base) - base, b.min(base + len).saturating_sub(base));
            if from < to {
                pieces.push(match &x.own {
                    None => Piece::src(x.a + from, x.a + to, x.st),
                    // shares of a replacement: all of them belong to the same bytes
                    Some(s) => Piece::own((x.a + from).min(x.b), if to == len { x.b } else { (x.a + to).min(x.b) }, &s[from..to], x.st),
                });
            }
            if base + len > b {
                break;
            }
            base += len;
            n += 1;
        }
        let start = if out.is_empty() { at } else { pieces.get(fixed).map_or(at, |p| p.a).max(out.last().unwrap().at) };
        pieces[..fixed].iter_mut().for_each(|p| (p.a, p.b) = (start, start));
        out.push(Row { at: start, pieces, ..Row::default() });
    }
    out
}

/// For code: every space counts, and a row ends at one only if that leaves little room empty.
fn hard_wrap(l: &str, w: usize) -> Vec<(usize, usize)> {
    let (mut out, mut start, mut width) = (vec![], 0, 0);
    let (mut space, mut at_space) = (0, 0);
    for (i, c, cw) in columns(l) {
        if width + cw > w && i > start {
            let (end, before) = if space > start && at_space * 3 > w * 2 { (space, at_space) } else { (i, width) };
            out.push((start, end));
            (start, width) = (end, width - before);
        }
        width += cw;
        if c == ' ' {
            (space, at_space) = (i + 1, width);
        }
    }
    out.push((start, l.len()));
    out
}

/// Headings, lists, quotes, rules and paragraphs.
fn text_line(text: &str, a: usize, b: usize, w: usize, open: bool) -> Vec<Row> {
    let s = &text[a..b];
    if s.len() > LONG_LINE {
        return plain(text, a, b, w);
    }
    let t = s.trim_start();
    let mut at = b - t.len();
    let mut st = Style::new();
    let own = |a: usize, b: usize, s: String, st| Piece::own(a, b, s, st);

    // a rule
    let marks: String = t.chars().filter(|c| *c != ' ').collect();
    if marks.len() >= 3 && ["-", "*", "_"].iter().any(|m| marks.trim_matches(m.chars().next().unwrap()).is_empty()) {
        return vec![Row { at: a, pieces: vec![own(a, b, "─".repeat(w), DIM)], ..Row::default() }];
    }
    // a heading
    let level = t.bytes().take_while(|&c| c == b'#').count();
    if (1..=6).contains(&level) && (t.len() == level || t[level..].starts_with(' ')) {
        at += level;
        at += text[at..b].len() - text[at..b].trim_start().len();
        let end = a + s.trim_end().trim_end_matches('#').trim_end().len();
        st = match level {
            1 => HEAD.underlined(),
            2 => HEAD,
            _ => Style::new().bold(),
        };
        let mut p = vec![];
        inline(text, at, end.max(at), st, open, 0, &mut p);
        return flow(text, p, &[], &[], w, true, a);
    }
    // quotes, one in the other
    let mut front: Vec<Piece> = vec![];
    if t.starts_with('>') {
        while text[at..b].starts_with('>') {
            at += 1;
            front.push(own(a, a, "▌ ".into(), DIM));
            at += text[at..b].starts_with(' ') as usize;
        }
        st = Style::new().italic();
        let note = [("NOTE", Color::Blue), ("TIP", Color::Green), ("IMPORTANT", Color::Magenta), ("WARNING", Color::Yellow), ("CAUTION", Color::Red)];
        if let Some(n) = note.iter().find(|n| text[at..b].trim() == format!("[!{}]", n.0)) {
            front.push(own(at, b, n.0.into(), Style::new().fg(n.1).bold()));
            return vec![Row { at: a, pieces: front, ..Row::default() }];
        }
    }
    if front.is_empty() {
        // the indent counts
        at = a;
    }
    let mut hang = front.clone();
    // a list, with its indent
    let r = &text[at..b];
    let lead = r.len() - r.trim_start().len();
    let item = &r[lead..];
    let digits = item.bytes().take_while(u8::is_ascii_digit).count();
    let mark = match item.as_bytes() {
        [b'-' | b'*' | b'+', b' ', ..] => Some((1, "• ".to_string())),
        _ if (1..=9).contains(&digits) && (item[digits..].starts_with(". ") || item[digits..].starts_with(") ")) => {
            Some((digits + 1, format!("{} ", &item[..digits + 1])))
        }
        _ => None,
    };
    let indent = " ".repeat(r[..lead].chars().map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>().min(w / 2));
    if !indent.is_empty() {
        front.push(own(at, at, indent.clone(), Style::new()));
        hang.push(own(at, at, indent, Style::new()));
    }
    at += lead;
    if let Some((len, mut m)) = mark {
        let mut end = at + len + 1;
        let mut c = Color::Cyan;
        for (task, sign, colour) in [("[ ] ", "☐ ", Color::Yellow), ("[x] ", "☑ ", Color::Green), ("[X] ", "☑ ", Color::Green)] {
            if text[end..b].starts_with(task) {
                (m, c) = (sign.into(), colour);
                end += task.len();
                break;
            }
        }
        hang.push(own(at, at, " ".repeat(m.width()), Style::new()));
        front.push(own(at, end, m, Style::new().fg(c)));
        at = end;
    }
    let mut p = vec![];
    inline(text, at, b, st, open, 0, &mut p);
    tabs(text, &mut p);
    flow(text, p, &front, &hang, w, true, a)
}

/// Bold, italic, code, math and links in `text[a..b]`. With `open` more text can follow, so that a
/// **bold that has no end yet is bold already.
fn inline(text: &str, a: usize, b: usize, st: Style, open: bool, depth: usize, out: &mut Vec<Piece>) {
    // the start of what is not put out yet
    let mut plain = a;
    let mut i = a;
    macro_rules! put {
        ($to:expr, $next:expr) => {
            if plain < $to {
                out.push(Piece::src(plain, $to, st));
            }
            i = $next;
            plain = i;
        };
    }
    while i < b {
        let r = &text[i..b];
        let c = r.chars().next().unwrap();
        let next = i + c.len_utf8();
        let before = text[a..i].chars().next_back().unwrap_or(' ');
        // the place of `end` in the text from `from` on
        let find = |from: usize, end: &str| {
            let mut to = (from + REACH).min(b);
            while !text.is_char_boundary(to) {
                to -= 1;
            }
            text.get(from..to).and_then(|t| t.find(end)).map(|n| from + n)
        };
        match c {
            '\\' => {
                let n = r[1..].chars().next().unwrap_or(' ');
                if (n == '(' || n == '[')
                    && let Some(e) = find(i + 2, if n == '(' { "\\)" } else { "\\]" })
                {
                    let start = i;
                    let s = latex::to_unicode(text[i + 2..e].trim());
                    put!(i, e + 2);
                    out.push(Piece::own(start, e + 2, s, st.patch(MATH)));
                } else if n.is_ascii_punctuation() {
                    put!(i, i + 1);
                    i += 1;
                } else {
                    i = next;
                }
            }
            '`' => {
                let n = r.bytes().take_while(|&c| c == b'`').count();
                let tick = &r[..n];
                match find(i + n, tick) {
                    Some(e) => {
                        let from = i + n;
                        put!(i, e + n);
                        out.push(Piece::src(from, e, st.patch(CODE)));
                    }
                    None if open && i + n < b => {
                        let from = i + n;
                        put!(i, b);
                        out.push(Piece::src(from, b, st.patch(CODE)));
                    }
                    None => i += n,
                }
            }
            '*' | '_' | '~' => {
                let n = r.chars().take_while(|x| *x == c).count();
                let after = r[n..].chars().next().unwrap_or(' ');
                let add = match (c, n) {
                    ('~', 2) => Modifier::CROSSED_OUT,
                    ('*' | '_', 1) => Modifier::ITALIC,
                    ('*' | '_', 2) => Modifier::BOLD,
                    ('*' | '_', 3) => Modifier::BOLD | Modifier::ITALIC,
                    _ => Modifier::empty(),
                };
                if add.is_empty() || depth > 5 || after.is_whitespace() || (c == '_' && before.is_alphanumeric()) {
                    i += n;
                    continue;
                }
                let mark = &r[..n];
                let mut from = i + n;
                let end = loop {
                    let Some(e) = find(from, mark) else { break None };
                    // the end of a word, and not a part of a longer mark
                    let tail = text[e + n..b].chars().next().unwrap_or(' ');
                    let last = text[..e].chars().next_back().unwrap_or(' ');
                    if !last.is_whitespace() && tail != c && last != c && !(c == '_' && tail.is_alphanumeric()) {
                        break Some(e);
                    }
                    from = e + n + text[e + n..b].chars().take_while(|x| *x == c).count();
                };
                let start = i + n;
                match end {
                    Some(e) => {
                        put!(i, e + n);
                        inline(text, start, e, st.add_modifier(add), false, depth + 1, out);
                    }
                    None if open && n >= 2 => {
                        put!(i, b);
                        // half of the closing mark may be there
                        let e = start + text[start..b].trim_end_matches(c).len();
                        inline(text, start, e, st.add_modifier(add), true, depth + 1, out);
                    }
                    None => i += n,
                }
            }
            '$' => {
                let n = if r.starts_with("$$") { 2 } else { 1 };
                let from = i + n;
                let first = text[from..b].chars().next().unwrap_or(' ');
                let end = find(from, if n == 2 { "$$" } else { "$" }).filter(|&e| {
                    // prices are not math: "$5 and $6"
                    let last = text[..e].chars().next_back().unwrap_or(' ');
                    // and neither are the variables of a shell: "$a/$b", "$(id) $c"
                    let shell = last.is_ascii_punctuation() && "\"'/=:(-,;&|<".contains(last)
                        || text[e + 1..b].starts_with(|c: char| c.is_alphanumeric() || "({_?#@".contains(c));
                    n == 2 || !(shell || first.is_whitespace() || last.is_whitespace() || last == '\\')
                });
                match end {
                    Some(e) if e > from => {
                        let start = i;
                        let s = latex::to_unicode(text[from..e].trim());
                        put!(i, e + n);
                        out.push(Piece::own(start, e + n, s, st.patch(MATH)));
                    }
                    _ => i += n,
                }
            }
            '[' | '!' if c == '[' || r.starts_with("![") => {
                let from = i + if c == '!' { 2 } else { 1 };
                let link = find(from, "](").and_then(|m| Some((m, find(m + 2, ")")?))).filter(|l| !text[from..l.0].contains('\n') && depth < 5);
                match link {
                    Some((m, e)) => {
                        let start = i;
                        put!(i, e + 1);
                        if c == '!' {
                            out.push(Piece::own(start, from, "🖼 ", st));
                        }
                        inline(text, from, m, st.patch(LINK), false, depth + 1, out);
                        let url = &text[m + 2..e];
                        if !url.is_empty() && url != &text[from..m] && !url.starts_with("data:") {
                            out.push(Piece::own(m, e + 1, format!(" ({url})"), DIM));
                        }
                    }
                    None => i = next,
                }
            }
            '<' if crate::template::barred_len(r).is_some() => {
                // a mark of a chat template that is part of the text
                let (start, e) = (i, i + crate::template::barred_len(r).unwrap());
                put!(i, e);
                out.push(Piece::src(start, e, DIM));
            }
            '<' => {
                let tag = r.find('>').filter(|&e| e < 300).map(|e| &r[..e + 1]);
                match tag {
                    Some(t) if t.starts_with("<http") => {
                        let (from, e) = (i + 1, i + t.len());
                        put!(i, e);
                        out.push(Piece::src(from, e - 1, st.patch(LINK)));
                    }
                    Some("<br>" | "<br/>" | "<br />") => {
                        let (start, e) = (i, i + tag.unwrap().len());
                        put!(i, e);
                        out.push(Piece::own(start, e, " ", st));
                    }
                    _ => i = next,
                }
            }
            'h' if (r.starts_with("http://") || r.starts_with("https://")) && !before.is_alphanumeric() => {
                let e = i + r.find(|c: char| c.is_whitespace() || "<>\"`|".contains(c)).unwrap_or(r.len());
                let e = i + text[i..e].trim_end_matches(['.', ',', ')', ';', ':', '*', '!', '?']).len();
                let from = i;
                put!(i, e);
                out.push(Piece::src(from, e, st.patch(LINK)));
            }
            '&' => {
                let names = [("&lt;", "<"), ("&gt;", ">"), ("&amp;", "&"), ("&quot;", "\""), ("&nbsp;", " "), ("&#39;", "'")];
                match names.iter().find(|n| r.starts_with(n.0)) {
                    Some(n) => {
                        let start = i;
                        put!(i, start + n.0.len());
                        out.push(Piece::own(start, i, n.1, st));
                    }
                    None => i = next,
                }
            }
            _ => i = next,
        }
    }
    if plain < b {
        out.push(Piece::src(plain, b, st));
    }
}

// ---------------------------------------------------------------- tables

/// Is this line the head of a table? None: the line below is not there yet.
/// `skip`: how much stands before the table in a line.
fn table_starts(text: &str, a: usize, b: usize, next: usize, skip: fn(&str) -> usize) -> Option<bool> {
    let a = a + skip(&text[a..b]);
    let t = text[a..b].trim();
    if next == b || next >= text.len() {
        return if t.starts_with('|') { None } else { Some(false) };
    }
    let next = next + skip(text[next..].split('\n').next().unwrap_or(""));
    let l = text[next..].split('\n').next().unwrap_or("").trim();
    let rule = l.contains('-') && l.chars().all(|c| " |:-".contains(c));
    if rule && l.contains('|') {
        return Some(cells(text, a, b).len() == cells(text, next, next + l.len()).len() || next + l.len() >= text.len());
    }
    // it may be about to become one
    if t.starts_with('|') && l.chars().all(|c| " |:-".contains(c)) && !text[next..].contains('\n') { None } else { Some(false) }
}

/// The cells of a row as byte ranges, without the spaces around them.
fn cells(text: &str, a: usize, b: usize) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let (mut from, mut tick, mut skip) = (a, false, false);
    let mut mark = 0;
    for (i, c) in text[a..b].char_indices() {
        if c == '<' && !tick {
            mark = i + crate::template::barred_len(&text[a + i..b]).unwrap_or(0);
        }
        match c {
            _ if i < mark => {}
            _ if skip => skip = false,
            '\\' => skip = true,
            '`' => tick = !tick,
            '|' if !tick => {
                out.push((from, a + i));
                from = a + i + 1;
            }
            _ => {}
        }
    }
    out.push((from, b));
    // the bars at both ends are a frame
    if text[a..b].trim_start().starts_with('|') {
        out.remove(0);
    }
    if out.len() > 1 && text[out[out.len() - 1].0..b].trim().is_empty() {
        out.pop();
    }
    let trim = |(a, b): (usize, usize)| {
        let s = &text[a..b];
        let from = a + s.len() - s.trim_start().len();
        (from, from + s.trim().len())
    };
    out.into_iter().map(trim).collect()
}

/// The table that starts at `a`, and the place of the first line after it.
/// What `skip` leaves out goes in front of the rows.
fn table(text: &str, a: usize, w: usize, skip: fn(&str) -> usize) -> (Vec<Row>, usize) {
    let all = w;
    // (start of the line, cells)
    let mut lines: Vec<(usize, Vec<Vec<Piece>>)> = vec![];
    let mut align = vec![];
    let mut fronts = vec![];
    let mut at = a;
    let mut n = 0;
    while at < text.len() {
        let b = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let from = at + skip(&text[at..b]);
        if n > 1 && (!text[at..b].contains('|') || from == at && skip(&text[a..]) > 0) {
            break;
        }
        fronts.push(if from > at { number_of(&text[at..from]) } else { String::new() });
        let c = cells(text, from, b);
        if n == 1 {
            align = c.iter().map(|&(a, b)| (text[a..b].starts_with(':'), text[a..b].ends_with(':'))).collect();
        } else {
            let st = if n == 0 { Style::new().bold() } else { Style::new() };
            let cell = |&(a, b): &(usize, usize)| {
                let mut p = vec![];
                inline(text, a, b, st, false, 0, &mut p);
                p
            };
            lines.push((at, c.iter().map(cell).collect()));
        }
        n += 1;
        at = (b + 1).min(text.len());
    }
    let side = fronts.iter().map(|f| f.width()).max().unwrap_or(0);
    let w = w.saturating_sub(side);
    let cols = lines[0].1.len();
    let mut wide: Vec<usize> = (0..cols).map(|i| lines.iter().map(|l| l.1.get(i).map_or(0, |c| width(text, c))).max().unwrap_or(0).max(1)).collect();
    let frame = 3 * cols.saturating_sub(1);
    if cols == 0 || w < frame + cols * 3 {
        // no room for columns
        let rows = text[a..at].split_inclusive('\n').scan(a, |s, l| {
            let from = *s;
            *s += l.len();
            Some(plain(text, from, from + l.trim_end_matches('\n').len(), all))
        });
        return (rows.flatten().collect(), at);
    }
    while wide.iter().sum::<usize>() + frame > w {
        let most = (0..cols).max_by_key(|&i| wide[i]).unwrap();
        wide[most] -= 1;
    }
    let mut out = vec![];
    for (n, (line, row)) in lines.iter().enumerate() {
        let boxes: Vec<Vec<Row>> = (0..cols).map(|i| flow(text, row.get(i).cloned().unwrap_or_default(), &[], &[], wide[i], true, *line)).collect();
        for k in 0..boxes.iter().map(Vec::len).max().unwrap_or(1) {
            // the line below the head has a number too
            let front = if k > 0 { "" } else { &fronts[if n == 0 { 0 } else { n + 1 }] };
            let mut p: Vec<Piece> = vec![];
            if side > 0 {
                p.push(Piece::own(*line, *line, format!("{front:<side$}"), DIM));
            }
            for i in 0..cols {
                let own = |s: String, st| Piece::own(*line, *line, s, st);
                if i > 0 {
                    p.push(own(" │ ".into(), DIM));
                }
                let c = boxes[i].get(k).map_or(&[][..], |r| r.pieces.as_slice());
                let free = wide[i].saturating_sub(width(text, c));
                let left = match align.get(i) {
                    Some((true, true)) => free / 2,
                    Some((false, true)) => free,
                    _ => 0,
                };
                p.push(own(" ".repeat(left), Style::new()));
                p.extend(c.iter().cloned());
                p.push(own(" ".repeat(free - left), Style::new()));
            }
            out.push(Row { at: *line, pieces: p, ..Row::default() });
        }
        if n == 0 {
            let s: Vec<String> = wide.iter().map(|&w| "─".repeat(w)).collect();
            let front = fronts.get(1).map_or("", |f| f.as_str());
            let s = format!("{front:<side$}{}", s.join("─┼─"));
            out.push(Row { at: *line, pieces: vec![Piece::own(*line, *line, s, DIM)], ..Row::default() });
        }
    }
    (out, at)
}

// ---------------------------------------------------------------- tool calls

/// "name {json}" as name and fields, one below the other. Strings are shown as the text they
/// stand for, and as code if a path or the name of the field says so. The JSON may still be open.
///
/// Models that were trained on XML write <function=name><parameter=key>value</parameter></function>
/// or something like it. That looks the same here.
fn call(text: &str, room: Room, files: &Files, mut blocks: Option<&mut Vec<Code>>) -> Vec<Row> {
    let w = room.w.max(1);
    let mut out = vec![];
    let mut at = 0;
    while at < text.len() {
        if let Some(end) = xml(text, at, room, files, &mut blocks, &mut out) {
            at = end + (text[end..].len() - text[end..].trim_start().len());
            continue;
        }
        let line = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let open = text[at..line].find(['{', '[']).map(|i| at + i);
        let name_end = open.unwrap_or(line);
        let name = Piece::src(at, name_end, Style::new().fg(Color::Yellow).bold());
        out.extend(flow(text, vec![name], &[], &[], w, true, at));
        at = match open {
            Some(o) => json(text, o, room, files, &mut blocks, &mut out),
            None => line,
        };
        // the line break between two calls
        at += text[at..].len() - text[at..].trim_start().len();
        if open.is_some() && at < text.len() && !text[..at].ends_with('\n') {
            // no JSON after all
            let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
            out.extend(plain(text, at, end, w).into_iter().map(|r| Row { why: Why::code("call, not JSON", Name::default()), ..r }));
            at = (end + 1).min(text.len());
        }
    }
    out
}

/// JSON as its fields. Several values can follow each other.
fn values(text: &str, room: Room) -> Vec<Row> {
    let mut out = vec![];
    let mut at = 0;
    while at < text.len() {
        at += text[at..].len() - text[at..].trim_start().len();
        if text[at..].starts_with(['{', '[']) {
            if !out.is_empty() {
                out.push(Row { at, ..Row::default() });
            }
            at = json(text, at, room, &Files::default(), &mut None, &mut out);
        } else {
            let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
            if at < end {
                out.extend(plain(text, at, end, room.w.max(1)));
            }
            at = end;
        }
    }
    out
}

/// A tag of an XML-style call, such as </parameter>, <parameter=key> or <invoke name="x">.
struct Tag<'a> {
    close: bool,
    /// as it is in the text, with a namespace such as `｜DSML｜` or `ns:`
    raw: &'a str,
    word: &'a str,
    /// the name in it
    val: Option<(usize, usize)>,
    end: usize,
}

fn tag(text: &str, at: usize) -> Option<Tag<'_>> {
    let s = text[at..].strip_prefix('<')?;
    let (close, s) = s.strip_prefix('/').map_or((false, s), |s| (true, s));
    let from = text.len() - s.len();
    let n = s.find(|c: char| !(c.is_alphanumeric() || "_-:.｜|".contains(c)))?;
    let raw = &s[..n];
    let word = raw.rsplit([':', '｜', '|']).next().unwrap_or(raw);
    // a sign for "less than" is no tag
    let len = s.char_indices().take(300).find(|c| c.1 == '>' || c.1 == '<').filter(|c| c.1 == '>')?.0;
    let more = &s[n..len];
    if word.is_empty() || !more.is_empty() && !more.starts_with([' ', '=', '\n']) {
        return None;
    }
    let base = from + n;
    let val = match more.strip_prefix('=') {
        Some(v) => Some((base + 1, base + 1 + v.len())),
        None => more.find("name=").map(|i| (base + i + 5, base + more[i + 5..].find(" string=").map_or(more.len(), |e| i + 5 + e))),
    };
    let val = val.map(|(a, b)| {
        let v = &text[a..b];
        let t = v.trim_start().trim_start_matches(['"', '\'']);
        let a = b - t.len();
        // more attributes can follow
        let t = t.find(['"', '\'']).map_or(t, |e| &t[..e]);
        (a, a + t.trim_end().len())
    });
    Some(Tag { close, raw, word, val, end: from + len + 1 })
}

/// One call in XML style that starts at `from`. Returns the place behind it, or None if this is
/// something else.
fn xml(text: &str, from: usize, room: Room, files: &Files, blocks: &mut Option<&mut Vec<Code>>, out: &mut Vec<Row>) -> Option<usize> {
    const AROUND: [&str; 6] = ["tool_call", "tool_calls", "function_calls", "function_call", "tool_sep", "calls"];
    // the name, and the tag that ends the call
    let (name, mut at, end) = match tag(text, from) {
        Some(t) if t.close || AROUND.contains(&t.word) && t.val.is_none() => return Some(t.end),
        Some(t) if ["function", "invoke", "tool"].contains(&t.word) => (t.val?, t.end, t.raw),
        Some(_) => return None,
        // GLM: name<arg_key>key</arg_key><arg_value>value</arg_value>
        None => {
            let to = from + text[from..].char_indices().take(200).map(|c| c.0).find(|&i| text[from + i..].starts_with("<arg_key"))?;
            let name = text[from..to].trim();
            if name.is_empty() || name.contains(char::is_whitespace) {
                return None;
            }
            (((from), from + name.len()), to, "tool_call")
        }
    };
    out.extend(flow(text, vec![Piece::src(name.0, name.1, Style::new().fg(Color::Yellow).bold())], &[], &[], room.w.max(1), true, from));
    let mut known = Fields { lang: None, path: String::new(), old: None, files };
    loop {
        at += text[at..].len() - text[at..].trim_start().len();
        let Some(t) = tag(text, at) else { return Some(at) };
        if t.close {
            at = t.end;
            if t.raw == end {
                return Some(at);
            }
            continue;
        }
        // another call begins, and this one has no end
        if ["function", "invoke"].contains(&t.word) {
            return Some(at);
        }
        // where the text ends that a tag began, and the place behind its last tag
        let close = |t: &Tag| {
            let mark = format!("</{}>", t.raw);
            match text[t.end..].find(&mark) {
                Some(n) => (t.end + n, t.end + n + mark.len(), true),
                None => {
                    // half of it may be there
                    let half = mark.char_indices().skip(1).map(|c| c.0).filter(|&n| text[t.end..].ends_with(&mark[..n])).max();
                    (text.len() - half.unwrap_or(0), text.len(), false)
                }
            }
        };
        let (mut a, mut b, next, closed) = match t.word {
            _ if t.word.starts_with("arg_key") => {
                let (_, next, closed) = close(&t);
                at = next + (text[next..].len() - text[next..].trim_start().len());
                match tag(text, at).filter(|v| closed && !v.close && v.word.starts_with("arg_value")) {
                    Some(v) => {
                        let (b, next, closed) = close(&v);
                        (v.end, b, next, closed)
                    }
                    None => (next, next, next, false),
                }
            }
            _ => {
                let (b, next, closed) = close(&t);
                (t.end, b, next, closed)
            }
        };
        let key = match t.val {
            Some(v) => text[v.0..v.1].to_string(),
            None if t.word.starts_with("arg_key") => {
                let k = &text[t.end..close(&t).0];
                k.trim().to_string()
            }
            None => t.word.to_string(),
        };
        // the line breaks next to the tags do not belong to the value
        if text[a..b].starts_with('\n') {
            a += 1;
        }
        if text[a..b].ends_with('\n') {
            b -= 1;
        }
        let head = t.end.min(a);
        let mut cur = vec![Piece::own(at.min(head), at.min(head), "  ", DIM), Piece::own(at.min(head), head, format!("{key}: "), Style::new().fg(Color::Blue))];
        let v = &text[a..b];
        let nested = v.trim_start().starts_with(['{', '[']) && serde_json::from_str::<serde_json::Value>(v).is_ok_and(|v| v.is_object() || v.is_array());
        if nested {
            out.extend(flow(text, std::mem::take(&mut cur), &[], &[], room.w.max(1), true, head));
            json(text, a + v.len() - v.trim_start().len(), room, files, blocks, out);
        } else if serde_json::from_str::<serde_json::Value>(v).is_ok_and(|v| !v.is_string()) {
            cur.push(Piece::src(a, b, Style::new().fg(Color::Cyan)));
        } else {
            let mut n = 0;
            let lines = v.split('\n').map(|l| {
                let from = n;
                n += l.len() + 1;
                Part { text: l.to_string(), map: vec![(0, a + from)], at: n - 1 }
            });
            let lines = Lines(lines.collect());
            field(text, a, lines, closed, &key, &mut known, 1, &mut cur, room, blocks, out);
        }
        if !cur.is_empty() {
            let hang = [Piece::own(cur[0].a, cur[0].a, "    ", Style::new())];
            let at = cur[0].a;
            out.extend(flow(text, cur, &[], &hang, room.w.max(1), true, at));
        }
        at = next;
    }
}

fn pad(n: usize) -> String {
    "  ".repeat(n.clamp(1, 12))
}

/// What the fields before told.
struct Fields<'a> {
    lang: Option<&'static Lang>,
    path: String,
    /// the text that will be replaced, and the rows that were there before it
    old: Option<(Lines, usize)>,
    files: &'a Files,
}

/// Drops the name of a field, but not the mark of a list before it.
fn take_mark(cur: &mut Vec<Piece>, out: &mut Vec<Row>) {
    if let Some(p) = cur.drain(..).next().filter(|p| p.text("").ends_with("- ")) {
        out.push(Row { at: p.a, pieces: vec![p], ..Row::default() });
    }
}

/// A field that changes a file is shown as a diff. False if this is none.
#[allow(clippy::too_many_arguments)]
fn edit(
    text: &str,
    from: usize,
    lines: &Lines,
    closed: bool,
    key: &str,
    known: &mut Fields,
    depth: usize,
    cur: &mut Vec<Piece>,
    room: Room,
    blocks: &mut Option<&mut Vec<Code>>,
    out: &mut Vec<Row>,
) -> bool {
    let all = |l: &Lines| -> Vec<String> { if l.0.len() == 1 && l.0[0].text.is_empty() { vec![] } else { l.0.iter().map(|l| l.text.clone()).collect() } };
    // the line break at the end is no line of its own
    let ends = |v: &[String]| v.len() > 1 && v.last().is_some_and(String::is_empty);
    let mut own = all(lines);
    let mut gone = known.old.as_ref().map(|o| all(&o.0)).unwrap_or_default();
    if edits::OLD.contains(&key) && ends(&own) {
        own.pop();
    } else if edits::NEW.contains(&key) && ends(&gone) && (ends(&own) || !closed) {
        gone.pop();
        if ends(&own) {
            own.pop();
        }
    }
    let own: Vec<&str> = own.iter().map(String::as_str).collect();
    let room = Room { wrap: room.wrap || is_markdown(&known.path), ..room };
    // a place in the text, for a place in some lines
    let place = |l: &Lines, at: (usize, usize)| l.0.get(at.0).map_or(from, |l| l.place(at.1.min(l.text.len())));
    if ["input", "patch", "diff"].contains(&key) {
        let Some(v) = edits::patch(&own, closed, known.files) else { return false };
        take_mark(cur, out);
        diff(text, &v, &|_, at| place(lines, at), known.lang, depth, room, blocks, out);
        return true;
    }
    if edits::OLD.contains(&key) {
        take_mark(cur, out);
        known.old = Some((Lines(lines.0.iter().map(|p| Part { text: p.text.clone(), map: p.map.clone(), at: p.at }).collect()), out.len()));
        let v = edits::replace(&own, None, &known.path, known.files);
        diff(text, &v, &|_, at| place(lines, at), known.lang, depth, room, &mut None, out);
        return true;
    }
    if edits::NEW.contains(&key)
        && let Some((old, n)) = known.old.take()
    {
        out.truncate(n);
        let gone: Vec<&str> = gone.iter().map(String::as_str).collect();
        let v = edits::replace(&gone, Some((&own, closed)), &known.path, known.files);
        // the lines before the first change are placed with the old ones
        let first = v.iter().position(|l| l.typed).unwrap_or(0);
        take_mark(cur, out);
        diff(text, &v, &|i, at| place(if v[i].sign == Sign::Old || i < first { &old } else { lines }, at), known.lang, depth, room, blocks, out);
        return true;
    }
    false
}

/// Rows of a diff the way oh-my-pi draws them: "+12│text", with the words that changed in reverse.
/// `place`: the place in the text for the place of a line, by the number of that line.
#[allow(clippy::too_many_arguments)]
fn diff(
    text: &str,
    v: &[edits::Line],
    place: &dyn Fn(usize, (usize, usize)) -> usize,
    lang: Option<&'static Lang>,
    depth: usize,
    room: Room,
    blocks: &mut Option<&mut Vec<Code>>,
    out: &mut Vec<Row>,
) {
    const NEW: Style = Style::new().fg(Color::Green);
    const OLD: Style = Style::new().fg(Color::Red);
    let digits = v.iter().filter(|l| l.sign != Sign::File).filter_map(|l| l.no).max().unwrap_or(0).to_string().len().max(3);
    let (mut lang, mut room) = (lang, room);
    let wrap = room.wrap;
    let mut open = Open::No;
    // new lines that belong together, to be copied
    let mut code: Option<Code> = None;
    let mut give = |c: Option<Code>| {
        if let (Some(b), Some(c)) = (blocks.as_mut(), c) {
            b.push(c);
        }
    };
    let mut at = out.last().map_or(0, |r| r.at);
    for (i, l) in v.iter().enumerate() {
        let start = place(i, l.at);
        at = at.max(start);
        // places of a part of the line
        let part = |r: std::ops::Range<usize>| match l.typed {
            true => (place(i, (l.at.0, l.at.1 + r.start)), place(i, (l.at.0, l.at.1 + r.end))),
            false => (at, at),
        };
        if matches!(l.sign, Sign::Gap | Sign::File) {
            give(code.take());
        }
        if l.sign != Sign::Same {
            open = Open::No;
        }
        let own = |s: String, st| Piece::own(at, at, s, st);
        let sign = match l.sign {
            Sign::File => {
                lang = code::find_path(&l.text);
                room.wrap = wrap || is_markdown(l.text.trim());
                let (new, old) = edits::counts(l);
                // the end of a long path says more than its start
                let free = room.w.saturating_sub(2 * depth + 16).max(8);
                let n = l.text.chars().count();
                let name = if n > free { "…".to_string() + &l.text.chars().skip(n - free + 1).collect::<String>() } else { l.text.clone() };
                let mut p = vec![own(pad(depth) + &name, Style::new().fg(Color::Blue).bold())];
                p.extend((new > 0).then(|| own(format!("  +{new}"), NEW)));
                p.extend((old > 0).then(|| own(format!("  -{old}"), OLD)));
                out.push(Row { at, pieces: p, ..Row::default() });
                continue;
            }
            Sign::Gap => {
                out.push(Row { at, pieces: vec![own(format!("{}{:>w$}", pad(depth), "⋯", w = digits + 1), DIM)], ..Row::default() });
                continue;
            }
            Sign::New => "+",
            Sign::Old => "-",
            Sign::Same | Sign::Note => "",
        };
        let st = match l.sign {
            Sign::New => NEW,
            Sign::Old => OLD,
            _ => DIM,
        };
        let no = l.no.map_or(String::new(), |n| n.to_string());
        let front = [own(pad(depth), DIM), own(format!("{:>w$}│", format!("{sign}{no}"), w = digits + 1), st)];
        let mut p: Vec<Piece> = vec![];
        match l.sign {
            Sign::Same if l.text.len() < LONG_LINE && lang.is_some() => {
                for (a, b, st) in code::colour(lang.unwrap(), &l.text, &mut open, None) {
                    let r = part(a..b);
                    p.push(Piece::own(r.0, r.1, &l.text[a..b], st.add_modifier(Modifier::DIM)));
                }
            }
            Sign::New | Sign::Old => {
                // the indentation is made visible
                let n = l.text.len() - l.text.trim_start_matches([' ', '\t']).len();
                let r = part(0..n);
                p.push(Piece::own(r.0, r.1, l.text[..n].replace(' ', "·").replace('\t', "  → "), DIM));
                let mut done = n;
                for m in &l.marks {
                    for (a, b, st) in [(done, m.start, st), (m.start, m.end, st.add_modifier(Modifier::REVERSED))] {
                        if a < b {
                            let r = part(a..b);
                            p.push(Piece::own(r.0, r.1, &l.text[a..b], st));
                        }
                    }
                    done = m.end.max(done);
                }
                let r = part(done..l.text.len());
                p.push(Piece::own(r.0, r.1, &l.text[done..], st));
            }
            _ => {
                let r = part(0..l.text.len());
                p.push(Piece::own(r.0, r.1, l.text.as_str(), DIM));
            }
        }
        if l.sign == Sign::New {
            let r = part(0..l.text.len());
            match &mut code {
                Some(c) => {
                    c.text = std::mem::take(&mut c.text) + "\n" + &l.text;
                    c.b = r.1;
                }
                None => code = Some(Code { a: r.0, b: r.1, text: l.text.clone() }),
            }
        }
        tabs(text, &mut p);
        let rows = code_rows(text, p, &front, room, at);
        at = rows.last().map_or(at, |r| r.at);
        out.extend(rows);
    }
    give(code);
}

/// `field_rows`, and why they look like that.
#[allow(clippy::too_many_arguments)]
fn field(
    text: &str,
    from: usize,
    lines: Lines,
    closed: bool,
    key: &str,
    known: &mut Fields,
    depth: usize,
    cur: &mut Vec<Piece>,
    room: Room,
    blocks: &mut Option<&mut Vec<Code>>,
    out: &mut Vec<Row>,
) {
    let n = out.len();
    let why = field_rows(text, from, lines, closed, key, known, depth, cur, room, blocks, out);
    out[n..].iter_mut().filter(|r| r.why == Why::default()).for_each(|r| r.why = why);
}

/// The value of a field, from its lines: several lines get rows of their own, a single one goes
/// behind the name in `cur`.
#[allow(clippy::too_many_arguments)]
fn field_rows(
    text: &str,
    from: usize,
    lines: Lines,
    closed: bool,
    key: &str,
    known: &mut Fields,
    depth: usize,
    cur: &mut Vec<Piece>,
    room: Room,
    blocks: &mut Option<&mut Vec<Code>>,
    out: &mut Vec<Row>,
) -> Why {
    let w = room.w.max(1);
    let k = key.to_ascii_lowercase();
    if ["path", "file", "filename", "file_path", "filepath", "target_file"].contains(&k.as_str()) {
        known.path = lines.concat_text();
        known.lang = code::find_path(&known.path);
    }
    // some calls say behind the code what it is
    if known.path.is_empty() && known.lang.is_none() && lines.0.len() > 1 && closed {
        let end = code::floor(text, lines.0.last().map_or(from, |l| l.place(l.text.len())));
        let rest = &text[end..end + code::floor(&text[end..], 2000)];
        let rest = &rest[..rest.find(['{', '}']).unwrap_or(rest.len())];
        let later = |key: &str| {
            let r = rest[rest.find(key)? + key.len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
            r.split('"').next()
        };
        if let Some(p) = ["\"path\"", "\"file_path\"", "\"filePath\""].iter().find_map(|k| later(k)) {
            known.lang = code::find_path(p);
        }
        known.lang = known.lang.or_else(|| ["\"language\"", "\"lang\""].iter().find_map(|k| later(k)).and_then(code::named).map(|n| n.0));
    }
    if edit(text, from, &lines, closed, key, known, depth, cur, room, blocks, out) {
        return Why::code("edit", Name::said(known.lang));
    }
    let mut by = By::Said;
    let lang = match k.as_str() {
        "command" | "cmd" | "script" | "shell" => code::find("sh"),
        "patch" | "diff" => code::find("diff"),
        "sql" | "query" if lines.0.len() > 1 || k == "sql" => code::find("sql"),
        "code" if known.lang.is_none() => {
            by = By::Looks;
            guess::lang(&lines.join()).map(|n| n.0).or(code::find("?"))
        }
        k if ["content", "text", "code", "old", "new"].iter().any(|x| k.contains(x)) => {
            by = By::Path;
            known.lang
        }
        _ => None,
    };
    if k == "language" || k == "lang" {
        known.lang = code::find(&lines.concat_text());
    }
    let green = Style::new().fg(Color::Green);
    let mut state = Open::No;
    let joined = lines.join();
    let code_like = lines.0.len() > 1 && guess::share(&joined).is_some_and(|s| s > 0.5);
    let lang = lang.or_else(|| {
        by = By::Looks;
        if joined.contains("\n+") && k == "input" {
            code::find("diff")
        } else if code_like {
            guess::lang(&joined).map(|n| n.0)
        } else {
            None
        }
    });
    let many = lines.0.len() > 1;
    // where the lines start in `joined`
    let starts: Vec<usize> = std::iter::once(0).chain(joined.match_indices('\n').map(|m| m.0 + 1)).collect();
    let place = |i: usize| {
        let n = starts.partition_point(|&s| s <= i) - 1;
        lines.0.get(n).map_or(from, |l| l.place((i - starts[n]).min(l.text.len())))
    };
    // rows of `joined`, as rows of the text, behind something
    let within = |r: Row, front: &Piece| {
        let at = place(r.at);
        let inside = r.pieces.iter().map(|p| Piece::own(place(p.a), place(p.b), p.text(&joined), p.st));
        let front = Piece { a: at, b: at, ..front.clone() };
        Row { at, pieces: std::iter::once(front).chain(inside).collect(), slides: r.slides.map(|n| n + 1), why: r.why, ..Row::default() }
    };
    // JSON in a text, maybe with a word before it
    if !many
        && lang.is_none()
        && joined.len() > SHORT_JSON
        && joined.len() < 200_000
        && let Some(n) = ["{\"", "[{\""].iter().filter_map(|s| joined.find(s)).min()
        && (n == 0 || n < 40 && joined[..n].trim_end().ends_with(':') && joined[..n].split_whitespace().count() < 3)
        && w > 2 * depth + 24
    {
        cur.push(Piece::own(place(0), place(n), &joined[..n], green));
        let at = cur[0].a;
        out.extend(flow(text, std::mem::take(cur), &[], &[], w, true, at));
        let front = Piece::own(from, from, pad(depth), Style::new());
        out.extend(values(&joined[n..], Room { w: w - 2 * depth, ..room }).into_iter().map(|mut r| {
            r.at += n;
            r.pieces.iter_mut().for_each(|p| (p.a, p.b) = (p.a + n, p.b + n));
            within(r, &front)
        }));
        return Why::default();
    }
    // the mark of a list stands before the first line
    let mark = (many && cur.len() == 1 && cur[0].text(text).ends_with("- ")).then(|| cur.remove(0));
    let first = out.len();
    if many && !cur.is_empty() {
        let at = cur[0].a;
        let hang = [Piece::own(at, at, pad(depth + 1), Style::new())];
        out.extend(flow(text, std::mem::take(cur), &[], &hang, w, true, at));
    }
    if let Some(b) = blocks.as_mut().filter(|_| many || lang.is_some()) {
        let last = lines.0.last().map_or(from, |l| l.place(l.text.len()));
        b.push(Code { a: from, b: last, text: joined.clone() });
    }
    let lead = mark.as_ref().map_or(pad(depth), |m| " ".repeat(m.text(text).width()));
    let bar = [Piece::own(from, from, lead + "│ ", DIM)];
    let text_file = known.path.is_empty() || is_markdown(&known.path);
    let inner = w.saturating_sub(bar[0].text("").width());
    if many && lang.is_none() && text_file && inner >= 20 && joined.len() < 200_000 {
        let mut f = Formatter::new(Mode::Markdown, Room { w: inner, ..room });
        f.no_pictures = true;
        f.update(&joined, !closed);
        out.extend(std::mem::take(&mut f.rows).into_iter().map(|r| within(r, &bar[0])));
        put_mark(mark, first, text, out);
        return Why::default();
    }
    for l in &lines.0 {
        let mut p: Vec<Piece> = match lang.filter(|_| l.text.len() < LONG_LINE) {
            Some(g) => {
                let part = |x: (usize, usize, Style)| Piece::own(l.place(x.0), l.place(x.1), &l.text[x.0..x.1], x.2);
                code::colour(g, &l.text, &mut state, closed.then_some(&joined[l.at..])).into_iter().map(part).collect()
            }
            None => vec![Piece::own(l.place(0), l.place(l.text.len()), l.text.as_str(), green)],
        };
        tabs(text, &mut p);
        if many && lang.is_some() {
            out.extend(code_rows(text, p, &bar, room, l.place(0)));
        } else if many {
            out.extend(flow(text, p, &bar, &bar, w, true, l.place(0)));
        } else {
            cur.extend(p);
        }
    }
    put_mark(mark, first, text, out);
    match lang {
        Some(l) => Why::code("code", Name { lang: l.name(), by }),
        None => Why::code("field", Name::default()),
    }
}

/// Puts the mark of a list into the row `n`, in the place that is kept free for it.
fn put_mark(mark: Option<Piece>, n: usize, text: &str, out: &mut [Row]) {
    if let (Some(m), Some(r)) = (mark, out.get_mut(n)) {
        let own = format!("{}│ ", m.text(text));
        // in a narrow window there is no bar
        if let Some(bar) = r.pieces.first_mut().filter(|b| b.own.as_ref().is_some_and(|o| o.width() == own.width() && o.ends_with("│ "))) {
            bar.own = Some(own.into());
        }
    }
}

/// Returns the place behind the value.
fn json(text: &str, from: usize, room: Room, files: &Files, blocks: &mut Option<&mut Vec<Code>>, out: &mut Vec<Row>) -> usize {
    let w = room.w.max(1);
    let t = text.as_bytes();
    // for each open bracket: is it an object
    let mut open: Vec<bool> = vec![];
    let mut cur: Vec<Piece> = vec![];
    let mut key = String::new();
    let mut known = Fields { lang: None, path: String::new(), old: None, files };
    let mut i = from;
    let flush = |cur: &mut Vec<Piece>, depth: usize, out: &mut Vec<Row>| {
        if !cur.is_empty() {
            let at = cur[0].a;
            let hang = [Piece::own(at, at, pad(depth + 1), Style::new())];
            out.extend(flow(text, std::mem::take(cur), &[], &hang, w, true, at));
        }
    };
    while i < t.len() {
        match t[i] {
            c @ (b'{' | b'[') => {
                let empty = text[i + 1..].trim_start().starts_with(if c == b'{' { '}' } else { ']' });
                // numbers fit on one row
                let flat = text[i + 1..].find(['[', ']', '{', '"']).map(|n| i + 1 + n).filter(|&e| c == b'[' && !empty && t[e] == b']');
                if let Some(e) = flat {
                    if cur.is_empty() {
                        cur.push(Piece::own(i, i, pad(open.len()) + if open.last() == Some(&false) { "- " } else { "" }, DIM));
                    }
                    cur.push(Piece::src(i, e + 1, Style::new().fg(Color::Cyan)));
                    flush(&mut cur, open.len(), out);
                    i = e + 1;
                    if open.is_empty() {
                        break;
                    }
                    continue;
                }
                if empty {
                    cur.push(Piece::own(i, i + 1, if c == b'{' { "{}" } else { "[]" }, DIM));
                } else if open.last() == Some(&false) && cur.is_empty() {
                    cur.push(Piece::own(i, i, pad(open.len()) + "- ", DIM));
                    if c == b'{' {
                        // the first field goes behind the mark
                        open.push(true);
                        i += 1;
                        continue;
                    }
                }
                flush(&mut cur, open.len(), out);
                open.push(c == b'{');
                i += 1;
            }
            b'}' | b']' => {
                flush(&mut cur, open.len(), out);
                open.pop();
                i += 1;
                if open.is_empty() {
                    break;
                }
            }
            b',' => {
                flush(&mut cur, open.len(), out);
                i += 1;
            }
            b' ' | b'\n' | b'\r' | b'\t' | b':' => i += 1,
            _ => {
                if cur.is_empty() {
                    let mark = if open.last() == Some(&false) { pad(open.len()) + "- " } else { pad(open.len()) };
                    cur.push(Piece::own(i, i, mark, DIM));
                }
                if t[i] != b'"' {
                    let e = text[i..].find([',', '}', ']', ' ', '\n']).map_or(t.len(), |n| i + n).max(i + 1);
                    let e = (e..=t.len()).find(|&e| text.is_char_boundary(e)).unwrap_or(t.len());
                    cur.push(Piece::src(i, e, Style::new().fg(Color::Cyan)));
                    i = e;
                    continue;
                }
                let (mut lines, e, closed) = string(text, i);
                let mut n = 0;
                for l in &mut lines.0 {
                    n += l.text.len();
                    l.at = n;
                    n += 1;
                }
                // the line break at the end of a file is not a line
                if lines.0.len() > 2 && lines.0.last().is_some_and(|l| l.text.is_empty()) {
                    lines.0.pop();
                }
                if open.last() == Some(&true) && cur.len() == 1 {
                    // the name of a field
                    key = lines.concat_text();
                    cur.push(Piece::own(i, e, format!("{key}{}", if closed { ": " } else { "" }), Style::new().fg(Color::Blue)));
                    i = e;
                    continue;
                }
                field(text, i, lines, closed, &key, &mut known, open.len(), &mut cur, room, blocks, out);
                i = e;
            }
        }
    }
    flush(&mut cur, open.len(), out);
    i
}

/// One line of a decoded string.
struct Part {
    text: String,
    /// (place in `text`, place in the source) wherever the two stop running side by side
    map: Vec<(usize, usize)>,
    /// where the next line starts in the whole decoded text
    at: usize,
}

impl Part {
    fn place(&self, i: usize) -> usize {
        let n = self.map.partition_point(|m| m.0 <= i);
        let m = self.map[n.max(1) - 1];
        m.1 + i - m.0
    }
}

struct Lines(Vec<Part>);

impl Lines {
    fn join(&self) -> String {
        self.0.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    fn concat_text(&self) -> String {
        self.0.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" ")
    }
}

/// The string that starts with the quote at `from`: its lines, the place behind it, and whether it
/// has an end.
fn string(text: &str, from: usize) -> (Lines, usize, bool) {
    let mut out = vec![Part { text: String::new(), map: vec![(0, from + 1)], at: 0 }];
    let mut i = from + 1;
    let mut high = None;
    while let Some(c) = text[i..].chars().next() {
        let at = i;
        i += c.len_utf8();
        let mut real = c;
        if c == '"' {
            return (Lines(out), i, true);
        }
        if c == '\\' {
            let Some(e) = text[i..].chars().next() else { break };
            i += e.len_utf8();
            real = match e {
                'n' => '\n',
                't' => '\t',
                'r' | 'b' | 'f' => continue,
                'u' => {
                    let Some(n) = text.get(i..i + 4).and_then(|h| u32::from_str_radix(h, 16).ok()) else { continue };
                    i += 4;
                    match (n, high.take()) {
                        (0xd800..0xdc00, _) => {
                            high = Some(n);
                            continue;
                        }
                        (0xdc00..0xe000, Some(h)) => char::from_u32(0x10000 + ((h - 0xd800) << 10) + (n - 0xdc00)).unwrap_or('?'),
                        _ => char::from_u32(n).filter(|c| !c.is_control()).unwrap_or('?'),
                    }
                }
                e => e,
            };
        }
        if real == '\n' {
            out.push(Part { text: String::new(), map: vec![(0, i)], at: 0 });
            continue;
        }
        let l = out.last_mut().unwrap();
        l.text.push(real);
        if i - at != real.len_utf8() {
            l.map.push((l.text.len(), i));
        }
    }
    (Lines(out), text.len(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(mode: Mode, s: &str, w: usize) -> Vec<String> {
        let mut f = Formatter::new(mode, Room { w, ..Room::default() });
        f.update(s, false);
        f.rows.iter().map(|r| r.line(s, usize::MAX, Style::new(), 0).to_string().trim_end().to_string()).collect()
    }

    fn md(s: &str) -> Vec<String> {
        rows(Mode::Markdown, s, 40)
    }

    fn style(s: &str, part: &str) -> Style {
        let mut f = Formatter::new(Mode::Markdown, Room::default());
        f.update(s, true);
        let l: Vec<Line> = f.rows.iter().map(|r| r.line(s, usize::MAX, Style::new(), 0)).collect();
        l.iter().flat_map(|l| &l.spans).find(|x| x.content.contains(part)).unwrap_or_else(|| panic!("{part} in {l:?}")).style
    }

    /// The rows with what is known of the file that was asked for.
    fn read(path: &str, s: &str, w: usize) -> Vec<String> {
        let mut f = Formatter::new(Mode::Plain, Room { w, ..Room::default() });
        f.path = Some(path.into());
        f.update(s, false);
        f.rows.iter().map(|r| r.line(s, usize::MAX, Style::new(), 0).to_string().trim_end().to_string()).collect()
    }

    #[test]
    fn numbered_markdown() {
        let s = "98: # Plan\n99: 7. **Never** use `a` in a very long line here\n100: \n101: | A | B |\n102: |---|--:|\n103: | `x` | 1 |\n104: \n105: ```sh\n106: # not a heading\n107: ls\n108: ```\n109: - one";
        let want = [
            "── markdown",
            "98: Plan",
            "99: 7. Never use a in a very long",
            "       line here",
            "100:",
            "101: A │ B",
            "102: ──┼──",
            "103: x │ 1",
            "104:",
            "105: ┌─ sh",
            "106: │ # not a heading",
            "107: │ ls",
            "108: └─",
            "109: • one",
        ];
        assert_eq!(read("/a/plan.md", s, 34), want);
        // the text can name the file itself
        assert_eq!(rows(Mode::Plain, &format!("Read file /a/PLAN.md, lines 98-109\n{s}\n(end)"), 34)[1..15], want);
        // a tab after the number, and only one line
        assert_eq!(read("a.md", "     7\t**b**", 34), ["── markdown", "     7 b"]);
        // without a name nothing is known
        assert_eq!(rows(Mode::Plain, "1: **a**\n2: b", 34), ["1: **a**", "2: b"]);
    }

    /// Two letters behind each number, and a mark for what came and went.
    #[test]
    fn numbers_with_letters() {
        let of = |s: &str| {
            let mut f = Formatter::new(Mode::Plain, Room { w: 80, ..Room::default() });
            f.update(s, false);
            f.rows.iter().map(|r| (r.plain(s), r.why.name.lang, r.pieces[0].st.fg)).collect::<Vec<_>>()
        };
        let (red, green) = (Some(Color::Red), Some(Color::Green));
        let v = of("src/A.java:\n 1cn|...\n 14gp|\tpublic enum Kind\n 15db|\t{\n-16--|\t\tONE\n+16ax|\t\tONE,\n+17xu|\t\tTWO\n 18jr|\t}");
        assert!(v[1..].iter().all(|r| r.1 == "java"), "{v:?}");
        assert_eq!(v[v.len() - 4..].iter().map(|r| r.2).collect::<Vec<_>>(), [red, green, green, Some(Color::DarkGray)]);
        // lines that were left out do not end it
        let v = of("[src/a.rs#A1B2]\n 7:fn a() {\n*8:    b();\n...\n 90:}\n*91:fn c() {}");
        assert!(v.iter().filter(|r| r.0.contains([':', '.']) && !r.0.starts_with('[')).all(|r| r.1 == "rust"), "{v:?}");
        // without a path the looks tell
        let v = of("148yx|    if (a.startsWith('b: ')) return a.slice(5);\n149se|    const c = a === undefined;\n150mg|  }");
        assert!(v.last().unwrap().1 == "javascript", "{v:?}");
        // a time is no number of a line
        assert_eq!(guess::number("08:08:19.993 started").0, 0);
        assert_eq!((guess::number("+12:x").0, guess::number("35jj-44rk|x").0, guess::number("- 12: x").0, guess::count(" *7|x")), (4, 10, 0, Some(7)));
    }

    #[test]
    fn messages_of_a_compiler() {
        let s = "error[E0308]: mismatched types\n  --> src/a.rs:12:9\n   |\n12 |         let x = f(1);\n   |                 ^^^^ expected `u8`\n   |\nhelp: a proposal\n   |\n12 -         let x = f(1);\n12 +         let x = g(1);\n   |\n\nAll done.";
        let mut f = Formatter::new(Mode::Plain, Room { w: 80, ..Room::default() });
        f.update(s, false);
        assert_eq!(f.rows.iter().map(|r| r.plain(s)).collect::<Vec<_>>().join("\n"), s);
        let at = |t: &str| f.rows.iter().find(|r| r.plain(s).starts_with(t)).unwrap();
        assert!(at("12 |").pieces.iter().any(|p| p.text(s) == "let" && p.st.fg == Some(Color::Magenta)));
        assert_eq!((at("12 -").pieces[0].st.fg, at("12 +").pieces[0].st.fg), (Some(Color::Red), Some(Color::Green)));
        assert_eq!((at("12 |").why.what, at("All").why.what), ("message", "plain"));
        assert_eq!(f.rows[4].pieces[1].st.fg, Some(Color::Red));
    }

    #[test]
    fn what_comes_later_in_a_call() {
        let s = "eval {\"code\": \"a = 1\\nb = [a\\n for a in c]\", \"language\": \"py\"}";
        let mut f = Formatter::new(Mode::Call, Room::default());
        f.update(s, false);
        assert!(f.rows.iter().any(|r| r.why.name.lang == "python"), "{:?}", f.rows.iter().map(|r| r.why).collect::<Vec<_>>());
        // a long path is cut at its start, and a wide sign counts as two columns
        let s = format!("edit {{\"input\": \"[{}/the_end.rs#A1B2]\\nPUT 1:\\n+x\"}}", "long/".repeat(40));
        f = Formatter::new(Mode::Call, Room { w: 60, ..Room::default() });
        f.update(&s, false);
        assert!(f.rows.iter().all(|r| r.width(&s) <= 60) && f.rows.iter().any(|r| r.plain(&s).contains("/the_end.rs")));
        assert!(hard_wrap(&"⚠️".repeat(30), 20).iter().all(|(a, b)| "⚠️".repeat(30)[*a..*b].width() <= 20));
    }

    #[test]
    fn numbered_code_to_the_end() {
        let s = "1: #!/bin/sh\n2: # words that say what this is about\n3: if [ -n \"$A\" ]; then\n4: fi\n5: printf 'pictures are saved in the folder, the restart is handled by the trap\\n' \"$A\"";
        let mut f = Formatter::new(Mode::Plain, Room { w: 60, wrap: false, ..Room::default() });
        f.path = Some("/x/a.sh".into());
        f.update(s, false);
        assert_eq!((f.rows.len(), f.code_at.len()), (6, 5));
        assert!(f.code_at.iter().all(|c| c.1));
        // rows of a search are no file
        assert_eq!(rows(Mode::Plain, "in a.rs\n3: some words\n9: other words", 60), ["in a.rs", "3: some words", "9: other words"]);
    }

    #[test]
    fn json_as_fields() {
        let s = r#"{"count":2,"more":true,"sizes":[1, 2, 3],"none":[],"items":[{"at":1,"text":"first\n\n```sh\nls\n```"},{"at":2,"names":["a","b"]}]}"#;
        assert_eq!(Mode::of("tool", s), Mode::Json);
        assert_eq!(
            rows(Mode::Json, s, 60),
            [
                "  count: 2",
                "  more: true",
                "  sizes: [1, 2, 3]",
                "  none: []",
                "  items:",
                "    - at: 1",
                "      text:",
                "      │ first",
                "      │",
                "      │ ┌─ sh",
                "      │ │ ls",
                "      │ └─ 1 line",
                "    - at: 2",
                "      names:",
                "        - a",
                "        - b",
            ]
        );
        // cut off somewhere, two values, and words behind it
        for end in 1..s.len() {
            rows(Mode::Json, &s[..end], 20);
        }
        assert_eq!(rows(Mode::Json, "{\"a\": 1}\n{\"b\": 2} and more", 40), ["  a: 1", "", "  b: 2", "and more"]);
        // a short one stays on its line, and one with line breaks as it is
        assert_eq!(Mode::of("tool", "{\"ok\":true}"), Mode::Code("json"));
        assert_eq!(Mode::of("tool", &format!("{{\n\"a\": \"{}\"\n}}", "x".repeat(99))), Mode::Code("json"));
    }

    #[test]
    fn diffs_between_other_lines() {
        let f = "```";
        let d = format!(
            "ab12  x.md\ndiff --git a/x.md b/x.md\nindex 1..2 100644\n--- a/x.md\n+++ b/x.md\n@@ -1,4 +1,6 @@\n old\n {f}\n \n-`a` goes\n+`b` comes and is a long line of words\n+{f}sh\n+ls\ndone"
        );
        let want = [
            "ab12  x.md",
            "── diff",
            "diff --git a/x.md b/x.md",
            "index 1..2 100644",
            "--- a/x.md",
            "+++ b/x.md",
            "@@ -1,4 +1,6 @@",
            " old",
            " ```",
            "",
            "-`a` goes",
            "+`b` comes and is a",
            "long line of words",
            "+```sh",
            "+ls",
            "done",
        ];
        for mode in [Mode::Plain, Mode::Markdown] {
            assert_eq!(rows(mode, &d, 24), want);
        }
        // long lines of a text are wrapped, those of code slide
        let wide = |s: &str| {
            let mut f = Formatter::new(Mode::of("tool", s), Room { w: 24, wrap: false, ..Room::default() });
            f.update(s, false);
            f.rows.iter().filter(|r| r.width(s) > 24).count()
        };
        assert_eq!((wide(&d), wide(&d.replace(".md", ".rs"))), (0, 1));
        let svn = "Index: a.c\n=======\n--- a.c\n+++ a.c\n@@ -1 +1 @@\n-a\n+b\nend";
        assert_eq!(rows(Mode::Plain, svn, 40)[..3], ["── diff", "Index: a.c", "======="]);
        assert_eq!(rows(Mode::Markdown, "--- a\nb", 40).len(), 2);
    }

    #[test]
    fn what_a_search_finds() {
        let s = "Found 3 matches\n/a/x.py:\n  Line 8: import os\n\n  Line 15:     return \"a\"\n\n/a/R.md:\n  Line 3: run `x` **now**";
        let want = ["Found 3 matches", "/a/x.py:", "  Line 8: import os", "", "  Line 15:     return \"a\"", "", "/a/R.md:", "  Line 3: run x now"];
        assert_eq!(rows(Mode::Plain, s, 60), want);
        let mut f = Formatter::new(Mode::Plain, Room::default());
        f.update(s, false);
        assert_eq!(f.code_at.iter().map(|c| c.1).collect::<Vec<_>>(), [true, true]);
        // lines around a hit
        let s = "here:\n105-fi\n106-\n107:# a comment of some words\n108-if [ -e a ]; then\n--\n120-ls -l\nso it is";
        let got = rows(Mode::Plain, s, 24);
        assert_eq!(got[..6], ["here:", "── bash (detected)", "105-fi", "106-", "107:# a comment of some", "    words"]);
        assert_eq!(got[6..], ["108-if [ -e a ]; then", "--", "120-ls -l", "so it is"]);
        assert_eq!(rows(Mode::Plain, "2026-12-31 a\n2026-12-31 b", 40).len(), 2);
        assert_eq!(read("/x/a.txt", "1: ls -l /tmp\n2: cat /x", 40), ["1: ls -l /tmp", "2: cat /x"]);
    }

    #[test]
    fn a_script_is_one_block() {
        let s = "Have fun!\n#!/bin/bash\nset -e\nok() { ls | grep -q x; }\nif [ -e a ]; then\n  event \"now it is done\"\n  exit 1\nfi\npkill -x server || true\n\ncase $a in\n  b) c ;;\nesac";
        let got = rows(Mode::Plain, s, 60);
        assert_eq!(got.iter().filter(|l| l.contains("detected")).count(), 1, "{got:?}");
        assert_eq!(got[1], "── bash (detected)");
    }

    #[test]
    fn texts_in_fields() {
        let md = "write {\"path\": \"/x/a.md\", \"content\": \"# Plan\\n\\n- use `x`\\n\\n```sh\\nls\\n```\"}";
        let want = ["write", "  path: /x/a.md", "  content:", "  │ Plan", "  │", "  │ • use x", "  │", "  │ ┌─ sh", "  │ │ ls", "  │ └─ 1 line"];
        assert_eq!(rows(Mode::Call, md, 60), want);
        // other files are shown as they are
        assert_eq!(rows(Mode::Call, &md.replace(".md", ".txt"), 60)[3], "  │ # Plan");
        // a list of texts, and JSON in a text
        let inner =
            serde_json::json!({"tool": "run", "input": {"code": "a = 1;\nb = f(a);\nreturn b;"}, "more": "words that make it long enough to be worth it"})
                .to_string();
        let s = serde_json::json!({"items": ["one\ntwo", format!("call: {inner}"), "x"]}).to_string();
        let want = [
            "  items:",
            "    - │ one",
            "      │ two",
            "    - call:",
            "      input:",
            "        code:",
            "        │ a = 1;",
            "        │ b = f(a);",
            "        │ return b;",
            "      more: words that make it long enough to be",
            "        worth it",
            "      tool: run",
            "    - x",
        ];
        assert_eq!(rows(Mode::Json, &s, 54), want);
        for s in [md, &format!("f {s}")] {
            for n in (0..=s.len()).filter(|&n| s.is_char_boundary(n)) {
                let mut f = Formatter::new(Mode::Call, Room { w: 40, ..Room::default() });
                f.update(&s[..n], true);
                assert!(f.rows.windows(2).all(|r| r[0].at <= r[1].at), "{}", &s[..n]);
            }
        }
    }

    #[test]
    fn sentences_in_a_block_wrap() {
        let slides = |s: &str| {
            let mut f = Formatter::new(Mode::Markdown, Room { w: 30, wrap: false, ..Room::default() });
            f.update(&format!("```\n{s}\n```"), false);
            f.rows.iter().any(|r| r.slides.is_some())
        };
        assert!(!slides("- Backup: the source and the copy on the other PC are the same, `a.sh` too."));
        assert!(!slides("**Verdict: PASS for the order of the steps, with two corrections.**"));
        assert!(slides("$ rsync -av --delete --exclude target/ /home/me/src/ host:/srv/src/ --dry-run -v"));
        assert!(slides("name      size      used      free      mounted on      what it is for"));
        assert!(slides("2026-12-31 12:00:01 INFO 0x3f8a slot=3 n_ctx=8192 n_past=12 tps=93.4 ok"));
    }

    #[test]
    fn a_line_break_at_the_end_is_no_line() {
        let s = "edit {\"path\":\"x\",\"oldString\":\"a\\n\",\"newString\":\"b\\n\"}";
        assert_eq!(rows(Mode::Call, s, 40), ["edit", "  path: x", "     -│a", "     +│b"]);
    }

    #[test]
    fn a_shell_is_no_math() {
        for s in [
            "for i in $(seq 60); do [ -f \"$d/events\" ] && [ \"$(wc -l <$d/events)\" -gt \"$n\" ]; done",
            "echo \"$a\" \"$b\"; tail -n +$((n+1)) $d/events; echo \"exit $?\"",
            "PATH=$HOME/bin:$PATH ${A:-$B} $1$2 $a-$b",
        ] {
            assert_eq!(rows(Mode::Markdown, &format!("It ran this: {s}"), 200), [format!("It ran this: {s}")]);
        }
        assert_eq!(md("so $x^2$, ($a+b$) and $n$-th"), ["so x², (a+b) and n-th"]);
    }

    #[test]
    fn code_that_grows_has_its_head_first() {
        let s = "Now call it:\n\nconst k = Object.keys(tools).find(n=>n.startsWith(\"a-\"));\nif (!k) return \"MISSING\";\nconst t3=tools[k];\n";
        let mut f = Formatter::new(Mode::Markdown, Room::default());
        for end in 1..=s.len() {
            f.update(&s[..end], true);
        }
        let v: Vec<String> = f.rows.iter().map(|r| r.line(s, usize::MAX, Style::new(), 0).to_string()).collect();
        assert!(v[2].contains("javascript") && v[3].starts_with("const k"), "{v:#?}");
    }

    #[test]
    fn a_block_without_a_name() {
        let s = "This is used by a/run.sh, and others could call it from there as well:\n\n```\ndef f(path):\n  for x in path:\n    if not x: error\n";
        let mut f = Formatter::new(Mode::Markdown, Room::default());
        for end in 1..=s.len() {
            f.update(&s[..end], true);
        }
        let v: Vec<String> = f.rows.iter().map(|r| r.line(s, usize::MAX, Style::new(), 0).to_string()).collect();
        assert_eq!(v[2], "┌─ python (detected)", "{v:#?}");
        assert_eq!(md("In `a/run.ts`:\n```\nlet x = 1\n```")[1], "┌─ typescript (detected)");
    }

    #[test]
    fn long_paths_break_at_a_slash() {
        let w = |l: &str, n| wrap(l, n).into_iter().map(|(a, b)| l[a..b].to_string()).collect::<Vec<_>>();
        assert_eq!(w("/home/me/code/make-a-table.sh x", 20), ["/home/me/code/", "make-a-table.sh x"]);
        assert_eq!(w("see /home/me/code/make-a-table.sh", 20), ["see ", "/home/me/code/", "make-a-table.sh"]);
        // a slash far at the left would waste the row
        assert_eq!(w("/a/0123456789012345678901234", 20), ["/a/01234567890123456", "78901234"]);
    }

    #[test]
    fn blocks() {
        assert_eq!(
            md("# Title #\ntext **bold** and *it* `a*b*`\n\n- one\n  - [x] two\n3. three\n> q\n---"),
            ["Title".to_string(), "text bold and it a*b*".into(), "".into(), "• one".into(), "  ☑ two".into(), "3. three".into(), "▌ q".into(), "─".repeat(40)]
        );
        assert_eq!(md("- a list item that is too long for the narrow row"), ["• a list item that is too long for the", "  narrow row"]);
        assert_eq!(md("```rust\nlet a = \"# no\";\n\n```\nafter"), ["┌─ rust", "│ let a = \"# no\";", "│", "└─ 2 lines", "after"]);
        assert_eq!(md("so $x^2$ costs $5 and $6\n$$\n\\frac{1}{2}\n$$\n\\[ a \\le b \\]"), ["so x² costs $5 and $6", "    1/2", "    a ≤ b"]);
        assert_eq!(md("a_b_c 2*3*4 \\*no\\* [t](http://u) &lt;"), ["a_b_c 234 *no* t (http://u) <"]);
        assert_eq!(md("\\(a \\to b\\) x"), ["a → b x"]);
    }

    #[test]
    fn calls_in_xml() {
        let want = ["write", "  path: a.rs", "  content:", "  │ fn main() {", "  │ }", "  n: 3", "ls", "  dir: /tmp"];
        let qwen = "<tool_call>\n<function=write>\n<parameter=path>\na.rs\n</parameter>\n<parameter=content>\nfn main() {\n}\n</parameter>\n<parameter=n>\n3\n</parameter>\n</function>\n</tool_call>\n<tool_call>\n<function=ls>\n<parameter=dir>\n/tmp\n</parameter>\n</function>\n</tool_call>";
        let invoke = "<X:function_calls>\n<X:invoke name=\"write\">\n<X:parameter name=\"path\" string=\"true\">a.rs</X:parameter>\n<X:parameter name=\"content\">fn main() {\n}</X:parameter>\n<X:parameter name=\"n\" string=\"false\">3</X:parameter>\n</X:invoke>\n<X:invoke name=\"ls\"><X:parameter name=\"dir\">/tmp</X:parameter></X:invoke></X:function_calls>";
        let glm = "write\n<arg_key>path</arg_key>\n<arg_value>a.rs</arg_value>\n<arg_key>content</arg_key><arg_value>fn main() {\n}</arg_value><arg_key>n</arg_key><arg_value>3</arg_value></tool_call><tool_call>ls<arg_key>dir</arg_key><arg_value>/tmp</arg_value></tool_call>";
        let children = "<invoke name='write'><path>a.rs</path><content>fn main() {\n}</content><n>3</n></invoke><invoke name='ls'><dir>/tmp</dir></invoke>";
        for s in [qwen.to_string(), invoke.replace("X:", "ns:"), invoke.replace("X:", "｜DSML｜"), invoke.replace("X:", ""), glm.into(), children.into()] {
            assert_eq!(rows(Mode::Call, &s, 60), want, "{s}");
            assert_eq!(code_blocks(&s, Mode::Call).iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["fn main() {\n}"], "{s}");
            // as it comes in: never a panic, places in order, and no half of a tag at the end of a value
            for n in (0..s.len()).filter(|&n| s.is_char_boundary(n)) {
                let mut f = Formatter::new(Mode::Call, Room::default());
                f.update(&s[..n], true);
                assert!(f.rows.windows(2).all(|r| r[0].at <= r[1].at), "{}", &s[..n]);
                let l: Vec<String> = f.rows.iter().map(|r| r.line(&s[..n], usize::MAX, Style::new(), 0).to_string()).collect();
                assert!(!l.iter().any(|l| l.contains("a.rs<") || l.contains("}<")), "{l:?}");
            }
        }
        assert_eq!(
            rows(Mode::Call, "<function=f>\n<parameter=l>\n[{\"a\": 1}]\n</parameter>\n<parameter=s>\na < b\n\nc\n</parameter>", 60),
            ["f", "  l:", "  - a: 1", "  s:", "  │ a < b", "  │", "  │ c"]
        );
        // no call at all
        for s in ["a < b", "<", "</", "<b>x</b>", "<function>", "<arg_key>", "x y<arg_key>k</arg_key>", "<｜｜>", "<function=>"] {
            assert!(rows(Mode::Call, s, 60).len() < 4, "{s}");
        }
    }

    #[test]
    fn edits_as_diffs() {
        let msg = |r: &str, t: &str| Arc::new((r.to_string(), t.to_string()));
        let read = "[src/a.py#A1B2]\n1:def greet(name):\n2:    msg = \"Hello, \" + name\n3:    print(msg)\n4:";
        let files = Arc::new(Files::of(&[msg("tool call", "read {\"path\": \"src/a.py\"}"), msg("tool", read)]));
        let get = |s: &str, growing| {
            let mut f = Formatter::new(Mode::Call, Room { w: 60, wrap: false, ..Room::default() });
            f.files = files.clone();
            f.update(s, growing);
            f
        };
        let show = |f: &Formatter, s: &str, upto| -> Vec<String> {
            let shown = f.rows.iter().filter(|r| r.at < upto);
            shown.map(|r| r.line(s, upto, Style::new(), 0).to_string().trim_end().to_string()).collect()
        };
        let one = "edit {\"i\": \"Shorter\", \"input\": \"[src/a.py#A1B2]\\nPUT 2.=2:\\n+    msg = \\\"Hi, \\\" + name\"}";
        let want = [
            "edit",
            "  i: Shorter",
            "  src/a.py  +1  -1",
            "     1│def greet(name):",
            "    -2│····msg = \"Hello, \" + name",
            "    +2│····msg = \"Hi, \" + name",
            "     3│    print(msg)",
            "     4│",
        ];
        assert_eq!(show(&get(one, false), one, usize::MAX), want);
        let f = get(one, false);
        let l = f.rows[4].line(one, usize::MAX, Style::new(), 0);
        let turned: Vec<&str> = l.spans.iter().filter(|s| s.style.add_modifier.contains(Modifier::REVERSED)).map(|s| s.content.as_ref()).collect();
        assert_eq!(turned, ["Hello"]);
        assert_eq!(code_blocks(one, Mode::Call).iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["    msg = \"Hi, \" + name"]);
        // two texts, in JSON and in XML
        let two = "edit {\"path\": \"src/a.py\", \"old_string\": \"    print(msg)\", \"new_string\": \"    print(msg)\\n    return msg\"}";
        let xml = "<function=edit><parameter=path>src/a.py</parameter><parameter=old_string>    print(msg)</parameter><parameter=new_string>    print(msg)\n    return msg</parameter></function>";
        for s in [two, xml] {
            let want = [
                "edit",
                "  path: src/a.py",
                "     1│def greet(name):",
                "     2│    msg = \"Hello, \" + name",
                "     3│    print(msg)",
                "    +4│····return msg",
                "     5│",
            ];
            assert_eq!(show(&get(s, false), s, usize::MAX), want, "{s}");
        }
        // several in one call
        let list = "edit {\"path\":\"x\",\"edits\":[{\"oldText\":\"a\",\"newText\":\"b\"},{\"oldText\":\"c\",\"newText\":\"\"}]}";
        assert_eq!(
            show(&get(list, false), list, usize::MAX),
            ["edit", "  path: x", "  edits:", "    -", "         -│a", "         +│b", "    -", "         -│c"]
        );
        // as it comes in, and as the cursor runs through it
        for s in [one, two, xml, list] {
            for n in (0..=s.len()).filter(|&n| s.is_char_boundary(n)) {
                let f = get(&s[..n], n < s.len());
                assert!(f.rows.windows(2).all(|r| r[0].at <= r[1].at), "{}", &s[..n]);
                show(&f, &s[..n], n / 2);
            }
            let f = get(s, false);
            let mut before = 0;
            for n in 0..=s.len() {
                let now = show(&f, s, n).len();
                assert!(now >= before);
                before = now;
            }
        }
    }

    #[test]
    fn code_to_copy() {
        let of = |s: &str, m| code_blocks(s, m).into_iter().map(|c| c.text).collect::<Vec<_>>();
        let s = "Do:\n```sh\nls\n\n  pwd\n```\nand\n- so\n  ```py\n  x = 1\n  ```\n";
        assert_eq!(of(s, Mode::Markdown), ["ls\n\n  pwd", "x = 1"]);
        assert_eq!(of("{\"a\": [1, 2]}", Mode::Json), ["{\"a\": [1, 2]}"]);
        let c = &code_blocks(s, Mode::Markdown)[0];
        assert_eq!(&s[c.a..c.b], "ls\n\n  pwd");
        assert_eq!(of("sh {\"command\": \"echo \\\"a\\\"\", \"n\": \"x\"}\nsh {\"cmd\": \"b\\nc\"}", Mode::Call), ["echo \"a\"", "b\nc"]);
        assert!(of("only words", Mode::Markdown).is_empty());
    }

    #[test]
    fn inline_styles() {
        assert!(style("a **b *c* d**", "b").add_modifier.contains(Modifier::BOLD));
        assert!(style("a **b *c* d**", "c").add_modifier.contains(Modifier::BOLD | Modifier::ITALIC));
        // not closed yet, but on its way
        assert!(style("a **bold st", "bold st").add_modifier.contains(Modifier::BOLD));
        assert!(style("a **bold st*", "bold st").add_modifier.contains(Modifier::BOLD));
        assert_eq!(style("use `x y", "x y"), CODE);
        assert_eq!(style("see https://a.b/c.", "https://a.b/c"), LINK);
        assert_eq!(style("a <|im_pad_x|> b", "<|im_pad_x|>"), DIM);
        assert_eq!(style("```py\ndef f", "def").fg, Some(Color::Magenta));
    }

    #[test]
    fn tables() {
        let t = "| Name | N |\n|:--|--:|\n| a `|` b | 1 |\n| **long** | 22 |\nend";
        assert_eq!(md(t), ["Name  │  N", "──────┼───", "a | b │  1", "long  │ 22", "end"]);
        let r = rows(Mode::Markdown, "|a|b|\n|-|-|\n|some words to wrap here|x|", 20);
        assert_eq!(r, ["a                │ b", "─────────────────┼──", "some words to    │ x", "wrap here        │"].map(|s| s.to_string()));
        assert_eq!(rows(Mode::Markdown, "|a|b|c|\n|-|-|-|", 8), ["|a|b|c|", "|-|-|-|"]);
        assert_eq!(md("a | b\nno table"), ["a | b", "no table"]);
        assert_eq!(md("|mark|\n|-|\n|<|eot_id|>|"), ["mark", "──────────", "<|eot_id|>"]);
    }

    #[test]
    fn tool_calls() {
        let s = "write {\"path\": \"a.rs\", \"content\": \"fn main() {\\n\\tlet x = \\\"é\\u00e9\\\";\\n}\", \"n\": 3, \"l\": [1, {\"k\": []}]}\nls {\"cmd\": \"ls -l";
        assert_eq!(
            rows(Mode::Call, s, 60),
            [
                "write",
                "  path: a.rs",
                "  content:",
                "  │ fn main() {",
                "  │     let x = \"éé\";",
                "  │ }",
                "  n: 3",
                "  l:",
                "    - 1",
                "    - k: []",
                "ls",
                "  cmd: ls -l"
            ]
        );
        assert_eq!(rows(Mode::Call, "odd text\nmore", 60), ["odd text", "more"]);
    }

    #[test]
    fn pictures() {
        use crate::pics::tests as t;
        let line = pics::add(&t::b64(&t::png(160, 80)));
        t::wait(line.trim_start_matches(MARK));
        let get = |mode, s: &str, w| {
            let mut f = Formatter::new(mode, Room { w, rows: 10, cell: (8, 16), wrap: false });
            f.update(s, false);
            f
        };
        let s = format!("see\n{line}\nend");
        for mode in [Mode::Markdown, Mode::Plain, Mode::Code("json")] {
            let f = get(mode, &s, 60);
            // text, size, 160 x 80 pixels, text
            assert_eq!((f.rows.len(), f.pictures), (3 + 5, true));
            let p = f.rows[2].pic.as_ref().unwrap();
            assert_eq!((p.cols, p.rows, p.row), (20, 5, 0));
            assert!(f.rows.windows(2).all(|r| r[0].at <= r[1].at) && f.rows[2].at < f.rows[6].at);
        }
        let f = get(Mode::Raw, &s, 60);
        assert_eq!((f.rows.len(), f.pictures), (3, false));
        assert_eq!(get(Mode::Markdown, &s, 10).rows[2].pic.as_ref().unwrap().cols, 10);
        let u = format!("a ![x](data:image/png;base64,{}) b", t::b64(&t::png(160, 80)));
        assert_eq!(get(Mode::Markdown, &u, 60).rows.len(), 2 + 5);
        assert_eq!(rows(Mode::Markdown, "![a](https://example.invalid/1.png)", 80)[1], "▣ picture on example.invalid, i loads pictures from the web");
        assert_eq!(links("![a](/x y.png \"t\") `![b](/c)` <img alt=\"\" src=\"/d.png\"> ![e](</f (1).png>) ![g]("), ["/x y.png", "/d.png", "/f (1).png"]);
        assert_eq!((fit((4000, 4000), Room::default()), fit((1, 1), Room::default())), ((40, 20), (1, 1)));
    }

    /// Cuts texts at random places, and counts what is taken for what. The files come from
    /// LLAMATOP_CUTS (names with a colon between them).
    #[test]
    #[ignore]
    fn cut_texts() {
        let names = std::env::var("LLAMATOP_CUTS").unwrap();
        let (mut text, mut truth) = (String::new(), vec![]);
        for f in names.split(':') {
            let src = crate::code::find_path(f).is_some();
            text.push_str(&format!("\n\n# FILE {f}\n\n"));
            truth.resize(text.matches('\n').count(), None);
            let mut inside: Option<bool> = None;
            for l in std::fs::read_to_string(f).unwrap().lines() {
                let t = l.trim();
                let mut is = Some(src || inside.is_some());
                if !src && t.starts_with("```") {
                    is = None;
                    inside = if inside.is_some() { None } else { Some(true) };
                }
                truth.push(is.filter(|_| !t.is_empty()));
                text.push_str(l);
                text.push('\n');
            }
        }
        let mut seed = 7u64;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        // [code seen as code, code not, text as text, text not], before and now
        let (mut old, mut new) = ([0usize; 4], [0usize; 4]);
        let mut wrong: std::collections::HashMap<(bool, String), usize> = Default::default();
        for _ in 0..3000 {
            let n = 10f64.powf(1.5 + rnd(1000) as f64 / 1000.0 * 2.8) as usize;
            let a = pics_floor(&text, rnd(text.len() - n));
            let b = pics_floor(&text, a + n);
            let (head, tail) = [("", "\n\nIn two sentences: what is this text about?"), ("Next part:\n\n", "\n\nIn one sentence: what is new?")][rnd(2)];
            let s = format!("{head}{}{tail}", &text[a..b]);
            let mut f = Formatter::new(Mode::Markdown, Room::default());
            f.update(&s, false);
            let code: std::collections::HashMap<usize, bool> = f.code_at.iter().copied().collect();
            let first = text[..a].matches('\n').count();
            let mut at = head.len();
            let mut fence: Option<bool> = None;
            for (i, l) in text[a..b].split('\n').enumerate() {
                let t = l.trim();
                if t.starts_with("```") {
                    fence = if fence.is_some() { None } else { Some(crate::code::find(t.trim_start_matches('`')).is_some()) };
                } else if let Some(Some(is)) = truth.get(first + i) {
                    let now = code.get(&at).copied().unwrap_or(false);
                    let k = |seen: bool| if *is { !seen as usize } else { 2 + seen as usize };
                    old[k(fence == Some(true))] += 1;
                    new[k(now)] += 1;
                    if now != *is {
                        *wrong.entry((*is, t.chars().take(110).collect())).or_default() += 1;
                    }
                }
                at += l.len() + 1;
            }
        }
        for (n, c) in [("before", old), ("now", new)] {
            println!("{n}: code recognized {:.1}%, text kept {:.1}%", c[0] as f64 * 100.0 / (c[0] + c[1]) as f64, c[2] as f64 * 100.0 / (c[2] + c[3]) as f64);
        }
        let mut w: Vec<_> = wrong.into_iter().collect();
        w.sort_by_key(|x| std::cmp::Reverse(x.1));
        for is in [true, false] {
            println!("--- {}", if is { "code taken for text" } else { "text taken for code" });
            w.iter().filter(|x| x.0.0 == is).take(28).for_each(|x| println!("{:4} {}", x.1, x.0.1));
        }
    }

    fn pics_floor(s: &str, n: usize) -> usize {
        crate::code::floor(s, n)
    }

    #[test]
    fn cut_and_unmarked_code() {
        // starts and ends within a block
        assert_eq!(
            md("ne x\ncd a/b && ls\n```\nSome words go here now.\n\n```rust\nfn f() {\n\nExplain this snippet please."),
            [
                "┌─ bash (detected)",
                "│ ne x",
                "│ cd a/b && ls",
                "└─ 2 lines",
                "Some words go here now.",
                "",
                "┌─ rust",
                "│ fn f() {",
                "│",
                "└─ (not closed)",
                "Explain this snippet please."
            ]
        );
        // no marks, no name, a missing end
        assert_eq!(
            md("Look at this one:\nint x = f(1);\nreturn x;\n\nThat is all of it."),
            ["Look at this one:", "── cpp (detected)", "int x = f(1);", "return x;", "", "That is all of it."]
        );
        assert_eq!(md("```\ndef f(x):\n    return x\n```"), ["┌─ python (detected)", "│ def f(x):", "│     return x", "└─ 2 lines"]);
        assert_eq!(md("```\njust words\n```"), ["┌─", "│ just words", "└─ 1 line"]);
        assert_eq!(md("```py\nx = 1\n```sh\nls -l```\nend"), ["┌─ py", "│ x = 1", "┌─ sh", "│ ls -l", "└─ 1 line", "end"]);
        assert_eq!(rows(Mode::Plain, "src/a.rs:7:let x = 1;\nsrc/a.rs:8:x += 2;", 40), ["── rust (detected)", "src/a.rs:7:let x = 1;", "src/a.rs:8:x += 2;"]);
    }

    /// Growing text gives the same rows as the whole text, and the cursor sees rows in order.
    #[test]
    fn bit_by_bit_is_the_same() {
        let s = "# T\nSome **bold\u{301} te** and $a_1$ é日\n\n| a | b |\n|---|---|\n| 1 | long cell with words |\n| 日 | `x` |\n\n1. x\n```py\n'''a\nb'''\nif x:\n\tpass\n```\n$$\nx^2\n\\frac{a}{b}\n$$\n> [!NOTE]\n> deep\n>> er [l](u)\n~~~\nx\n~~~\n\\begin{align}\na &= b\\\\\n\\end{align}\nend | x\n";
        let c = "f {\"path\": \"/x.py\", \"a\\u00e9\": \"x\\ny\\\\ \\ud83d\\ude00 z\", \"l\": [{\"b\": true}, [], \"s\"]}\ng {}";
        for (mode, s) in [(Mode::Markdown, s), (Mode::Call, c), (Mode::Plain, s), (Mode::Code("rust"), s)] {
            for w in [1, 2, 7, 30, 100] {
                let whole = {
                    let mut f = Formatter::new(mode, Room { w, ..Room::default() });
                    f.update(s, false);
                    f.rows
                };
                let mut f = Formatter::new(mode, Room { w, ..Room::default() });
                for i in (0..=s.len()).filter(|&i| s.is_char_boundary(i)) {
                    f.update(&s[..i], true);
                    assert!(f.rows.windows(2).all(|r| r[0].at <= r[1].at), "{mode:?} {w} {i}");
                    for r in &f.rows {
                        for upto in 0..=i {
                            let l = r.line(&s[..i], upto, Style::new(), 0);
                            assert!(l.width() <= w.max(2) || w < 7, "{mode:?} {w}: {l}");
                        }
                    }
                }
                f.update(s, false);
                let show = |r: &[Row]| r.iter().map(|r| r.line(s, usize::MAX, Style::new(), 0)).collect::<Vec<_>>();
                assert_eq!(show(&f.rows), show(&whole), "{mode:?} {w}");
            }
        }
    }

    #[test]
    fn hostile_text() {
        let bits = [
            "*",
            "**",
            "_",
            "`",
            "```",
            "\n",
            "|",
            "|-|\n",
            "$",
            "$$",
            "\\",
            "[",
            "](",
            ")",
            "<",
            ">",
            "é",
            "日",
            " ",
            "a",
            "# ",
            "- ",
            "1. ",
            "{",
            "}",
            "\"",
            ":",
            ",",
            "\\u",
            "d83d",
            "~~",
            "\t",
            "&lt;",
            "http://",
            "\\begin{",
            "\\frac",
            "\n12ab|",
            "\n+13:",
            "\n*14:x",
            "\n -15--|",
            "[a.rs#A1B2]\n",
            "--> a.rs:1:2\n",
            "\n   |  ^",
            "\n16 | let x;",
            "...\n",
            "§a.rs\\n",
            "≔1ab..2\\n",
            "»3\\n",
            "\u{fe0f}",
            " * a b\n",
        ];
        let mut seed = 3u32;
        for n in 0..6000 {
            let s: String = (0..n % 40)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    bits[(seed >> 9) as usize % bits.len()]
                })
                .collect();
            for mode in [Mode::Markdown, Mode::Plain, Mode::Call, Mode::Json, Mode::Code("json")] {
                let mut f = Formatter::new(mode, Room { w: 1 + n % 23, ..Room::default() });
                let half = (0..=s.len() / 2).rev().find(|&i| s.is_char_boundary(i)).unwrap();
                f.update(&s[..half], true);
                f.update(&s, true);
                f.rows.iter().for_each(|r| (0..=s.len()).for_each(|u| drop(r.line(&s, u, Style::new(), 0))));
            }
        }
        // long and nasty, but not slow
        let t = std::time::Instant::now();
        for s in [
            "*a ".repeat(50_000),
            "[".repeat(100_000),
            "|a".repeat(3000) + "\n" + &"|-".repeat(3000),
            "x{\"a\":".repeat(20_000),
            "`".repeat(9999),
            "**a\n".repeat(50_000),
        ] {
            for mode in [Mode::Markdown, Mode::Call] {
                Formatter::new(mode, Room::default()).update(&s, true);
            }
        }
        assert!(t.elapsed().as_secs_f64() < 10.0, "{:?}", t.elapsed());
    }

    #[test]
    fn code_slides_and_words_do_not() {
        let text = format!("{}\n```\nlet s = \"日本\"; // {}\nx\n```\n", "word ".repeat(30), "long ".repeat(30));
        let mut f = Formatter::new(Mode::Markdown, Room { w: 40, wrap: false, ..Default::default() });
        f.update(&text, false);
        let at = |x| f.rows.iter().map(|r| r.line(&text, usize::MAX, Style::new(), x).to_string()).collect::<Vec<_>>();
        let (a, b) = (at(0), at(10));
        let n = a.iter().position(|l| l.starts_with("│ let")).unwrap();
        assert!(n >= 4 && a[..n] == b[..n] && f.rows[n].width(&text) > 160, "{a:?}");
        // the first of the wide characters is cut in half
        assert!(b[n].starts_with("│  本\"; // long") && b[n + 1] == "│ ", "{b:?}");
        // far too long to scroll through
        let text = format!("```json\n{}\n```", "[1],".repeat(300));
        f = Formatter::new(Mode::Markdown, Room { w: 40, wrap: false, ..Default::default() });
        f.update(&text, false);
        assert!(f.rows.len() > 30 && f.rows.iter().all(|r| r.slides.is_none() && r.width(&text) <= 40));
    }
}
