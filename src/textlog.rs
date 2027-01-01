//! The text log: every text that goes through the servers, kept in very little space. Off until
//! `llamatop log on`.
//!
//! Programs send the whole conversation with each request, so nearly all of the traffic is text
//! that is there already. Each message is written once and has a number; a request is a short list
//! of numbers, and mostly only says which earlier request it goes on from. How a text was
//! formatted is not written, as the same text always looks the same: `llamatop gaps` works it out.
//!
//! A file is a stream of records, compressed with zstd. `.live` files are written as the text
//! comes, quickly. When nothing works for a while they are put together into a `.pack`, which is
//! compressed as well as possible, in one piece. The numbers go on from file to file, and each file
//! says with which it begins, so the oldest can be deleted at any time.

use crate::tap::{End, Kind, Msg, Talk};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const VERSION: u64 = 1;
/// text in one pack
const PACK: u64 = 64 << 20;
/// so much text, or so many files, are worth the work of packing
const LOOSE: (u64, usize) = (8 << 20, 24);
/// text whose messages are known again after a start
const KNOWN: u64 = 512 << 20;
/// requests that a new one can go on from
const RECENT: usize = 64;
/// without any text for so long, the computer has time
const QUIET: f64 = 300.0;
const DEFAULT_MAX: u64 = 1 << 30;
/// never fill the disk
const LEAVE: u64 = 1 << 30;
/// no record is longer, so a broken file cannot ask for all the memory
const LONGEST: u64 = 256 << 20;

static OUT: OnceLock<Sender<Arc<Talk>>> = OnceLock::new();
static ON: AtomicBool = AtomicBool::new(false);
/// when a model was last at work, in seconds
static WORK: AtomicU64 = AtomicU64::new(0);
static TROUBLE: Mutex<Option<String>> = Mutex::new(None);

/// A finished request, for the log if it is on.
pub fn give(t: &Arc<Talk>) {
    if let Some(o) = OUT.get().filter(|_| ON.load(Relaxed)) {
        let _ = o.send(t.clone());
    }
}

pub fn works(now: f64) {
    WORK.store(now as u64, Relaxed);
}

/// None if it is off. Else what keeps it from being written, if anything does.
pub fn state() -> Option<Option<String>> {
    ON.load(Relaxed).then(|| TROUBLE.lock().unwrap().clone())
}

pub fn folder() -> Option<PathBuf> {
    crate::history::default_path().map(|p| p.with_file_name("text"))
}

/// Is it on, and how large may it get?
fn settings(dir: &Path) -> Option<u64> {
    let v: Value = serde_json::from_slice(&fs::read(dir.join("settings.json")).ok()?).ok()?;
    (v["on"] == true).then(|| v["max"].as_u64().unwrap_or(DEFAULT_MAX))
}

