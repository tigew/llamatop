//! The speed of every request, kept in a file so that models and settings can be compared later.
//! Only numbers, settings, and the name of the program with the id of its session are written, never text.

use crate::logs::Req;
use crate::server::{self, Info};
use crate::tree::{Item, Pick, State, Tree};
use crate::who::Who;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

/// a longer file loses its older half
const MOST: u64 = 16 << 20;
/// flags that say nothing about the speed
const DULL: &[&str] = &[
    "-m",
    "--model",
    "-hf",
    "-hfr",
    "--hf-repo",
    "-hff",
    "--hf-file",
    "-mu",
    "--model-url",
    "-a",
    "--alias",
    "--host",
    "--port",
    "--shard",
    "--mmproj",
    "--path",
    "--slots",
    "--no-slots",
    "--metrics",
    "--props",
    "--log-file",
    "--log-colors",
    "--log-verbosity",
    "-lv",
    "-v",
    "--verbose",
    "--cache-disk",
    "--slot-save-path",
    "--chat-template-file",
    "--ssl-key-file",
    "--ssl-cert-file",
    "--no-webui",
];

/// A model with its settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Setup {
    pub model: String,
    pub build: String,
    pub flags: Vec<String>,
}

impl Setup {
    pub fn of(info: &Info, props: &Value, model: String) -> Self {
        let mut flags: Vec<String> = vec![];
        let base = |v: &str| v.rsplit('/').next().unwrap_or(v).to_string();
        // an alias can stand for any file
        if let Some(f) = server::arg(&info.args, &["-m", "--model"]).map(|f| base(&crate::logs::sanitize(f))).filter(|f| f.trim_end_matches(".gguf") != model) {
            flags.push(f);
        }
        let args = crate::ui::flags(info.args.get(1..).unwrap_or(&[]));
        let env = info
            .env
            .iter()
            .filter(|e| e.0.starts_with("LLAMA_ARG_") && !server::is_secret(&e.0))
            .map(|(k, v)| (crate::logs::sanitize(k), crate::logs::sanitize(v)));
        for (k, v) in args.into_iter().chain(env) {
            if DULL.contains(&k.as_str()) || v == "(hidden)" || ["LLAMA_ARG_MODEL", "LLAMA_ARG_ALIAS", "LLAMA_ARG_HOST", "LLAMA_ARG_PORT"].contains(&k.as_str())
            {
                continue;
            }
            // paths are nobody's business
            let v: Vec<String> = v.split(' ').map(base).collect();
            flags.push(format!("{k} {}", v.join(" ")).trim().to_string());
        }
        Setup { model, build: crate::logs::sanitize(props["build_info"].as_str().unwrap_or("")), flags }
    }

    fn id(&self) -> String {
        let mut h = std::hash::DefaultHasher::new();
        (&self.model, &self.build, &self.flags).hash(&mut h);
        format!("{:016x}", h.finish())
    }
}

/// All requests with one setup.
#[derive(Clone, Debug, Default)]
pub struct Group {
    pub setup: Setup,
    pub requests: u64,
    pub first: f64,
    pub last: f64,
    read: (u64, f64),
    wrote: (u64, f64),
    pub cached: u64,
    pub all_read: u64,
    pub drafts: (u64, u64),
    /// tokens in the context at the end of the largest request
    pub largest: u64,
}

impl Group {
    pub fn written(&self) -> u64 {
        self.wrote.0
    }
    pub fn read_tps(&self) -> Option<f64> {
        (self.read.1 > 0.0).then(|| self.read.0 as f64 * 1000.0 / self.read.1)
    }
    pub fn write_tps(&self) -> Option<f64> {
        (self.wrote.1 > 0.0).then(|| self.wrote.0 as f64 * 1000.0 / self.wrote.1)
    }

    fn add(&mut self, r: &Rec) {
        self.first = if self.requests == 0 { r.at } else { self.first.min(r.at) };
        self.last = self.last.max(r.at);
        self.requests += 1;
        // a handful of tokens says nothing about the speed
        if r.read.0 >= 100 {
            self.read = (self.read.0 + r.read.0, self.read.1 + r.read.1);
        }
        if r.wrote.0 >= 20 {
            self.wrote = (self.wrote.0 + r.wrote.0, self.wrote.1 + r.wrote.1);
        }
        // without the cached part it is not known
        if let Some(c) = r.cached {
            self.largest = self.largest.max(c + r.read.0 + r.wrote.0);
        }
        self.cached += r.cached.unwrap_or(0);
        self.all_read += r.read.0;
        self.drafts = (self.drafts.0 + r.drafts.0, self.drafts.1 + r.drafts.1);
    }
}

