//! Colours for program text. A small lexer for families of languages instead of full grammars: it
//! is fast enough to run on whatever goes through a server, and works on half written code.

use ratatui::style::{Color, Style, Stylize};

#[derive(Debug)]
pub struct Lang {
    names: &'static [&'static str],
    kind: Kind,
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    /// quotes that end on the same line, then those that can go over several lines
    quotes: &'static str,
    long: &'static [&'static str],
    words: &'static str,
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    Code,
    /// 'a' is a letter, and 'a without the end is something else (a lifetime)
    CharCode,
    Json,
    /// key: value, key = value
    Keys,
    Tags,
    Diff,
    Tex,
    Shell,
}

const fn lang(
    names: &'static [&'static str],
    kind: Kind,
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static str,
    long: &'static [&'static str],
    words: &'static str,
) -> Lang {
    Lang { names, kind, line, block, quotes, long, words }
}

const C: Option<(&str, &str)> = Some(("/*", "*/"));

#[rustfmt::skip]
static LANGS: &[Lang] = &[
    lang(&["rust", "rs"], Kind::CharCode, &["//"], C, "\"", &[],
        "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type union unsafe use where while"),
    lang(&["python", "py", "python3", "pyi", "starlark", "bzl"], Kind::Code, &["#"], None, "\"'", &["\"\"\"", "'''"],
        "and as assert async await break case class continue def del elif else except False finally for from global if import in is lambda match None nonlocal not or pass raise return self True try while with yield"),
    lang(&["javascript", "js", "jsx", "mjs", "cjs", "typescript", "ts", "tsx", "svelte", "vue", "qml"], Kind::Code, &["//"], C, "\"'", &["`"],
        "abstract any as async await boolean break case catch class const continue debugger declare default delete do else enum export extends false finally for from function get if implements import in instanceof interface keyof let namespace never new null number of private protected public readonly return set static string super switch this throw true try type typeof undefined unknown var void while yield"),
    lang(&["c", "h", "cpp", "c++", "cc", "cxx", "hpp", "cuda", "cu", "metal", "glsl", "hlsl", "wgsl", "objc", "objectivec", "objective-c", "m", "mm", "arduino", "ino"], Kind::CharCode, &["//"], C, "\"", &[],
        "alignas auto bool break case catch char class concept const constexpr continue decltype default delete do double else enum explicit export extern false final float for friend goto if inline int long mutable namespace new noexcept nullptr operator override private protected public register requires return short signed sizeof static struct switch template this throw true try typedef typename union unsigned using virtual void volatile while NULL #include #define #if #ifdef #ifndef #else #elif #endif #pragma"),
    lang(&["go", "golang"], Kind::CharCode, &["//"], C, "\"", &["`"],
        "any bool break byte case chan const continue default defer else error fallthrough false for func go goto if import int interface iota map nil package range return rune select string struct switch true type var"),
    lang(&["java", "kotlin", "kt", "kts", "scala", "groovy", "gradle", "csharp", "cs", "c#", "dart", "swift", "solidity", "sol"], Kind::CharCode, &["//"], C, "\"", &["\"\"\""],
        "abstract actor as assert async await base bool boolean break by byte case catch char class companion const continue data def default defer do double else enum event extends extension false final finally float for foreach fun func get guard if implements import in init inline inout int interface internal is lateinit lazy let long mutating namespace new nil null object open operator out override package private protected protocol public readonly record return sealed self set short static string struct super suspend switch synchronized this throw throws trait true try typealias using val var virtual void volatile when where while with yield"),
    lang(&["bash", "sh", "shell", "zsh", "fish", "console", "shell-session", "terminal", "dockerfile", "docker", "containerfile", "makefile", "make", "mk", "powershell", "ps1", "pwsh", "just", "cmake"], Kind::Shell, &["#"], None, "", &["\"", "'"],
        "alias break case continue do done echo elif else esac eval exec exit export false fi for function if in local read return set shift source sudo then trap true unset until while cd FROM RUN COPY ADD ENV ARG WORKDIR EXPOSE CMD ENTRYPOINT USER VOLUME LABEL"),
    lang(&["sql", "postgres", "postgresql", "mysql", "sqlite", "plsql"], Kind::Code, &["--"], C, "\"'", &[],
        "add all alter and as asc begin between by case check column commit constraint create cross default delete desc distinct drop else end exists foreign from full group having if in index inner insert into is join key left like limit not null offset on or order outer over partition primary references returning right rollback select set table then union unique update values view when where with"),
    lang(&["json", "jsonc", "json5", "jsonl", "ndjson"], Kind::Json, &["//"], C, "\"", &[], "true false null"),
    lang(&["yaml", "yml", "toml", "ini", "cfg", "conf", "properties", "env", "dotenv", "systemd", "desktop", "service", "gitconfig", "editorconfig"], Kind::Keys, &["#", ";"], None, "\"'", &["\"\"\"", "'''"], "true false null yes no on off"),
    lang(&["html", "xml", "svg", "xhtml", "plist", "xaml", "astro"], Kind::Tags, &[], Some(("<!--", "-->")), "\"'", &[], ""),
    lang(&["css", "scss", "sass", "less"], Kind::Code, &["//"], C, "\"'", &[], "important media import keyframes supports include mixin extend use"),
    lang(&["lua", "luau"], Kind::Code, &["--"], Some(("--[[", "]]")), "\"'", &["[["],
        "and break do else elseif end false for function goto if in local nil not or repeat return self then true until while"),
    lang(&["ruby", "rb", "elixir", "ex", "exs", "crystal", "julia", "jl", "r", "perl", "pl", "nim", "gdscript", "gd", "tcl", "awk", "coffeescript"], Kind::Code, &["#"], None, "\"'", &["\"\"\""],
        "alias and begin break case class cond def defmodule defp do else elsif end ensure export extends false fn for foreach func function if import in let library local macro match module mutable my next nil not or our proc raise require rescue return self signal struct sub super then true undef unless until use using var when while yield"),
    lang(&["php"], Kind::Code, &["//", "#"], C, "\"'", &[],
        "abstract array as break case catch class const continue declare default do echo else elseif empty enum extends false final finally fn for foreach function global if implements include interface isset match namespace new null private protected public readonly require require_once return self static switch this throw trait true try use var while yield"),
    lang(&["haskell", "hs", "ocaml", "ml", "fsharp", "fs", "elm", "purescript", "agda", "lean", "lean4", "idris", "coq", "antt"], Kind::CharCode, &["--"], Some(("{-", "-}")), "\"", &[],
        "abstract and as axiom by case class data def deriving do else end example exact forall from fun fn have if import in inductive infix infixl infixr instance intro lemma let match module mutable namespace newtype of open postulate private qed rec record return show structure theorem then type variable where with"),
    lang(&["zig"], Kind::CharCode, &["//"], None, "\"", &[],
        "align and anyerror anytype asm async await bool break catch comptime const continue defer else enum errdefer error export extern false fn for if inline noalias null or orelse packed pub return struct suspend switch test threadlocal true try type undefined union unreachable usize var void volatile while"),
    lang(&["nix", "hcl", "terraform", "tf"], Kind::Code, &["#", "//"], C, "\"", &["''"],
        "assert data else false for if import in inherit let locals module null or output provider rec resource then true variable with"),
    lang(&["lisp", "scheme", "clojure", "clj", "cljs", "edn", "racket", "el", "emacs-lisp", "asm", "nasm", "s", "assembly", "wat", "fennel"], Kind::Code, &[";"], None, "\"", &[],
        "cond def defmacro defn defun define do else fn if lambda let let* letrec loop mov movq push pop call ret jmp add sub cmp lea xor nil ns quote recur require section setq t when"),
    lang(&["erlang", "erl", "matlab", "octave", "prolog"], Kind::Code, &["%"], None, "\"", &[], "after case catch else elseif end for fun function if of receive return switch try when while true false"),
    lang(&["diff", "patch", "udiff"], Kind::Diff, &[], None, "", &[], ""),
    lang(&["latex", "tex", "bibtex"], Kind::Tex, &["%"], None, "", &[], ""),
    // for a name nobody knows: what most languages have in common
    lang(&["?"], Kind::Code, &["//", "# "], C, "\"", &[], "and break case class const continue def do else end enum export false fn for func function if import in let match module new nil none null or package pub public return self static struct switch then this true type use using var void when where while with"),
];