fn set(dir: &Path, on: bool, max: Option<u64>) -> io::Result<u64> {
    let old = fs::read(dir.join("settings.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let max = max.or(old.and_then(|v| v["max"].as_u64())).unwrap_or(DEFAULT_MAX);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let tmp = dir.join("settings.tmp");
    create(&tmp)?.write_all(json!({"on": on, "max": max}).to_string().as_bytes())?;
    fs::rename(&tmp, dir.join("settings.json"))?;
    Ok(max)
}

fn create(p: &Path) -> io::Result<File> {
    fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p)
}

// ---------------------------------------------------------------- records

fn put(out: &mut Vec<u8>, mut n: u64) {
    while n > 127 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn put_text(out: &mut Vec<u8>, s: &str) {
    put(out, s.len() as u64);
    out.extend(s.as_bytes());
}

fn take(b: &mut &[u8]) -> Option<u64> {
    let mut n = 0u64;
    for i in 0..10 {
        let (&x, rest) = b.split_first()?;
        *b = rest;
        n |= ((x & 127) as u64).checked_shl(i * 7)?;
        if x < 128 {
            return Some(n);
        }
    }
    None
}

fn take_text(b: &mut &[u8]) -> Option<String> {
    let n = take(b)? as usize;
    let s = b.get(..n)?;
    *b = &b[n..];
    Some(String::from_utf8_lossy(s).into_owned())
}

/// The next record of a file: its kind and its bytes. None at the end, or where a crash cut it off.
fn record(r: &mut impl Read) -> Option<(u8, Vec<u8>)> {
    let mut one = || {
        let mut b = [0];
        r.read_exact(&mut b).ok().map(|_| b[0])
    };
    let kind = one()?;
    let mut n = 0u64;
    for i in 0..10 {
        let x = one()?;
        n |= ((x & 127) as u64).checked_shl(i * 7)?;
        if x < 128 {
            break;
        }
    }
    if n > LONGEST {
        return None;
    }
    let mut b = vec![];
    (r.take(n).read_to_end(&mut b).ok()? as u64 == n).then_some((kind, b))
}

fn frame(out: &mut Vec<u8>, kind: u8, body: &[u8]) {
    out.push(kind);
    put(out, body.len() as u64);
    out.extend(body);
}

/// Begins a file: the numbers of the first message and request. Names of sessions begin anew.
fn start(msg: u64, req: u64) -> Vec<u8> {
    let (mut b, mut out) = (vec![], vec![]);
    [VERSION, msg, req].into_iter().for_each(|n| put(&mut b, n));
    frame(&mut out, b'S', &b);
    out
}

/// A request without its text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    /// milliseconds since 1970, and from there to the first word and to the end
    pub at: u64,
    pub first: u64,
    pub end: u64,
    /// 0 done, 1 cut, 2 error
    pub state: u64,
    pub error: String,
    pub harness: String,
    pub session: String,
    pub parent: String,
    pub place: String,
    /// tokens: cached, read, written
    pub tokens: [u64; 3],
}

impl Meta {
    fn of(t: &Talk) -> Meta {
        let ms = |x: f64| (x.max(0.0) * 1000.0) as u64;
        let u = t.usage.clone().unwrap_or_default();
        Meta {
            at: ms(t.start),
            first: t.first.map_or(0, |f| ms(f - t.start)),
            end: t.end.map_or(0, |f| ms(f - t.start)),
            state: match t.state {
                End::Done => 0,
                End::Error(_) => 2,
                _ => 1,
            },
            error: if let End::Error(e) = &t.state { e.clone() } else { String::new() },
            harness: t.who.harness.clone(),
            session: t.who.id.clone(),
            parent: t.who.parent.clone().unwrap_or_default(),
            place: t.who.place.clone(),
            tokens: [u.cached, u.read, u.wrote],
        }
    }
}

// ---------------------------------------------------------------- reading

/// A message as it was written.
pub struct Text {
    pub id: u64,
    pub role: String,
    pub text: String,
}

/// A request as it was written.
pub struct Saved {
    pub meta: Meta,
    /// numbers of the messages. 0: it is not there any more
    pub prompt: Vec<u64>,
    pub out: Vec<u64>,
    /// those that were not there before, in their order
    pub new: Vec<Text>,
}

/// What goes on from file to file while reading.
#[derive(Default)]
pub struct Reader {
    msg: u64,
    req: u64,
    /// the highest numbers so far. After a crash while packing some records are there twice
    seen: (u64, u64),
    names: Vec<String>,
    at: u64,
    /// number, prompt and answer
    recent: VecDeque<(u64, Vec<u64>, Vec<u64>)>,
    new: Vec<Text>,
    /// bytes of text
    pub size: u64,
}

/// Oldest first.
pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.retain(|p| p.extension().is_some_and(|e| e == "live" || e == "pack") && number(p).is_some());
    // a pack before the files that it was made of
    v.sort_by_key(|p| (number(p), p.extension().is_some_and(|e| e == "live")));
    v
}

fn number(p: &Path) -> Option<u64> {
    p.file_stem()?.to_str()?.parse().ok()
}

fn open(p: &Path) -> io::Result<impl Read> {
    let mut d = zstd::stream::read::Decoder::new(File::open(p)?)?;
    d.window_log_max(27)?;
    Ok(BufReader::with_capacity(1 << 17, d))
}

impl Reader {
    pub fn file(&mut self, p: &Path, mut f: impl FnMut(Saved)) -> io::Result<()> {
        let mut r = open(p)?;
        self.names.clear();
        self.at = 0;
        while let Some((kind, b)) = record(&mut r) {
            if self.take(kind, &b, &mut f).is_none() {
                break;
            }
        }
        // the request of these was not written any more
        self.new.clear();
        Ok(())
    }

