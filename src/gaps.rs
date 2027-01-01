//! `llamatop gaps`: formats texts again, from the text log or from the session files of agents,
//! and lists where that probably went wrong.
//!
//! The same text always looks the same, so nothing had to be written down while it was shown, and
//! a new version can be tried on everything there is.

use crate::code;
use crate::format::{By, Formatter, Gap, Mode, Room, fences};
use crate::guess;
use crate::textlog;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};

const HELP: &str = "\
llamatop gaps - look for mistakes in how the Live tab shows texts

  llamatop gaps [OPTIONS] [PATH...]

Without a PATH it reads the text log (llamatop log on). A PATH is a session file of an agent
(.jsonl of oh-my-pi, Pi or Claude Code), or a folder with such files.

  --show KIND        examples of this kind, such as code or language
  -n NUMBER          that many examples (default 20)
  --width COLUMNS    width of the text (default 100)
  --save FILE        write down how each text looks, without the text itself
  --against FILE     what is different from then, as after an update of llamatop";

/// Every kind, in the order of the list, and what it means.
const KINDS: [(&str, &str); 11] = [
    ("marks", "marks of a chat template in the text"),
    ("call", "tool calls that cannot be read"),
    ("language", "code in a language that is not known"),
    ("code", "looks like code, shown as text"),
    ("words", "looks like words, shown as code"),
    ("styles", "marks of Markdown or formulas left in the text"),
    ("end", "looks different once the answer is finished"),
    ("guess", "the language would be guessed wrong without its name"),
    ("wide", "wider than the window"),
    ("long", "too long to be formatted"),
    ("slow", "takes more than 50 ms"),
];

fn kind(g: Gap) -> &'static str {
    match g {
        Gap::Code => "code",
        Gap::Words => "words",
        Gap::Lang => "language",
        Gap::Marks => "marks",
        Gap::Styles => "styles",
        Gap::Call => "call",
        Gap::Long => "long",
    }
}

/// One text, as the Live tab gets it.
struct Item {
    role: String,
    text: String,
    /// the model wrote it in this request
    out: bool,
    /// of the file that it shows
    path: Option<String>,
    from: Arc<str>,
}

struct Found {
    kind: &'static str,
    /// what these have in common
    what: String,
    line: usize,
    text: String,
}

struct Looked {
    key: u64,
    looks: u64,
    lines: usize,
    bytes: usize,
    from: Arc<str>,
    found: Vec<Found>,
}

/// Always the same, in every version.
fn hash(h: u64, b: &[u8]) -> u64 {
    b.iter().fold(h, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3))
}
const SEED: u64 = 0xcbf2_9ce4_8422_2325;