impl Lang {
    pub fn name(&self) -> &'static str {
        self.names[0]
    }

    /// Does `# words` mean a comment here, and not a heading?
    pub fn hash_comments(&self) -> bool {
        self.line.iter().any(|l| l.starts_with('#'))
    }

    /// What is open at the start of a snippet that may be cut out of the middle: the end of a
    /// comment or of a long text comes before its start.
    pub fn opening(&self, s: &str) -> Open {
        let s = &s[..floor(s, WINDOW)];
        if let Some((a, b)) = self.block
            && let Some(e) = s.find(b)
            && s.find(a).is_none_or(|n| n > e)
        {
            return Open::Comment;
        }
        for (n, q) in self.long.iter().enumerate().filter(|q| q.1.len() == 3) {
            let first = s.find(q).filter(|_| s.matches(q).count() % 2 == 1);
            // before the first mark there are words, and not code
            if first.is_some_and(|f| crate::guess::share(&s[..f]).is_some_and(|c| c < 0.5)) {
                return Open::Text(n);
            }
        }
        Open::No
    }
}

/// how far the end of something is looked for
const WINDOW: usize = 20_000;

pub fn floor(s: &str, n: usize) -> usize {
    (0..=n.min(s.len())).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0)
}

/// By the name after ``` or a file ending. None is text without colours.
pub fn find(name: &str) -> Option<&'static Lang> {
    let n = name.trim().to_ascii_lowercase();
    let n = n.split([' ', ',', '{', ':']).next().unwrap_or("").trim_start_matches('.');
    if ["", "text", "txt", "plaintext", "plain", "output", "log", "md", "markdown", "csv", "mermaid"].contains(&n) {
        return None;
    }
    // some write a path in this place: ```src/main.rs or ```12:40:src/main.rs
    LANGS.iter().find(|l| l.names.contains(&n)).or_else(|| find_path(name.trim())).or(LANGS.last())
}