    fn take(&mut self, kind: u8, mut b: &[u8], f: &mut impl FnMut(Saved)) -> Option<()> {
        let b = &mut b;
        match kind {
            b'S' => {
                if take(b)? > VERSION {
                    return None;
                }
                (self.msg, self.req) = (take(b)?, take(b)?);
                self.names.clear();
                self.at = 0;
            }
            b'M' => {
                let id = self.msg;
                self.msg += 1;
                let role = take_text(b)?;
                if id >= self.seen.0 {
                    self.seen.0 = id + 1;
                    self.size += b.len() as u64;
                    self.new.push(Text { id, role, text: String::from_utf8_lossy(b).into_owned() });
                }
            }
            b'N' => self.names.push(String::from_utf8_lossy(b).into_owned()),
            b'R' => {
                let id = self.req;
                self.req += 1;
                let mut m = Meta::default();
                let d = take(b)?;
                // the difference can be negative
                self.at = self.at.wrapping_add((d >> 1) ^ (d & 1).wrapping_neg());
                (m.at, m.first, m.end, m.state) = (self.at, take(b)?, take(b)?, take(b)?);
                if m.state == 2 {
                    m.error = take_text(b)?;
                }
                let mut name = || Some(self.names.get(take(b)? as usize).cloned().unwrap_or_default());
                (m.harness, m.session, m.parent, m.place) = (name()?, name()?, name()?, name()?);
                m.tokens = [take(b)?, take(b)?, take(b)?];
                // it goes on from that request, with so many of its messages
                let (back, common) = (take(b)?, take(b)? as usize);
                let base = self.recent.iter().find(|r| back > 0 && r.0 == id.wrapping_sub(back));
                let mut prompt: Vec<u64> = match base {
                    Some(r) => r.1.iter().chain(&r.2).take(common).copied().collect(),
                    None => vec![],
                };
                prompt.resize(common.min(1 << 20), 0);
                let mut list = || {
                    let n = take(b)?;
                    (0..n).map(|_| Some(self.msg.saturating_sub(take(b)?))).collect::<Option<Vec<u64>>>()
                };
                prompt.extend(list()?);
                let out = list()?;
                if id >= self.seen.1 {
                    self.seen.1 = id + 1;
                    self.recent.push_back((id, prompt.clone(), out.clone()));
                    if self.recent.len() > RECENT {
                        self.recent.pop_front();
                    }
                    f(Saved { meta: m, prompt, out, new: std::mem::take(&mut self.new) });
                }
            }
            // of a later version
            _ => {}
        }
        Some(())
    }
}

/// All requests in the log, oldest first.
pub fn read(dir: &Path, mut f: impl FnMut(Saved)) {
    let mut r = Reader::default();
    // a running llamatop can pack files in the meantime: then once more, and what was read is skipped
    for _ in 0..5 {
        let missing = |e: io::Result<()>| e.is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        if !files(dir).iter().any(|p| missing(r.file(p, &mut f).map(|_| ()))) {
            return;
        }
    }
}

// ---------------------------------------------------------------- writing