/// A finished request.
struct Rec {
    setup: String,
    at: f64,
    cached: Option<u64>,
    read: (u64, f64),
    wrote: (u64, f64),
    /// accepted and all
    drafts: (u64, u64),
}

impl Rec {
    fn of(setup: String, at: f64, r: &Req) -> Self {
        Rec { setup, at, cached: r.cached, read: (r.prompt_tok, r.prompt_ms), wrote: (r.gen_tok, r.gen_ms), drafts: (r.accepted, r.drafted) }
    }
}

#[derive(Default)]
pub struct History {
    path: Option<PathBuf>,
    setups: HashMap<String, Setup>,
    /// By (server, task): the log of a server is read again by each start of llamatop. A server is
    /// its process id and start tick, which do not come together again.
    done: HashMap<(String, i64), Rec>,
    /// who sent them, which is known later than the numbers
    whose: HashMap<(String, i64), Who>,
    pub note: Option<String>,
}

pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME").filter(|p| !p.is_empty()).map(PathBuf::from);
    Some(base.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))?.join("llamatop/history.jsonl"))
}

impl History {
    /// Without a path it only lasts as long as the program. Without `write` the file stays as it is.
    pub fn open(path: Option<PathBuf>, write: bool) -> Self {
        let mut h = History { path, ..Default::default() };
        if let Some(p) = h.path.clone()
            && let Err(e) = h.load(&p)
        {
            h.note = Some(format!("{}: {e}", p.display()));
            // do not write to what could not be read
            h.path = None;
        }
        h.path = h.path.filter(|_| write);
        h
    }