/// A language and the name to show for it, as several share one entry.
pub type Named = (&'static Lang, &'static str);

pub fn named(name: &str) -> Option<Named> {
    let n = name.to_ascii_lowercase();
    LANGS.iter().find_map(|l| Some((l, *l.names.iter().find(|x| **x == n)?)))
}

/// By a path, with the name.
pub fn named_path(path: &str) -> Option<Named> {
    find_path(path)?;
    let n = named(path.trim().rsplit('.').next()?)?;
    let long = [
        ("rs", "rust"),
        ("py", "python"),
        ("js", "javascript"),
        ("ts", "typescript"),
        ("sh", "bash"),
        ("h", "c"),
        ("cc", "cpp"),
        ("hpp", "cpp"),
        ("kt", "kotlin"),
        ("cs", "c#"),
        ("rb", "ruby"),
        ("yml", "yaml"),
        ("hs", "haskell"),
    ];
    Some((n.0, long.iter().find(|l| l.0 == n.1).map_or(n.1, |l| l.1)))
}

pub fn is_known(name: &str) -> bool {
    LANGS.iter().any(|l| l.names.contains(&name.to_ascii_lowercase().as_str()))
}

/// By a path. None if the ending says nothing.
pub fn find_path(path: &str) -> Option<&'static Lang> {
    let file = path.trim().rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let end = file.rsplit('.').next()?;
    LANGS.iter().take(LANGS.len() - 1).find(|l| l.names.contains(&end))
}

/// What goes on from one line to the next.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub enum Open {
    #[default]
    No,
    Comment,
    /// number in `Lang::long`
    Text(usize),
}

const COMMENT: Style = Style::new().fg(Color::DarkGray);
const TEXT: Style = Style::new().fg(Color::Green);
const WORD: Style = Style::new().fg(Color::Magenta);
const NUMBER: Style = Style::new().fg(Color::Cyan);
const NAME: Style = Style::new().fg(Color::Blue);
const TYPE: Style = Style::new().fg(Color::Yellow);
const PLAIN: Style = Style::new();