pub struct Store {
    dir: PathBuf,
    max: u64,
    /// only one llamatop writes at a time
    _lock: File,
    out: Option<(zstd::stream::write::Encoder<'static, File>, PathBuf)>,
    /// number of the next message and request. 0 is none
    msg: u64,
    req: u64,
    /// by the hash of role and text
    ids: HashMap<u64, u64>,
    names: HashMap<String, u64>,
    at: u64,
    recent: VecDeque<(u64, Vec<u64>)>,
    /// text in the current file
    size: u64,
}

impl Store {
    /// None if another llamatop writes.
    pub fn open(dir: &Path, max: u64) -> io::Result<Option<Store>> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let lock = fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(dir.join("lock"))?;
        // SAFETY: the file is open
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Ok(None);
        }
        let mut s = Store {
            dir: dir.to_path_buf(),
            max,
            _lock: lock,
            out: None,
            msg: 1,
            req: 1,
            ids: HashMap::new(),
            names: HashMap::new(),
            at: 0,
            recent: VecDeque::new(),
            size: 0,
        };
        let _ = fs::remove_file(dir.join("pack.tmp"));
        // the newest files are enough to know what comes again
        let (mut all, mut size) = (files(dir), 0);
        while let Some(p) = all.pop().filter(|_| size < KNOWN) {
            let mut r = Reader::default();
            let mut recent = VecDeque::new();
            r.file(&p, |q| {
                q.new.into_iter().for_each(|t| {
                    s.ids.entry(key(&t.role, &t.text)).or_insert(t.id);
                });
                recent.push_back(q.prompt.into_iter().chain(q.out).collect::<Vec<_>>());
                if recent.len() > RECENT {
                    recent.pop_front();
                }
            })?;
            s.msg = s.msg.max(r.msg);
            s.req = s.req.max(r.req);
            size += r.size;
        }
        Ok(Some(s))
    }

    /// The number of a message, which is written if it is new.
    fn id(&mut self, buf: &mut Vec<u8>, key: u64, role: &str, text: &str) -> u64 {
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        let mut head = vec![];
        put_text(&mut head, role);
        buf.push(b'M');
        put(buf, (head.len() + text.len()) as u64);
        buf.extend(head);
        buf.extend(text.as_bytes());
        self.size += text.len() as u64;
        self.ids.insert(key, self.msg);
        self.msg += 1;
        self.msg - 1
    }

    fn name(&mut self, buf: &mut Vec<u8>, s: &str) -> u64 {
        if let Some(&n) = self.names.get(s) {
            return n;
        }
        frame(buf, b'N', s.as_bytes());
        let n = self.names.len() as u64;
        self.names.insert(s.to_string(), n);
        n
    }

    pub fn add(&mut self, t: &Talk) -> io::Result<()> {
        let out: Vec<(&str, &str)> = t.out.iter().map(|(k, s)| (role(k), s.as_str())).filter(|o| !o.1.is_empty()).collect();
        if out.is_empty() && t.all.is_empty() {
            return Ok(());
        }
        let (m, all) = (Meta::of(t), t.all.iter().zip(t.keys().iter().copied()));
        let r = self.write(&m, all.map(|(m, k): (&Msg, u64)| (k, m.0.as_str(), m.1.as_str())).collect(), out);
        if r.is_err() {
            // what is in the file is not known now, so the next one starts from the files again
            self.out = None;
        }
        r
    }

    fn write(&mut self, m: &Meta, prompt: Vec<(u64, &str, &str)>, out: Vec<(&str, &str)>) -> io::Result<()> {
        if self.out.as_ref().is_some_and(|o| !o.1.exists() || self.size > PACK) {
            self.finish()?;
        }
        let mut buf = vec![];
        if self.out.is_none() {
            let n = files(&self.dir).last().and_then(|p| number(p)).unwrap_or(0) + 1;
            let p = self.dir.join(format!("{n:08}.live"));
            self.out = Some((zstd::stream::write::Encoder::new(create(&p)?, 3)?, p));
            self.names.clear();
            (self.at, self.size) = (0, 0);
            // a file can be read without the ones before
            self.recent.clear();
            buf = start(self.msg, self.req);
        }
        let prompt: Vec<u64> = prompt.into_iter().map(|(k, r, s)| self.id(&mut buf, k, r, s)).collect();
        let out: Vec<u64> = out.into_iter().map(|(r, s)| self.id(&mut buf, key(r, s), r, s)).collect();
        let names = [&m.harness, &m.session, &m.parent, &m.place].map(|n| self.name(&mut buf, n));
        let mut b = vec![];
        let d = m.at.wrapping_sub(self.at) as i64;
        put(&mut b, ((d << 1) ^ (d >> 63)) as u64);
        self.at = m.at;
        [m.first, m.end, m.state].into_iter().for_each(|n| put(&mut b, n));
        if m.state == 2 {
            put_text(&mut b, &m.error);
        }
        names.into_iter().chain(m.tokens).for_each(|n| put(&mut b, n));
        let common = |v: &[u64]| v.iter().zip(&prompt).take_while(|(a, b)| a == b).count();
        let (base, n) = self.recent.iter().map(|r| (r.0, common(&r.1))).max_by_key(|r| (r.1, r.0)).filter(|r| r.1 > 0).unwrap_or((self.req, 0));
        put(&mut b, self.req - base);
        put(&mut b, n as u64);
        for list in [&prompt[n..], &out[..]] {
            put(&mut b, list.len() as u64);
            list.iter().for_each(|id| put(&mut b, self.msg - id));
        }
        frame(&mut buf, b'R', &b);
        self.recent.push_back((self.req, prompt.into_iter().chain(out).collect()));
        if self.recent.len() > RECENT {
            self.recent.pop_front();
        }
        self.req += 1;
        let (o, _) = self.out.as_mut().unwrap();
        o.write_all(&buf)?;
        // all of it can be read from now on, also after a crash
        o.flush()
    }

    /// Was the log deleted from outside? Then nothing that was written before is known any more.
    fn is_gone(&self) -> bool {
        self.out.as_ref().is_some_and(|o| !o.1.exists()) || !self.ids.is_empty() && files(&self.dir).is_empty()
    }

    /// Ends the current file.
    pub fn finish(&mut self) -> io::Result<()> {
        match self.out.take() {
            Some((o, _)) => o.finish().map(|_| ()),
            None => Ok(()),
        }
    }

    /// Deletes the oldest files if all of them are too large.
    pub fn shorten(&mut self) -> io::Result<()> {
        let mut v: VecDeque<PathBuf> = files(&self.dir).into();
        let size = |p: &PathBuf| p.metadata().map_or(0, |m| m.len());
        let mut all: u64 = v.iter().map(size).sum();
        let mut gone = false;
        while all > self.max && v.len() > 1 {
            let p = v.pop_front().unwrap();
            all -= size(&p);
            fs::remove_file(&p)?;
            gone = true;
        }
        if gone && let Some(p) = v.front() {
            // what was in them is written again when it comes again
            let first = first_message(p).unwrap_or(0);
            self.ids.retain(|_, id| *id >= first);
        }
        Ok(())
    }

    /// Puts the files that were written as the text came into one that is as small as possible.
    /// False if there is nothing to do or `go` said to stop.
    pub fn pack(&mut self, all: bool, go: &dyn Fn() -> bool) -> io::Result<bool> {
        let current = self.out.as_ref().map(|o| o.1.clone());
        if all || self.size > LOOSE.0 {
            self.finish()?;
        }
        let files = files(&self.dir);
        let is_pack = |p: &PathBuf| p.extension().is_some_and(|e| e == "pack");
        let mut loose: Vec<PathBuf> = files.iter().filter(|p| !is_pack(p) && (self.out.is_none() || Some(*p) != current.as_ref())).cloned().collect();
        let sizes = |v: &[PathBuf]| v.iter().map(|p| text_in(p)).collect::<Vec<u64>>();
        let mut n = sizes(&loose);
        if loose.is_empty() || !all && n.iter().sum::<u64>() < LOOSE.0 && loose.len() < LOOSE.1 {
            return Ok(false);
        }
        // a small pack grows
        if let Some(p) = files.iter().rfind(|p| is_pack(p))
            && let size = text_in(p)
            && size + n[0] <= PACK
        {
            loose.insert(0, p.clone());
            n.insert(0, size);
        }
        // as many as fit in one pack. The others have their turn next
        let mut sum = 0;
        let many = n.iter().take_while(|n| (sum == 0 || sum + **n <= PACK + LOOSE.0, sum += **n).0).count().max(1);
        loose.truncate(many);
        if many == 1 && is_pack(&loose[0]) {
            return Ok(false);
        }
        let tmp = self.dir.join("pack.tmp");
        let mut o = zstd::stream::write::Encoder::new(create(&tmp)?, 19)?;
        let all: u64 = n[..many].iter().sum();
        o.window_log((64 - (all + (1 << 20)).leading_zeros()).clamp(20, 27))?;
        o.long_distance_matching(true)?;
        let mut left = 0;
        for p in &loose {
            let mut r = open(p)?;
            while let Some((kind, b)) = record(&mut r) {
                let mut out = vec![];
                frame(&mut out, kind, &b);
                o.write_all(&out)?;
                left += out.len();
                if left > 1 << 20 {
                    left = 0;
                    if !go() {
                        drop(o);
                        fs::remove_file(&tmp)?;
                        return Ok(false);
                    }
                }
            }
        }
        let f = o.finish()?;
        f.sync_all()?;
        let to = loose[0].with_extension("pack");
        // `log delete` may have been there
        if loose.iter().any(|p| !p.exists()) {
            fs::remove_file(&tmp)?;
            return Ok(false);
        }
        fs::rename(&tmp, &to)?;
        for p in loose.iter().filter(|p| **p != to) {
            fs::remove_file(p)?;
        }
        Ok(true)
    }
}