fn look(i: &Item, w: usize) -> Looked {
    let mode = match i.role.as_str() {
        "tool call" => Mode::Call,
        _ if i.out => Mode::Markdown,
        r => Mode::of(r, &i.text),
    };
    let t = std::time::Instant::now();
    let text = &i.text;
    let mut f = Formatter::new(mode, Room { w, wrap: false, ..Room::default() });
    f.path = i.path.clone();
    // as it was just before its end
    let before: Option<Vec<(String, &str)>> = i.out.then(|| {
        f.update(text, true);
        f.rows.iter().map(|r| (r.plain(text), r.why.what)).collect()
    });
    let t = if before.is_some() { std::time::Instant::now() } else { t };
    f.update(text, false);
    let ms = t.elapsed().as_millis();
    let line_of = |at: usize| text.as_bytes()[..at.min(text.len())].iter().filter(|b| **b == b'\n').count() + 1;
    let mut out = Looked {
        key: hash(hash(SEED, i.role.as_bytes()), text.as_bytes()),
        looks: SEED,
        lines: line_of(text.len()),
        bytes: text.len(),
        from: i.from.clone(),
        found: vec![],
    };
    let mut add = |kind, what: String, at: usize, s: &str| {
        let s: String = s.trim().chars().take(240).collect();
        out.found.push(Found { kind, what, line: line_of(at), text: s });
    };
    let mut last = None;
    for (n, r) in f.rows.iter().enumerate() {
        let s = r.plain(text);
        out.looks = hash(hash(out.looks, s.as_bytes()), r.why.words().as_bytes());
        if r.slides.is_none() && r.pic.is_none() && r.width(text) > w {
            add("wide", r.why.what.into(), r.at, &s);
        }
        let Some(g) = r.gap(text, mode) else {
            last = None;
            continue;
        };
        // a line that takes several rows, or a block without a language, counts once
        let at = match g {
            Gap::Lang | Gap::Long => usize::MAX,
            _ if matches!(mode, Mode::Call | Mode::Json) => r.at,
            _ => text[..code::floor(text, r.at)].rfind('\n').map_or(0, |n| n + 1),
        };
        if last.replace((g, at)) == Some((g, at)) {
            continue;
        }
        let what = match g {
            Gap::Lang if r.why.name.by == By::Said => {
                let l = if mode == Mode::Call { s.as_str() } else { text[code::floor(text, r.at)..].lines().next().unwrap_or("") };
                format!(
                    "named {}",
                    l.trim().trim_start_matches(['`', '~', '│', '┌', '─', ' ']).split_whitespace().next().unwrap_or("").chars().take(30).collect::<String>()
                )
            }
            Gap::Lang => "no name, guess failed".to_string(),
            _ => format!("{}, {}", i.role, r.why.what),
        };
        // the code says more than the line above it
        let s = match g {
            Gap::Lang => f.rows[n..].iter().map(|r| r.plain(text)).filter(|l| !l.trim_start().starts_with(['┌', '─'])).take(4).collect::<Vec<_>>().join(" ⏎ "),
            // what is around it tells why
            Gap::Code if !matches!(mode, Mode::Call | Mode::Json) => {
                let from = text[..at.min(text.len())].trim_end().rfind('\n').map_or(0, |n| n + 1);
                text[from..].lines().filter(|l| !l.trim().is_empty()).take(3).map(|l| l.chars().take(70).collect::<String>()).collect::<Vec<_>>().join(" ⏎ ")
            }
            _ => s,
        };
        add(kind(g), what, r.at, &s);
    }
    if mode == Mode::Call && !reads(text) {
        add("call", "the JSON of the arguments has a mistake".into(), 0, text);
    }
    if let Some(b) = before {
        let now = f.rows.iter().map(|r| (r.plain(text), r.why.what)).collect::<Vec<_>>();
        // the rows at the end can always change
        if let Some(n) = b.iter().zip(&now).position(|(a, b)| a != b).or((b.len() != now.len()).then_some(b.len().min(now.len())))
            && n + 2 < b.len().max(now.len())
        {
            let name = |v: &[(String, &str)]| v.get(n).map_or("nothing".to_string(), |r| r.1.to_string());
            add("end", format!("{} → {}", name(&b), name(&now)), f.rows.get(n).map_or(0, |r| r.at), now.get(n).map_or("", |r| &r.0));
        }
    }
    if mode == Mode::Markdown {
        let mut v = fences(text);
        while let Some((a, name)) = v.next() {
            let Some((b, _)) = v.next() else { break };
            let body = text[a..b].split_once('\n').map_or("", |x| x.1);
            let (Some(said), true) = (code::named(name), body.lines().count() > 2) else { continue };
            let g = guess::lang(body);
            if g.is_none_or(|g| g.0.name() != said.0.name()) {
                add(
                    "guess",
                    format!("{} taken for {}", said.0.name(), g.map_or("text", |g| if g.1 == "?" { "no language" } else { g.1 })),
                    a,
                    body.lines().next().unwrap_or(""),
                );
            }
        }
    }
    if ms > 50 {
        add("slow", format!("{}, {} ms or more", i.role, ms.next_power_of_two() / 2), 0, text.lines().next().unwrap_or(""));
    }
    out
}

/// Are the arguments of a call JSON, if they look like it?
fn reads(text: &str) -> bool {
    let Some(n) = text.find(['{', '<']).filter(|n| text[*n..].starts_with('{') && !text[..*n].contains('\n')) else { return true };
    serde_json::Deserializer::from_str(&text[n..]).into_iter::<Value>().next().is_none_or(|v| v.is_ok())
}

/// The file that a call is about.
fn path_of(call: &str) -> Option<String> {
    let v: Value = serde_json::from_str(&call[call.find('{')?..]).ok()?;
    ["path", "file_path", "filePath", "filepath", "target_file", "file"].iter().find_map(|k| v[*k].as_str()).map(String::from)
}