/// The coloured pieces of one line, as byte ranges that cover all of it. `rest` is what follows
/// the line, None if that is not known yet. A quote or a comment that has no end there is not
/// taken for the start of one, as it would swallow everything after it.
pub fn colour(l: &Lang, s: &str, open: &mut Open, rest: Option<&str>) -> Vec<(usize, usize, Style)> {
    let mut out: Vec<(usize, usize, Style)> = vec![];
    if l.kind == Kind::Diff {
        let st = match s.as_bytes() {
            [b'+', b'+', b'+', ..] | [b'-', b'-', b'-', ..] => PLAIN.bold(),
            [b'+', ..] => TEXT,
            [b'-', ..] => PLAIN.fg(Color::Red),
            [b'@', b'@', ..] => NUMBER,
            _ if s.starts_with("diff ") || s.starts_with("index ") => COMMENT,
            _ => PLAIN,
        };
        return vec![(0, s.len(), st)];
    }
    let mut add = |a: usize, b: usize, st: Style| {
        if a < b {
            match out.last_mut() {
                Some(p) if p.2 == st && p.1 == a => p.1 = b,
                _ => out.push((a, b, st)),
            }
        }
    };
    // what was open in a line of another language: a search finds lines of many files
    if matches!(*open, Open::Text(n) if n >= l.long.len()) || *open == Open::Comment && l.block.is_none() {
        *open = Open::No;
    }
    // the end of something that began before `from`
    let until = |from: usize, end: &str| s[from..].find(end).map(|i| from + i + end.len());
    let mut i = 0;
    let lead = s.len() - s.trim_start().len();
    let mut in_tag = false;
    // a line from the middle of a comment whose start is not here: ` * words`
    if *open == Open::No && l.block == C {
        let t = s[lead..].trim_end();
        let words = t.strip_prefix("* ").map(str::trim_start).filter(|w| !w.ends_with(';') && w.contains(' ') || w.starts_with('@'));
        if t == "*" || t == "*/" || words.is_some_and(|w| w.starts_with(|c: char| c.is_alphabetic() || "@`[<(".contains(c)) && !w.ends_with("*/")) {
            add(0, s.len(), COMMENT);
            return out;
        }
    }
    while i < s.len() {
        match *open {
            Open::Comment => {
                let e = l.block.and_then(|b| until(i, b.1));
                add(i, e.unwrap_or(s.len()), COMMENT);
                i = e.unwrap_or(s.len());
                if e.is_some() {
                    *open = Open::No;
                }
                continue;
            }
            Open::Text(n) => {
                let e = close(s, i, if l.long[n] == "[[" { "]]" } else { l.long[n] });
                add(i, e.unwrap_or(s.len()), TEXT);
                i = e.unwrap_or(s.len());
                if e.is_some() {
                    *open = Open::No;
                }
                continue;
            }
            Open::No => {}
        }
        let r = &s[i..];
        let c = r.chars().next().unwrap();
        let ends = |from: usize, end: &str| close(s, from, end).is_some() || rest.is_none_or(|r| r[..floor(r, WINDOW)].contains(end));
        let begins_word = s[..i].ends_with(char::is_whitespace) || i == 0;
        if let Some(b) = l.block.filter(|b| r.starts_with(b.0) && (begins_word || ends(i + b.0.len(), b.1))) {
            add(i, i + b.0.len(), COMMENT);
            i += b.0.len();
            *open = Open::Comment;
            continue;
        }
        let word_start = i == 0 || s[..i].ends_with(|c: char| c.is_whitespace() || c == ';');
        let needs_space = matches!(l.kind, Kind::Shell | Kind::Keys);
        if l.line.iter().any(|x| r.starts_with(x)) && (!needs_space || word_start) {
            add(i, s.len(), COMMENT);
            break;
        }
        if let Some(n) = l.long.iter().position(|q| r.starts_with(q) && ends(i + q.len(), if *q == "[[" { "]]" } else { q })) {
            add(i, i + l.long[n].len(), TEXT);
            i += l.long[n].len();
            *open = Open::Text(n);
            continue;
        }
        if l.quotes.contains(c) && (l.kind != Kind::Tags || in_tag) {
            // an apostrophe, unless the line goes on
            let whole = rest.is_none() || s.ends_with('\\');
            let e = close(s, i + 1, &s[i..i + 1]).unwrap_or(if whole { s.len() } else { i + 1 });
            if e == i + 1 {
                add(i, e, PLAIN);
                i = e;
                continue;
            }
            let key = l.kind == Kind::Json && s[e..].trim_start().starts_with(':');
            add(i, e, if key { NAME } else { TEXT });
            i = e;
            continue;
        }
        if c == '\'' && l.kind == Kind::CharCode {
            // 'x' or '\n', and not 'a in Rust
            let mut it = r.char_indices().skip(1);
            let end = match it.next() {
                Some((_, '\\')) => r[2..].char_indices().skip(1).take(10).find(|x| x.1 == '\'').map(|x| x.0 + 3),
                Some(_) => it.next().filter(|x| x.1 == '\'').map(|x| x.0 + 1),
                None => None,
            };
            let e = i + end.unwrap_or(1);
            add(i, e, if end.is_some() { TEXT } else { PLAIN });
            i = e;
            continue;
        }
        if l.kind == Kind::Tags {
            let (e, st) = match c {
                '<' => {
                    in_tag = true;
                    let n = r[1..].find(|c: char| !(c.is_alphanumeric() || "/!?:-.".contains(c))).map_or(s.len(), |n| i + 1 + n);
                    (n, WORD)
                }
                '>' => {
                    in_tag = false;
                    (i + 1, WORD)
                }
                '/' if in_tag => (i + 1, WORD),
                ' ' => (i + 1, PLAIN),
                _ => {
                    let n = r.char_indices().skip(1).find(|x| "<>\"'/= ".contains(x.1)).map_or(s.len(), |x| i + x.0);
                    (n, if in_tag && c.is_alphabetic() { NAME } else { PLAIN })
                }
            };
            add(i, e, st);
            i = e;
            continue;
        }
        if l.kind == Kind::Tex {
            let n = |f: fn(char) -> bool| r[1..].find(|c| !f(c)).map_or(s.len(), |n| i + 1 + n);
            let (e, st) = match c {
                '\\' => (n(|c| c.is_ascii_alphabetic()).max(i + 1 + r[1..].chars().next().map_or(0, char::len_utf8)), WORD),
                '{' | '}' | '$' | '&' => (i + 1, TYPE),
                _ => (i + c.len_utf8(), PLAIN),
            };
            add(i, e, st);
            i = e;
            continue;
        }
        if c.is_ascii_digit() {
            let e = r.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_')).map_or(s.len(), |n| i + n);
            add(i, e, NUMBER);
            i = e;
            continue;
        }
        if c.is_alphabetic() || c == '_' || (c == '#' && i == lead) || (c == '$' && l.kind == Kind::Shell) {
            let dash = matches!(l.kind, Kind::Keys | Kind::Shell);
            let first = c.len_utf8();
            let e = r[first..].find(|c: char| !(c.is_alphanumeric() || c == '_' || (dash && c == '-'))).map_or(s.len(), |n| i + first + n);
            let w = &s[i..e];
            let after = s[e..].trim_start();
            let sql = l.names[0] == "sql";
            let key = l.kind == Kind::Keys && i == lead && after.starts_with([':', '=', '.']);
            let st = if c == '$' || key {
                NAME
            } else if l.words.split(' ').any(|k| k == w || sql && k.eq_ignore_ascii_case(w)) {
                WORD
            } else if after.starts_with('(') && s[e..].starts_with('(') || after.starts_with("!(") {
                NAME
            } else if c.is_uppercase() && matches!(l.kind, Kind::Code | Kind::CharCode) {
                TYPE
            } else {
                PLAIN
            };
            add(i, e, st);
            i = e;
            continue;
        }
        add(i, i + c.len_utf8(), if l.kind == Kind::Keys && i == lead && c == '[' { TYPE } else { PLAIN });
        i += c.len_utf8();
    }
    out
}