fn role(k: &Kind) -> &'static str {
    match k {
        Kind::Answer => "assistant",
        Kind::Thinking => "thinking",
        Kind::Tool => "tool call",
        Kind::Turn(r) => r,
    }
}

fn key(role: &str, text: &str) -> u64 {
    crate::tap::key_of(&(role.to_string(), text.to_string()))
}

fn first_message(p: &Path) -> Option<u64> {
    let (kind, b) = record(&mut open(p).ok()?)?;
    let mut b = &b[..];
    take(&mut b).filter(|_| kind == b'S')?;
    take(&mut b)
}

/// Bytes of all records in a file.
fn text_in(p: &Path) -> u64 {
    let Ok(mut r) = open(p) else { return 0 };
    let mut n = 0;
    while let Some((_, b)) = record(&mut r) {
        n += b.len() as u64;
    }
    n
}

fn free(dir: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: a C string and room for the answer
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
}

// ---------------------------------------------------------------- the thread

/// Starts to write, now or as soon as the log is switched on.
pub fn begin() {
    let Some(dir) = folder() else { return };
    let (tx, rx) = channel();
    ON.store(settings(&dir).is_some(), Relaxed);
    if OUT.set(tx).is_ok() {
        std::thread::spawn(move || work(&dir, rx));
    }
}

fn work(dir: &Path, rx: Receiver<Arc<Talk>>) {
    // packing must not take anything from a model. SAFETY: numbers only
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) };
    let mut store: Option<Store> = None;
    let mut again = 0.0;
    loop {
        let got = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(t) => Some(t),
            Err(RecvTimeoutError::Timeout) => None,
            Err(_) => return,
        };
        let on = settings(dir);
        ON.store(on.is_some(), Relaxed);
        let Some(max) = on else {
            store = None;
            continue;
        };
        let r = (|| {
            if free(dir).is_some_and(|f| f < LEAVE) {
                return Err(io::Error::other("the disk is nearly full"));
            }
            if store.as_ref().is_some_and(Store::is_gone) {
                store = None;
            }
            if store.is_none() {
                store = Store::open(dir, max)?;
            }
            let Some(s) = &mut store else { return Ok(()) };
            s.max = max;
            if let Some(t) = &got {
                s.add(t)?;
            }
            if crate::now() > again {
                again = crate::now() + 60.0;
                s.shorten()?;
                if got.is_none() && crate::now() - WORK.load(Relaxed) as f64 > QUIET {
                    s.pack(false, &|| crate::now() - WORK.load(Relaxed) as f64 > QUIET)?;
                }
            }
            Ok(())
        })();
        if r.is_err() {
            store = None;
        }
        *TROUBLE.lock().unwrap() = r.err().map(|e: io::Error| e.to_string());
    }
}