fn from_log(dir: &Path, send: &dyn Fn(Item)) {
    // paths of the calls, by the number of the message
    let mut calls: HashMap<u64, Option<String>> = HashMap::new();
    let mut tools: HashSet<u64> = HashSet::new();
    textlog::read(dir, |s| {
        let at = s.meta.at as f64 / 1000.0;
        let from: Arc<str> =
            format!("{} {} {} {}", crate::ui::day(at), crate::ui::clock(at), s.meta.harness, s.meta.session.chars().take(8).collect::<String>()).into();
        for t in &s.new {
            match t.role.as_str() {
                "tool call" => _ = calls.insert(t.id, path_of(&t.text)),
                "tool" => _ = tools.insert(t.id),
                _ => {}
            }
        }
        let mut paths = HashMap::new();
        let mut open = std::collections::VecDeque::new();
        for id in &s.prompt {
            if let Some(p) = calls.get(id) {
                open.push_back(p);
            } else if tools.contains(id) {
                paths.insert(*id, open.pop_front().cloned().flatten());
            } else {
                open.clear();
            }
        }
        let out: HashSet<u64> = s.out.iter().copied().collect();
        for t in s.new {
            send(Item { out: out.contains(&t.id), path: paths.remove(&t.id).flatten(), role: t.role, text: t.text, from: from.clone() });
        }
    });
}

/// The messages in the session file of an agent.
fn from_file(p: &Path, send: &dyn Fn(Item)) {
    let Ok(f) = std::fs::File::open(p) else { return };
    let name: Arc<str> =
        p.file_stem().map_or("".into(), |n| n.to_string_lossy().chars().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<String>()).into();
    let mut paths: HashMap<String, String> = HashMap::new();
    for l in BufReader::new(f).lines().map_while(io::Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        let m = &v["message"];
        let Some(role) = m["role"].as_str() else { continue };
        let give = |role: &str, text: String, path: Option<String>| {
            let text = crate::tap::clean(text.trim_matches('\n'));
            if !text.is_empty() {
                send(Item { role: role.into(), text, out: ["assistant", "thinking", "tool call"].contains(&role), path, from: name.clone() });
            }
        };
        let id = |v: &Value| ["toolCallId", "tool_use_id", "id"].iter().find_map(|k| v[*k].as_str()).unwrap_or("").to_string();
        let role = if role == "toolResult" { "tool" } else { role };
        let of_result = (role == "tool").then(|| paths.get(&id(m)).cloned()).flatten();
        let one = [m["content"].clone()];
        for b in m["content"].as_array().map_or(&one[..], |a| a) {
            match b["type"].as_str().unwrap_or("text") {
                "thinking" => give("thinking", crate::tap::text_of(&b["thinking"]), None),
                "toolCall" | "tool_use" => {
                    let s = crate::tap::text_of(b);
                    if let Some(p) = path_of(&s) {
                        paths.insert(id(b), p);
                    }
                    give("tool call", s, None);
                }
                "tool_result" => give("tool", crate::tap::text_of(&b["content"]), paths.get(&id(b)).cloned()),
                "text" => give(role, crate::tap::text_of(b), of_result.clone()),
                _ => {}
            }
        }
    }
}

fn sessions(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_dir() {
        let mut v: Vec<PathBuf> =
            std::fs::read_dir(p).into_iter().flatten().flatten().filter(|e| !e.file_type().is_ok_and(|t| t.is_symlink())).map(|e| e.path()).collect();
        v.sort();
        v.iter().filter(|p| p.is_dir() || p.extension().is_some_and(|e| e == "jsonl")).for_each(|p| sessions(p, out));
    } else {
        out.push(p.to_path_buf());
    }
}

#[derive(Default)]
struct Opts {
    show: Option<String>,
    n: usize,
    w: usize,
    save: Option<PathBuf>,
    against: Option<PathBuf>,
    paths: Vec<PathBuf>,
}

pub fn command(args: &[String]) -> Result<(), String> {
    let mut o = Opts { n: 20, w: 100, ..Default::default() };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{HELP}");
                println!("\nKinds:");
                KINDS.iter().for_each(|(k, s)| println!("  {k:<10} {s}"));
                return Ok(());
            }
            "--show" => o.show = Some(val()?).filter(|k| KINDS.iter().any(|x| x.0 == k)).ok_or("--show needs a kind: see --help").map(Some)?,
            "-n" => o.n = val()?.parse().map_err(|_| "-n needs a number")?,
            "--width" => o.w = val()?.parse().ok().filter(|w| (20..=1000).contains(w)).ok_or("--width must be between 20 and 1000")?,
            "--save" => o.save = Some(val()?.into()),
            "--against" => o.against = Some(val()?.into()),
            _ if a.starts_with('-') => return Err(format!("unknown option {a} (see llamatop gaps --help)")),
            _ => o.paths.push(a.into()),
        }
    }
    let old = o.against.as_deref().map(|p| load(p).map_err(|e| format!("{}: {e}", p.display()))).transpose()?;
    let dir = textlog::folder().ok_or("HOME is not set")?;
    if o.paths.is_empty() && textlog::files(&dir).is_empty() {
        return Err("the text log is empty. Switch it on with `llamatop log on`, or name session files of an agent".into());
    }
    if let Some(p) = o.paths.iter().find(|p| !p.exists()) {
        return Err(format!("{} does not exist", p.display()));
    }
    let v = run(&dir, &o.paths, o.w);
    if let Some(p) = &o.save {
        save(p, &v).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let s = report(&v, &o, old.as_ref());
    match io::stdout().write_all(s.as_bytes()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.to_string()),
        _ => Ok(()),
    }
}