    fn load(&mut self, p: &PathBuf) -> io::Result<()> {
        let f = match fs::File::open(p) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if f.metadata()?.len() > MOST {
            shorten(p)?;
            return self.load(p);
        }
        let mut r = BufReader::new(f);
        let mut line = vec![];
        while r.read_until(b'\n', &mut line)? > 0 {
            // a line that was cut off by a crash is left out
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                self.take(&v);
            }
            line.clear();
        }
        Ok(())
    }

    fn take(&mut self, v: &Value) {
        let text = |v: &Value| crate::logs::sanitize(v.as_str().unwrap_or(""));
        let id = text(&v["s"]);
        if v["model"].is_string() {
            let flags = v["flags"].as_array().into_iter().flatten().map(text).collect();
            self.setups.insert(id, Setup { model: text(&v["model"]), build: text(&v["build"]), flags });
            return;
        }
        let (at, server, task) = (v["t"].as_f64().unwrap_or(0.0), text(&v["k"]), v["n"].as_i64().unwrap_or(-1));
        if v["w"].is_array() {
            let who = Who {
                place: crate::far::place_in(&server).to_string(),
                harness: text(&v["w"][0]),
                id: text(&v["w"][1]),
                parent: Some(text(&v["w"][2])).filter(|p| !p.is_empty()),
            };
            self.whose.insert((server, task), who);
            return;
        }
        if at <= 0.0 {
            return;
        }
        let n = |k: &str, i: usize| v[k][i].as_u64().unwrap_or(0);
        let ms = |k: &str| v[k][1].as_f64().unwrap_or(0.0).max(0.0);
        let r = Req {
            prompt_tok: n("p", 0),
            prompt_ms: ms("p"),
            gen_tok: n("g", 0),
            gen_ms: ms("g"),
            cached: v["c"].as_u64(),
            accepted: n("d", 0),
            drafted: n("d", 1),
            ..Default::default()
        };
        self.done.entry((server, task)).or_insert_with(|| Rec::of(id, at, &r));
    }

    pub fn add(&mut self, server: &str, setup: &Setup, reqs: &[Req]) {
        let id = setup.id();
        let mut out = String::new();
        if !self.setups.contains_key(&id) {
            out = json!({"s": id, "model": setup.model, "build": setup.build, "flags": setup.flags}).to_string() + "\n";
        }
        let mut some = false;
        for r in reqs {
            let at = r.end.unwrap_or(r.start);
            if r.gen_tok + r.prompt_tok == 0 || self.done.contains_key(&(server.to_string(), r.task)) {
                continue;
            }
            some = true;
            self.setups.entry(id.clone()).or_insert_with(|| setup.clone());
            self.done.insert((server.to_string(), r.task), Rec::of(id.clone(), at, r));
            let round = |x: f64| (x * 10.0).round() / 10.0;
            let v = json!({"t": at.round(), "k": server, "n": r.task, "s": id, "p": [r.prompt_tok, round(r.prompt_ms)], "c": r.cached, "g": [r.gen_tok, round(r.gen_ms)], "d": [r.accepted, r.drafted]});
            out.push_str(&format!("{v}\n"));
        }
        if some {
            self.write(&out);
        }
    }

    fn write(&mut self, s: &str) {
        if let Some(p) = self.path.clone()
            && let Err(e) = append(&p, s)
        {
            self.note = Some(format!("not saved: {}: {e}", p.display()));
        }
    }

    /// Whose requests they were: (server, task).
    pub fn tell(&mut self, senders: Vec<(String, i64, Who)>) {
        let mut out = String::new();
        for (server, task, mut w) in senders {
            // all servers of this machine are one here, as their addresses come and go
            w.place = crate::far::place_in(&server).to_string();
            out.push_str(&format!("{}\n", json!({"k": server, "n": task, "w": [w.harness, w.id, w.parent]})));
            self.whose.insert((server, task), w);
        }
        if !out.is_empty() {
            self.write(&out);
        }
    }

    /// Without the requests from before their senders were kept.
    pub fn tree(&self) -> Tree {
        let mut v: Vec<(&Who, &Rec)> = self.whose.iter().filter_map(|(k, w)| Some((w, self.done.get(k)?))).collect();
        v.sort_by(|a, b| a.1.at.total_cmp(&b.1.at));
        Tree::new(v.into_iter().map(|(who, r)| {
            let start = r.at - (r.read.1 + r.wrote.1) / 1000.0;
            Item { who, title: "", rank: 0, start, end: r.at, state: State::Idle }
        }))
    }

    /// The servers that it knows.
    pub fn places(&self) -> Vec<String> {
        let mut v: Vec<String> = self.done.keys().map(|k| crate::far::place_in(&k.0).to_string()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// Of a part of the tree. The last used one first.
    pub fn groups(&self, tree: &Tree, pick: &Pick) -> Vec<Group> {
        let mut m: HashMap<&str, Group> = HashMap::new();
        for (k, r) in &self.done {
            let all = match pick {
                Pick::All => true,
                Pick::Server(p) => p == crate::far::place_in(&k.0),
                _ => false,
            };
            if all || self.whose.get(k).is_some_and(|w| tree.covers(pick, w)) {
                m.entry(&r.setup).or_default().add(r);
            }
        }
        let setup = |id: &str| self.setups.get(id).cloned().unwrap_or_default();
        let mut v: Vec<Group> = m.into_iter().map(|(id, g)| Group { setup: setup(id), ..g }).collect();
        v.sort_by(|a, b| b.last.total_cmp(&a.last));
        v
    }

    pub fn place(&self) -> String {
        self.path.as_ref().map_or("not saved to a file".into(), |p| crate::save::short(p))
    }
}

fn append(p: &PathBuf, s: &str) -> io::Result<()> {
    if let Some(d) = p.parent() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    // in one piece, as another llamatop may write too
    fs::OpenOptions::new().append(true).create(true).mode(0o600).open(p)?.write_all(s.as_bytes())
}

/// Keeps the setups and the newer half of the requests.
fn shorten(p: &PathBuf) -> io::Result<()> {
    let text = fs::read(p)?;
    let lines: Vec<&[u8]> = text.split_inclusive(|&b| b == b'\n').collect();
    let setup = |l: &[u8]| serde_json::from_slice::<Value>(l).is_ok_and(|v| v["model"].is_string());
    let half = lines.len() / 2;
    let kept: Vec<u8> = lines.iter().enumerate().filter(|(i, l)| *i >= half || setup(l)).flat_map(|(_, l)| l.iter().copied()).collect();
    if kept.len() as u64 > MOST {
        return Err(io::Error::other("it is too large"));
    }
    let new = p.with_extension("new");
    fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?.write_all(&kept)?;
    fs::rename(new, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(task: i64, end: f64, tps: f64) -> Req {
        Req {
            task,
            start: end - 1.0,
            end: Some(end),
            prompt_tok: 1000,
            prompt_ms: 500.0,
            gen_tok: 100,
            gen_ms: 100_000.0 / tps,
            cached: Some(3000),
            ..Default::default()
        }
    }

    #[test]
    fn lasts_and_counts_once() {
        let d = std::env::temp_dir().join(format!("llamatop-history-{}", std::process::id()));
        let p = d.join("a/history.jsonl");
        let (a, b) = (Setup { model: "A".into(), ..Default::default() }, Setup { model: "A".into(), flags: vec!["-c 9".into()], ..Default::default() });
        let mut h = History::open(Some(p.clone()), true);
        h.add("1@2", &a, &[req(1, 1000.0, 50.0), req(2, 1010.0, 50.0)]);
        h.add("1@2", &a, &[req(2, 1010.4, 50.0)]);
        h.add("3@4", &b, &[req(1, 2000.0, 20.0)]);
        h.add("1@5", &a, &[req(1, 90_000.0, 50.0)]);
        let who = |id: &str, parent: Option<&str>| Who { harness: "X".into(), id: id.into(), parent: parent.map(String::from), ..Default::default() };
        // one is told before its numbers are there
        h.tell(vec![("1@2".into(), 1, who("s", None)), ("3@4".into(), 1, who("c", Some("s"))), ("9@9".into(), 1, who("t", None))]);
        // something broken in the file does no harm
        append(&p, "{\"t\":1,\"k\"\nnull\n[]\n{\"t\":5,\"s\":3,\"p\":7}\n").unwrap();
        for _ in 0..2 {
            h = History::open(Some(p.clone()), true);
            h.add("1@2", &a, &[req(2, 1010.0, 50.0)]);
            let g = h.groups(&Tree::default(), &Pick::All);
            let g: Vec<_> = g.iter().filter(|g| !g.setup.model.is_empty()).collect();
            assert_eq!(
                g.iter().map(|g| (g.requests, g.write_tps().unwrap().round(), g.read_tps())).collect::<Vec<_>>(),
                [(3, 50.0, Some(2000.0)), (1, 20.0, Some(2000.0))]
            );
            assert_eq!((g[1].setup.clone(), h.note.clone()), (b.clone(), None));
        }
        let part = |p: Pick| h.groups(&h.tree(), &p).iter().map(|g| g.requests).collect::<Vec<_>>();
        assert_eq!(
            (part(Pick::Harness("".into(), "X".into())), part(Pick::Only("".into(), "s".into())), part(Pick::Node("".into(), "c".into()))),
            (vec![1, 1], vec![1], vec![1])
        );
        let n = h.groups(&Tree::default(), &Pick::All).iter().map(|g| g.requests).sum::<u64>();
        shorten(&p).unwrap();
        h = History::open(Some(p), true);
        assert!(h.groups(&Tree::default(), &Pick::All).iter().map(|g| g.requests).sum::<u64>() < n && h.setups[&b.id()] == b);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn settings_without_secrets_and_paths() {
        let args =
            "llama-server -m /home/me/w/File-Q4.gguf --alias nice --api-key hunter2 -c 4096 -ngl 99 --host 1.2.3.4 --lora /home/me/l.gguf --temp 1".split(' ');
        let info = Info {
            args: args.map(String::from).collect(),
            env: vec![("LLAMA_ARG_THREADS".into(), "4".into()), ("LLAMA_API_KEY".into(), "hunter3".into())],
            ..Default::default()
        };
        let s = Setup::of(&info, &json!({"build_info": "b1"}), "nice".into());
        assert_eq!((s.build.as_str(), s.flags.join("|").as_str()), ("b1", "File-Q4.gguf|-c 4096|-ngl 99|--lora l.gguf|--temp 1|LLAMA_ARG_THREADS 4"));
    }
}