// ---------------------------------------------------------------- the command

const HELP: &str = "\
llamatop log - keep the text that goes through the servers

  llamatop log              is it on, and what is in it
  llamatop log on [SIZE]    keep it, at most SIZE on the disk (default 1G); the oldest goes first
  llamatop log off          write no more; what is there stays
  llamatop log pack         make it as small as possible now, and not only when nothing works
  llamatop log delete       delete all of it

The text of your programs can contain passwords and keys. Only you can read the files.
It is written while llamatop runs. `llamatop gaps` looks for mistakes in how it is shown.";

pub fn bytes(n: u64) -> String {
    match n {
        0..1000 => format!("{n} B"),
        1000..1_000_000 => format!("{:.1} kB", n as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", n as f64 / 1e6),
        _ => format!("{:.2} GB", n as f64 / 1e9),
    }
}

fn size(s: &str) -> Option<u64> {
    let t = s.trim().to_ascii_uppercase();
    let t = t.trim_end_matches('B');
    let (n, k) = match t.chars().last()? {
        'K' => (&t[..t.len() - 1], 1e3),
        'M' => (&t[..t.len() - 1], 1e6),
        'G' => (&t[..t.len() - 1], 1e9),
        _ => (t, 1.0),
    };
    let n = n.trim().parse::<f64>().ok()? * k;
    (1e6..=1e15).contains(&n).then_some(n as u64)
}

pub fn command(args: &[String]) -> Result<(), String> {
    let dir = folder().ok_or("HOME is not set")?;
    let err = |e: io::Error| format!("{}: {e}", dir.display());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        [] => status(&dir),
        ["on"] | ["on", _] => {
            let max = args.get(1).map(|s| size(s).ok_or(format!("{s}: a size is like 500M or 2G, at least 1M"))).transpose()?;
            let max = set(&dir, true, max).map_err(err)?;
            println!("The text log is on, at most {}: {}", bytes(max), dir.display());
            println!("It keeps the full text of your programs, which can contain passwords and keys.");
        }
        ["off"] => {
            set(&dir, false, None).map_err(err)?;
            println!("The text log is off. What is there stays until `llamatop log delete`.");
        }
        ["pack"] => {
            let mut s = Store::open(&dir, u64::MAX).map_err(err)?.ok_or("a running llamatop writes to it; it packs by itself when nothing works")?;
            while s.pack(true, &|| true).map_err(err)? {}
            status(&dir);
        }
        ["delete"] => {
            let v = files(&dir);
            let n: u64 = v.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum();
            v.iter().try_for_each(fs::remove_file).map_err(err)?;
            // what a pack that was broken off left behind
            let _ = fs::remove_file(dir.join("pack.tmp"));
            println!("Deleted {} in {} files.", bytes(n), v.len());
            if settings(&dir).is_some() {
                println!("The log is still on: `llamatop log off` ends it.");
            }
        }
        _ => println!("{HELP}"),
    }
    Ok(())
}