fn run(dir: &Path, paths: &[PathBuf], w: usize) -> Vec<Looked> {
    // half of the computer, and behind all others. SAFETY: numbers only
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) };
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 12);
    let (tx, rx): (SyncSender<(usize, Item)>, Receiver<_>) = sync_channel(64);
    let rx = Mutex::new(rx);
    let mut v: Vec<(usize, Looked)> = std::thread::scope(|s| {
        let work = || {
            let mut out = vec![];
            loop {
                let Ok((n, i)) = rx.lock().unwrap().recv() else { return out };
                out.push((n, look(&i, w)));
            }
        };
        let all: Vec<_> = (0..cores).map(|_| s.spawn(work)).collect();
        let seen = std::cell::RefCell::new(HashSet::new());
        let n = std::cell::Cell::new(0);
        let send = |i: Item| {
            // the same text with another path can look different
            if seen.borrow_mut().insert(crate::tap::key_of(&(i.role.clone() + i.path.as_deref().unwrap_or(""), i.text.clone()))) {
                n.set(n.get() + 1);
                let _ = tx.send((n.get(), i));
            }
        };
        if paths.is_empty() {
            from_log(dir, &send);
        } else {
            let mut files = vec![];
            paths.iter().for_each(|p| sessions(p, &mut files));
            files.iter().for_each(|p| from_file(p, &send));
        }
        drop(tx);
        all.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
    });
    v.sort_by_key(|r| r.0);
    v.into_iter().map(|r| r.1).collect()
}

/// How a text looked, and how many gaps of each kind it had.
type Look = (u64, HashMap<String, u64>);
type Old = HashMap<u64, Look>;

fn counts(r: &Looked) -> HashMap<String, u64> {
    let mut m = HashMap::new();
    // how long it takes is another number each time
    r.found.iter().filter(|f| f.kind != "slow").for_each(|f| *m.entry(f.kind.to_string()).or_default() += 1);
    m
}

fn save(p: &Path, v: &[Looked]) -> io::Result<()> {
    let mut f = io::BufWriter::new(std::fs::File::create(p)?);
    for r in v {
        writeln!(f, "{}", json!([r.key, r.looks, counts(r)]))?;
    }
    f.flush()
}

fn load(p: &Path) -> io::Result<Old> {
    let mut m = HashMap::new();
    for l in BufReader::new(std::fs::File::open(p)?).lines() {
        let v: Value = serde_json::from_str(&l?)?;
        let n = v[2].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_u64().unwrap_or(0))).collect();
        m.insert(v[0].as_u64().unwrap_or(0), (v[1].as_u64().unwrap_or(0), n));
    }
    Ok(m)
}