/// The place behind the next `end` that has no backslash before it.
fn close(s: &str, from: usize, end: &str) -> Option<usize> {
    let mut i = from;
    while i < s.len() {
        if s[i..].starts_with(end) {
            return Some(i + end.len());
        }
        let mut it = s[i..].chars();
        let c = it.next()?;
        i += c.len_utf8();
        if c == '\\' {
            i += it.next().map_or(0, char::len_utf8);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(lang: &str, s: &str) -> Vec<(String, Color)> {
        let mut open = Open::No;
        s.split('\n')
            .flat_map(|l| {
                let v = colour(find(lang).unwrap(), l, &mut open, None);
                assert_eq!(v.iter().map(|p| &l[p.0..p.1]).collect::<String>(), l);
                v.into_iter().map(|p| (l[p.0..p.1].to_string(), p.2.fg.unwrap_or(Color::Reset))).collect::<Vec<_>>()
            })
            .filter(|p| !p.0.trim().is_empty() && p.1 != Color::Reset)
            .collect()
    }

    fn has(lang: &str, s: &str, want: &[(&str, Color)]) {
        let v = of(lang, s);
        for (t, c) in want {
            assert!(v.contains(&(t.to_string(), *c)), "{lang}: {t} {c} in {v:?}");
        }
    }

    #[test]
    fn languages() {
        use Color::*;
        has(
            "rust",
            "fn f<'a>(x: &'a Vec<u8>) { g('\\n', \"s//\", 0x1f); /* a\nb */ let y; } // c",
            &[
                ("fn", Magenta),
                ("Vec", Yellow),
                ("g", Blue),
                ("'\\n'", Green),
                ("\"s//\"", Green),
                ("0x1f", Cyan),
                ("b */", DarkGray),
                ("let", Magenta),
                ("// c", DarkGray),
            ],
        );
        has("py", "def f():\n  \"\"\"doc\n  more\"\"\"\n  return None # x", &[("def", Magenta), ("  more\"\"\"", Green), ("None", Magenta), ("# x", DarkGray)]);
        has("json", "{\"a\": \"b\", \"c\": 1.5}", &[("\"a\"", Blue), ("\"b\"", Green), ("1.5", Cyan)]);
        has("bash", "if [ $HOME ]; then echo a#b # c", &[("$HOME", Blue), ("then", Magenta), ("# c", DarkGray)]);
        has("yaml", "key-a: true # n", &[("key-a", Blue), ("true", Magenta)]);
        has("html", "<a href=\"x\">it's</a>", &[("<a", Magenta), ("href", Blue), ("\"x\"", Green)]);
        has("diff", "+a\n-b\n@@ 1", &[("+a", Green), ("-b", Red), ("@@ 1", Cyan)]);
        has("SQL", "SELECT a from b", &[("SELECT", Magenta), ("from", Magenta)]);
        has("tex", "\\frac{a} % c", &[("\\frac", Magenta), ("% c", DarkGray)]);
        has("somethingnew", "if x { return 1 }", &[("if", Magenta), ("1", Cyan)]);
        assert!(find("text").is_none() && find("").is_none() && find_path("a/b.weird").is_none());
        assert_eq!(find_path("/x/y.RS").unwrap().names[0], "rust");
    }

    #[test]
    fn what_has_no_end_does_not_swallow_the_rest() {
        let get = |l: &str, s: &str, rest: &str| {
            let mut open = Open::No;
            let v = colour(find(l).unwrap(), s, &mut open, Some(rest));
            (v.last().unwrap().2, open)
        };
        assert_eq!(get("sh", "echo don't", "ls\nps"), (PLAIN, Open::No));
        assert_eq!(get("sh", "echo 'a", "b'\nps"), (TEXT, Open::Text(1)));
        assert_eq!(get("py", "it's x", ""), (PLAIN, Open::No));
        assert_eq!(get("js", "a `b", "c"), (PLAIN, Open::No));
        assert_eq!(get("c", "/* a", "never closed").1, Open::Comment);
        assert_eq!(find("c").unwrap().opening(" * the end\n */\nint x; /* y */"), Open::Comment);
        assert_eq!(find("py").unwrap().opening("some words of a text here\n\"\"\"\nx = 1"), Open::Text(0));
        assert_eq!(find("py").unwrap().opening("x = 1\ny = f(x)\n\"\"\"\nsome words of a text here"), Open::No);
        // the middle of a comment, and a product over two lines
        assert_eq!(get("java", "     * Gets the size of it", "x").0, COMMENT);
        assert_eq!(get("c", "    * width;", "x").0, PLAIN);
        let mut open = Open::Text(1);
        colour(find("js").unwrap(), "x = 1", &mut open, None);
        assert_eq!(open, Open::No);
        assert_eq!(find("12:40:src/main.rs").unwrap().names[0], "rust");
    }

    #[test]
    fn any_line_is_covered() {
        let bits = ["'", "\"", "\\", "é", "日", "/*", "*/", "<", ">", "$", "#", "\"\"\"", "`", "[[", "a", "1", " ", "--", "%", "{-", "\u{301}"];
        let mut seed = 7u32;
        for l in LANGS {
            let mut open = Open::No;
            for _ in 0..2000 {
                let s: String = (0..8)
                    .map(|_| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        bits[(seed >> 9) as usize % bits.len()]
                    })
                    .collect();
                let v = colour(l, &s, &mut open, (seed & 1 == 0).then_some("x \"\"\" */"));
                assert_eq!(v.iter().map(|p| &s[p.0..p.1]).collect::<String>(), s);
            }
        }
    }
}