fn status(dir: &Path) {
    match settings(dir) {
        Some(m) => println!("The text log is on, at most {}: {}", bytes(m), dir.display()),
        None => println!("The text log is off (`llamatop log on`): {}", dir.display()),
    }
    // what each request and message would have taken
    let (mut sizes, mut req, mut msgs) = (HashMap::<u64, (u64, u64)>::new(), 0u64, 0u64);
    let (mut sent, mut once, mut from) = ((0u64, 0u64), (0u64, 0u64), None);
    read(dir, |s| {
        from.get_or_insert(s.meta.at);
        for t in s.new {
            let n = (t.text.len() as u64, t.text.bytes().filter(|b| *b == b'\n').count() as u64 + 1);
            once = (once.0 + n.0, once.1 + n.1);
            msgs += 1;
            sizes.insert(t.id, n);
        }
        req += 1;
        for n in s.prompt.iter().chain(&s.out).filter_map(|id| sizes.get(id)) {
            sent = (sent.0 + n.0, sent.1 + n.1);
        }
    });
    let disk: u64 = files(dir).iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum();
    let Some(from) = from else { return println!("Nothing is in it yet.") };
    let from = from as f64 / 1000.0;
    println!("  since        {} {}", crate::ui::day(from), crate::ui::clock(from));
    println!("  as sent      {:>10}  {} lines in {} requests", bytes(sent.0), crate::ui::count(sent.1), crate::ui::count(req));
    println!("  each once    {:>10}  {} lines in {} messages", bytes(once.0), crate::ui::count(once.1), crate::ui::count(msgs));
    println!("  on the disk  {:>10}  1/{} of what was sent", bytes(disk), sent.0 / disk.max(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("llamatop-log-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    /// A conversation that grows, each time sent from its start.
    fn talk(s: &mut Store, name: &str, n: usize) {
        let mut all: Vec<(String, String)> = vec![("system".into(), "be good".into())];
        for i in 0..n {
            all.push(("user".into(), format!("{name} question {i}\nwith é and 2 lines")));
            let m = Meta { at: 1_800_000_000_000 - i as u64, session: name.into(), state: 2, error: "no".into(), tokens: [1, 2, i as u64], ..Meta::default() };
            let a = format!("{name} answer {i}");
            s.write(&m, all.iter().map(|m| (key(&m.0, &m.1), m.0.as_str(), m.1.as_str())).collect(), vec![("assistant", &a)]).unwrap();
            all.push(("assistant".into(), a));
        }
    }

    /// All requests as full text.
    fn all(dir: &Path) -> Vec<(Meta, Vec<String>)> {
        let (mut text, mut out) = (HashMap::new(), vec![]);
        read(dir, |s| {
            text.extend(s.new.into_iter().map(|t| (t.id, format!("{}: {}", t.role, t.text))));
            let of = |id: &u64| text.get(id).cloned().unwrap_or("gone".into());
            out.push((s.meta, s.prompt.iter().chain(&s.out).map(of).collect()));
        });
        out
    }

    #[test]
    fn gives_back_what_was_sent() {
        let dir = temp("back");
        let mut s = Store::open(&dir, DEFAULT_MAX).unwrap().unwrap();
        // one at a time
        assert!(Store::open(&dir, DEFAULT_MAX).unwrap().is_none());
        talk(&mut s, "a", 5);
        talk(&mut s, "b", 3);
        // no end was written, as after a crash
        let old = all(&dir);
        drop(s);
        let mut s = Store::open(&dir, DEFAULT_MAX).unwrap().unwrap();
        let n = s.msg;
        talk(&mut s, "a", 5);
        assert_eq!(s.msg, n, "nothing is written twice");
        talk(&mut s, "c", 2);
        s.finish().unwrap();
        let v = all(&dir);
        assert_eq!((v.len(), &v[..8], &v[8..13]), (15, &old[..], &old[..5]));
        assert_eq!(v[2].1.len(), 1 + 2 * 3);
        assert_eq!((v[2].1[3].as_str(), v[2].1[6].as_str()), ("user: a question 1\nwith é and 2 lines", "assistant: a answer 2"));
        assert_eq!((v[2].0.at, v[2].0.error.as_str(), v[2].0.tokens), (1_800_000_000_000 - 2, "no", [1, 2, 2]));
        // packed it is the same, also if a crash left the old files there
        let live: Vec<(PathBuf, Vec<u8>)> = files(&dir).into_iter().map(|p| (p.clone(), fs::read(p).unwrap())).collect();
        while s.pack(true, &|| true).unwrap() {}
        assert_eq!((files(&dir).len(), all(&dir) == v), (1, true));
        live.iter().for_each(|(p, b)| fs::write(p, b).unwrap());
        assert_eq!((files(&dir).len(), all(&dir) == v), (1 + live.len(), true));
        // and it goes on
        talk(&mut s, "d", 1);
        assert_eq!(all(&dir).len(), 16);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deleted_after_a_pack() {
        let dir = temp("gone");
        let mut s = Store::open(&dir, DEFAULT_MAX).unwrap().unwrap();
        assert!(!s.is_gone());
        talk(&mut s, "a", 3);
        while s.pack(true, &|| true).unwrap() {}
        assert!(!s.is_gone() && s.out.is_none());
        files(&dir).iter().for_each(|p| fs::remove_file(p).unwrap());
        assert!(s.is_gone());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_was_cut_off() {
        let dir = temp("cut");
        let mut s = Store::open(&dir, DEFAULT_MAX).unwrap().unwrap();
        talk(&mut s, "a", 30);
        let p = files(&dir)[0].clone();
        let b = fs::read(&p).unwrap();
        drop(s);
        for n in [0, 1, 9, b.len() / 2, b.len() - 3] {
            fs::write(&p, &b[..n]).unwrap();
            let v = all(&dir).len();
            assert!(v <= 30 && (n < 10 || v > 5), "{n}: {v}");
            let mut s = Store::open(&dir, DEFAULT_MAX).unwrap().unwrap();
            talk(&mut s, "new", 1);
            s.finish().unwrap();
            let last = all(&dir).pop().unwrap();
            assert_eq!(last.1.last().unwrap(), "assistant: new answer 0");
            files(&dir).iter().skip(1).for_each(|p| fs::remove_file(p).unwrap());
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_oldest_goes_first() {
        let dir = temp("old");
        let mut s = Store::open(&dir, 1).unwrap().unwrap();
        talk(&mut s, "a", 4);
        s.finish().unwrap();
        talk(&mut s, "b", 4);
        s.finish().unwrap();
        s.shorten().unwrap();
        let v = all(&dir);
        // the system prompt was in the file that is gone
        assert_eq!((files(&dir).len(), v.len(), v[0].1[0].as_str()), (1, 4, "gone"));
        talk(&mut s, "b", 1);
        assert_eq!(all(&dir).pop().unwrap().1[0], "system: be good");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// LLAMATOP_SESSIONS=folder of oh-my-pi, LLAMATOP_TO=new folder: as if all of them were seen live.
    #[test]
    #[ignore]
    fn real_sessions() {
        let (from, to) = (std::env::var("LLAMATOP_SESSIONS").unwrap(), PathBuf::from(std::env::var("LLAMATOP_TO").unwrap()));
        let mut s = Store::open(&to, u64::MAX).unwrap().unwrap();
        let (mut sent, mut lines, mut want) = (0u64, 0u64, vec![]);
        let t = std::time::Instant::now();
        let mut took = Duration::ZERO;
        let mut v: Vec<Vec<(u64, String, String)>> = vec![];
        crate::gaps::conversations(Path::new(&from), &mut |c| v.push(c.into_iter().map(|(r, s)| (key(&r, &s), r, s)).collect()));
        println!("read in {:?}", t.elapsed());
        for c in &v {
            let (mut at, mut all) = (1_790_000_000_000, (0, 0));
            let mut i = 0;
            while i < c.len() {
                let wrote = |m: &(u64, String, String)| ["assistant", "thinking", "tool call"].contains(&m.1.as_str());
                let n = c[i..].iter().take_while(|m| !wrote(m)).count();
                let o = c[i + n..].iter().take_while(|m| wrote(m)).count();
                let size = |v: &[(u64, String, String)]| {
                    (v.iter().map(|m| m.2.len() as u64).sum::<u64>(), v.iter().map(|m| m.2.matches('\n').count() as u64 + 1).sum::<u64>())
                };
                let (a, b) = (size(&c[i..i + n]), size(&c[i + n..i + n + o]));
                all = (all.0 + a.0 + b.0, all.1 + a.1 + b.1);
                (sent, lines) = (sent + all.0, lines + all.1);
                at += 9000 + sent % 7000;
                let m = Meta {
                    at,
                    first: sent % 900,
                    end: sent % 20_000,
                    harness: "oh-my-pi".into(),
                    session: format!("{:p}", c),
                    tokens: [all.0 / 4, a.0 / 4, b.0 / 4],
                    ..Meta::default()
                };
                let t = std::time::Instant::now();
                let p = c[..i + n].iter().map(|m| (m.0, m.1.as_str(), m.2.as_str())).collect();
                s.write(&m, p, c[i + n..i + n + o].iter().map(|m| (m.1.as_str(), m.2.as_str())).collect()).unwrap();
                took += t.elapsed();
                i += n + o;
                want.push(key("", &c[..i].iter().map(|m| m.0.to_string()).collect::<String>()));
            }
        }
        s.finish().unwrap();
        let disk = || files(&to).iter().map(|p| p.metadata().unwrap().len()).collect::<Vec<_>>();
        println!("{} requests, {} and {lines} lines sent, written in {took:?}: {:?}", want.len(), bytes(sent), disk());
        let check = || {
            let (t, mut keys, mut n) = (std::time::Instant::now(), HashMap::new(), 0);
            read(&to, |q| {
                keys.extend(q.new.iter().map(|t| (t.id, key(&t.role, &t.text))));
                assert_eq!(key("", &q.prompt.iter().chain(&q.out).map(|i| keys[i].to_string()).collect::<String>()), want[n], "request {n}");
                n += 1;
            });
            assert_eq!(n, want.len());
            println!("all of it is right, checked in {:?}", t.elapsed());
        };
        check();
        let t = std::time::Instant::now();
        while s.pack(true, &|| true).unwrap() {}
        println!("packed in {:?}: {:?}, {}", t.elapsed(), disk(), bytes(disk().iter().sum()));
        check();
        drop(s);
        let t = std::time::Instant::now();
        Store::open(&to, 1).unwrap().unwrap();
        println!("opened in {:?}", t.elapsed());
    }

    #[test]
    fn sizes() {
        assert_eq!((size("500M"), size("2g"), size("1.5 GB"), size("x"), size("3")), (Some(500_000_000), Some(2_000_000_000), Some(1_500_000_000), None, None));
    }
}