fn report(v: &[Looked], o: &Opts, old: Option<&Old>) -> String {
    let n = |n: usize| crate::ui::count(n as u64);
    let mut out = format!("{} texts, {} lines, {}\n", n(v.len()), n(v.iter().map(|r| r.lines).sum()), textlog::bytes(v.iter().map(|r| r.bytes as u64).sum()));
    let old = old.map(|old| {
        let same: Vec<(&Looked, &Look)> = v.iter().filter_map(|r| Some((r, old.get(&r.key)?))).collect();
        let other = same.iter().filter(|(r, x)| r.looks != x.0).count();
        out.push_str(&format!("{} of them were there before, {} look different now\n", n(same.len()), n(other)));
        same
    });
    let now = |k: &str, r: &Looked| r.found.iter().filter(|f| f.kind == k).count() as u64;
    if let Some(k) = &o.show {
        // after an update only the new ones matter
        let had: HashMap<u64, u64> = old.iter().flatten().map(|(r, x)| (r.key, x.1.get(k).copied().unwrap_or(0))).collect();
        // not all from one text
        let all: Vec<(&Looked, &Found)> = v
            .iter()
            .filter(|r| had.get(&r.key).is_none_or(|n| now(k, r) > *n))
            .flat_map(|r| r.found.iter().filter(|f| f.kind == k).take(3).map(move |f| (r, f)))
            .collect();
        // and from everywhere, not only from the oldest
        for i in 0..o.n.min(all.len()) {
            let (r, f) = all[i * all.len() / o.n.min(all.len())];
            out.push_str(&format!("\n{}, line {} ({})\n  {}\n", r.from, f.line, f.what, f.text));
        }
        return out;
    }
    for (k, words) in KINDS {
        let mut groups: HashMap<&str, (usize, &Found)> = HashMap::new();
        let (mut all, mut texts) = (0, 0);
        for r in v {
            let mut some = false;
            for f in r.found.iter().filter(|f| f.kind == k) {
                all += 1;
                some = true;
                groups.entry(&f.what).or_insert((0, f)).0 += 1;
            }
            texts += some as usize;
        }
        let change = old.as_ref().filter(|_| k != "slow").map(|s| {
            let (mut more, mut less) = (0, 0);
            for (r, x) in s {
                let (a, b) = (x.1.get(k).copied().unwrap_or(0), now(k, r));
                more += b.saturating_sub(a);
                less += a.saturating_sub(b);
            }
            if more + less == 0 { String::new() } else { format!("  (+{more} -{less})") }
        });
        out.push_str(&format!(
            "\n{k:<9} {:>6}  {words}{}{}\n",
            n(all),
            if all > 0 { format!(", in {} texts", n(texts)) } else { String::new() },
            change.unwrap_or_default()
        ));
        let mut g: Vec<_> = groups.into_iter().collect();
        g.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
        for (what, (c, f)) in g.iter().take(6) {
            let s: String = f.text.chars().take(60).collect();
            out.push_str(&format!("          {:>6}  {what:<38} {s}\n", n(*c)));
        }
        if g.len() > 6 {
            out.push_str(&format!("                  and {} other groups\n", g.len() - 6));
        }
    }
    out.push_str("\nExamples: llamatop gaps --show KIND\n");
    out
}

/// The messages of each session below `p`.
#[cfg(test)]
pub fn conversations(p: &Path, f: &mut dyn FnMut(Vec<(String, String)>)) {
    let mut files = vec![];
    sessions(p, &mut files);
    for p in files {
        let v = std::cell::RefCell::new(vec![]);
        from_file(&p, &|i| v.borrow_mut().push((i.role, i.text)));
        f(v.into_inner());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(role: &str, text: &str, out: bool) -> Vec<&'static str> {
        let i = Item { role: role.into(), text: text.into(), out, path: None, from: "".into() };
        look(&i, 80).found.iter().map(|f| f.kind).collect()
    }

    #[test]
    fn finds_what_went_wrong() {
        for (role, text, out, want) in [
            ("assistant", "All is fine here.\n\n```rust\nfn main() {}\n```\nAnd `<|im_end|>` is a mark.", true, &[][..]),
            ("assistant", "It ends with <|im_end|> here", true, &["marks"]),
            ("assistant", "```foolang\nx\n```", true, &["language"]),
            ("tool call", "write {\"path\": \"a\", \"n\": }", true, &["call"]),
            ("tool call", "write {\"path\": \"a\", \"n\": 1}", true, &[]),
            ("assistant", "Some words first, as a text.\nlet x = 5;\nAnd more words after that.", true, &["code"]),
            ("assistant", "```rust\na:\n  - b\n  - c\n  - d\n```", true, &["guess"]),
        ] {
            assert_eq!(kinds(role, text, out), want, "{text}");
        }
    }

    #[test]
    fn what_is_different() {
        let of = |text: &str| look(&Item { role: "assistant".into(), text: text.into(), out: true, path: None, from: "s".into() }, 80);
        let v = vec![of("It ends with <|im_end|> here"), of("fine")];
        let p = std::env::temp_dir().join(format!("llamatop-gaps-{}", std::process::id()));
        save(&p, &v).unwrap();
        let mut old = load(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        let o = Opts { n: 9, w: 80, ..Default::default() };
        assert!(report(&v, &o, Some(&old)).contains("2 of them were there before, 0 look different"));
        *old.get_mut(&v[0].key).unwrap() = (1, HashMap::new());
        let s = report(&v, &o, Some(&old));
        assert!(s.contains("1 look different") && s.contains("(+1 -0)"), "{s}");
        let s = report(&v, &Opts { show: Some("marks".into()), ..o }, Some(&old));
        assert!(s.contains("s, line 1 (assistant, text)\n  It ends"), "{s}");
    }
}
