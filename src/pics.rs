//! The pictures of the Live tab: those that were sent to the model, and those a text links to.
//!
//! In a text a picture stands on a line of its own as `MARK` and its key. The key is a hash of the
//! data, or a path or address. Everything here is untrusted, so a picture is always decoded with
//! limits and encoded again, and the terminal never gets the original bytes.

use base64::Engine;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

pub const MARK: char = '\u{FFFC}';

/// the largest file, and the largest picture that is kept
const MAX_FILE: u64 = 64 << 20;
const MAX_SIDE: u32 = 20_000;
const KEEP: (u32, u32) = (1600, 1000);
const THUMB: u32 = 320;
/// all kept pictures together
const KEEP_BYTES: usize = 96 << 20;

#[derive(Debug)]
pub struct Picture {
    pub id: u32,
    /// of the original
    pub size: (u32, u32),
    /// for terminals that show pictures, and its size
    pub png: Vec<u8>,
    pub png_size: (u32, u32),
    /// for the others: RGB, and its size
    thumb: Vec<u8>,
    thumb_size: (u32, u32),
}

impl Picture {
    /// The colour of field (x, y) if the picture is cut into so many fields.
    pub fn colour(&self, x: u32, y: u32, fields: (u32, u32)) -> [u8; 3] {
        let range = |i: u32, n: u32, size: u32| {
            let a = (i as u64 * size as u64 / n as u64) as u32;
            let b = ((i as u64 + 1) * size as u64 / n as u64) as u32;
            a.min(size - 1)..b.clamp(a + 1, size.max(a + 1)).min(size)
        };
        let (mut sum, mut n) = ([0u32; 3], 0);
        for y in range(y, fields.1, self.thumb_size.1) {
            for x in range(x, fields.0, self.thumb_size.0) {
                let i = (y * self.thumb_size.0 + x) as usize * 3;
                (0..3).for_each(|c| sum[c] += self.thumb[i + c] as u32);
                n += 1;
            }
        }
        sum.map(|s| (s / n.max(1)) as u8)
    }
}

#[derive(Clone, Debug)]
pub enum State {
    Loading,
    /// on the web, and nobody allowed to load it
    Asks,
    Failed(String),
    Ready(Arc<Picture>),
}

enum Job {
    /// base64
    Data(String, String),
    File(String),
    Web(String),
}

#[derive(Default)]
struct Store {
    map: HashMap<String, State>,
    order: VecDeque<String>,
    bytes: usize,
    web: bool,
    worker: Option<Sender<Job>>,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(Mutex::default);
static VERSION: AtomicU64 = AtomicU64::new(0);
static NEXT_ID: AtomicU64 = AtomicU64::new(7_000_001);

/// Changes whenever the state of a picture does.
pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

/// Takes a picture as base64, and returns the line that stands for it.
pub fn add(b64: &str) -> String {
    let mut h = std::hash::DefaultHasher::new();
    b64.hash(&mut h);
    let key = format!("{:016x}{:016x}", h.finish(), b64.len());
    let mut s = STORE.lock().unwrap();
    // programs send the same picture again with each request
    if !s.map.contains_key(&key) {
        s.map.insert(key.clone(), State::Loading);
        s.send(Job::Data(key.clone(), b64.to_string()));
    }
    format!("{MARK}{key}")
}

/// The line for what a program gave as a picture: a data URL, an address, or plain base64.
pub fn add_url(url: &str) -> String {
    match url.strip_prefix("data:") {
        Some(d) => add(d.split_once(',').map_or(d, |d| d.1)),
        None if url.starts_with("http") || url.starts_with("file:") => format!("{MARK}{}", url.replace(char::is_whitespace, "%20")),
        None => add(url),
    }
}

/// The state of a picture. One that is asked for the first time starts to load.
pub fn get(key: &str) -> State {
    if key.starts_with("data:") {
        return get(add_url(key).trim_start_matches(MARK));
    }
    let mut s = STORE.lock().unwrap();
    if let Some(p) = s.map.get(key) {
        return p.clone();
    }
    let web = key.starts_with("http://") || key.starts_with("https://");
    let file = ["/", "~/", "file:"].iter().any(|p| key.starts_with(p));
    let st = match (web, file) {
        (true, _) if !s.web => State::Asks,
        (true, _) => {
            s.send(Job::Web(key.into()));
            State::Loading
        }
        (_, true) => {
            s.send(Job::File(key.into()));
            State::Loading
        }
        _ => State::Failed("not a full path, so its place is not known".into()),
    };
    s.map.insert(key.into(), st.clone());
    st
}

/// From now on pictures from the web are loaded, also those that waited.
pub fn allow_web() {
    let mut s = STORE.lock().unwrap();
    s.web = true;
    let waiting: Vec<String> = s.map.iter().filter(|p| matches!(p.1, State::Asks)).map(|p| p.0.clone()).collect();
    for k in waiting {
        s.map.insert(k.clone(), State::Loading);
        s.send(Job::Web(k));
    }
    VERSION.fetch_add(1, Ordering::Relaxed);
}

impl Store {
    fn send(&mut self, j: Job) {
        let to = self.worker.get_or_insert_with(|| {
            let (to, from) = channel::<Job>();
            std::thread::spawn(move || {
                for j in from {
                    let (key, r) = load(j);
                    STORE.lock().unwrap().done(key, r);
                    VERSION.fetch_add(1, Ordering::Relaxed);
                }
            });
            to
        });
        let _ = to.send(j);
    }

    fn done(&mut self, key: String, r: Result<Picture, String>) {
        let st = match r {
            Ok(p) => {
                self.bytes += p.png.len() + p.thumb.len();
                self.order.push_back(key.clone());
                State::Ready(Arc::new(p))
            }
            Err(e) => State::Failed(crate::logs::sanitize(&e)),
        };
        self.map.insert(key, st);
        while self.bytes > KEEP_BYTES && self.order.len() > 1 {
            let old = self.order.pop_front().unwrap();
            if let Some(State::Ready(p)) = self.map.insert(old, State::Failed("shown long ago, not kept".into())) {
                self.bytes -= p.png.len() + p.thumb.len();
            }
        }
    }
}

fn load(j: Job) -> (String, Result<Picture, String>) {
    match j {
        Job::Data(k, d) => {
            let d: Vec<u8> = d.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
            let url = d.iter().any(|b| b"-_".contains(b));
            let code = if url { base64::engine::general_purpose::URL_SAFE_NO_PAD } else { base64::engine::general_purpose::STANDARD_NO_PAD };
            (k, code.decode(d).map_err(|_| "the data is not complete".into()).and_then(|b| decode(&b)))
        }
        Job::File(k) => {
            let r = read_file(&k).and_then(|b| decode(&b));
            (k, r)
        }
        Job::Web(k) => {
            let r = fetch(&k).and_then(|b| decode(&b));
            (k, r)
        }
    }
}

fn read_file(key: &str) -> Result<Vec<u8>, String> {
    let p = key.strip_prefix("file://").or(key.strip_prefix("file:")).unwrap_or(key);
    let p = match p.strip_prefix("~/") {
        Some(r) => format!("{}/{r}", std::env::var("HOME").unwrap_or_default()),
        None => p.replace("%20", " "),
    };
    // a pipe or a device could block, or never end
    let m = std::fs::metadata(&p).map_err(|_| "the file is not on this machine")?;
    if !m.is_file() || m.len() > MAX_FILE {
        return Err("not a file, or too large".into());
    }
    let mut b = vec![];
    std::fs::File::open(&p).and_then(|f| f.take(MAX_FILE).read_to_end(&mut b)).map_err(|e| e.to_string())?;
    Ok(b)
}

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let a: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build().into();
    let mut r = a.get(url).call().map_err(|e| e.to_string())?;
    r.body_mut().with_config().limit(MAX_FILE).read_to_vec().map_err(|e| e.to_string())
}

fn decode(b: &[u8]) -> Result<Picture, String> {
    let mut r = image::ImageReader::new(Cursor::new(b)).with_guessed_format().map_err(|e| e.to_string())?;
    if r.format().is_none() {
        return Err("not a picture of a known kind".into());
    }
    let mut l = image::Limits::default();
    (l.max_image_width, l.max_image_height, l.max_alloc) = (Some(MAX_SIDE), Some(MAX_SIDE), Some(512 << 20));
    r.limits(l);
    let i = r.decode().map_err(|e| e.to_string())?;
    let size = (i.width(), i.height());
    if size.0 == 0 || size.1 == 0 {
        return Err("an empty picture".into());
    }
    let i = if size.0 > KEEP.0 || size.1 > KEEP.1 { i.resize(KEEP.0, KEEP.1, image::imageops::FilterType::Triangle) } else { i };
    // see-through parts get a neutral ground, or dark text on them would be lost in the terminal
    let mut i = i.into_rgba8();
    for p in i.pixels_mut().filter(|p| p[3] < 255) {
        let a = p[3] as u32;
        (0..3).for_each(|c| p[c] = ((p[c] as u32 * a + 200 * (255 - a)) / 255) as u8);
        p[3] = 255;
    }
    let i = image::DynamicImage::from(image::DynamicImage::from(i).into_rgb8());
    let mut png = Cursor::new(vec![]);
    i.write_to(&mut png, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    let t = if i.width() > THUMB || i.height() > THUMB { i.thumbnail(THUMB, THUMB) } else { i.clone() }.into_rgb8();
    Ok(Picture {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed) as u32,
        size,
        png: png.into_inner(),
        png_size: (i.width(), i.height()),
        thumb_size: t.dimensions(),
        thumb: t.into_raw(),
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Left half red, right half blue.
    pub fn png(w: u32, h: u32) -> Vec<u8> {
        let i = image::RgbImage::from_fn(w, h, |x, _| image::Rgb(if x < w / 2 { [255, 0, 0] } else { [0, 0, 255] }));
        let mut out = Cursor::new(vec![]);
        i.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    pub fn b64(b: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    pub fn wait(key: &str) -> State {
        for _ in 0..500 {
            match get(key) {
                State::Loading => std::thread::sleep(Duration::from_millis(10)),
                s => return s,
            }
        }
        panic!("{key} does not load");
    }

    #[test]
    fn sources() {
        let ready = |s: State| match s {
            State::Ready(p) => p,
            s => panic!("{s:?}"),
        };
        let line = add_url(&format!("data:image/png;base64,{}", b64(&png(2000, 40))));
        let p = ready(wait(line.strip_prefix(MARK).unwrap()));
        assert_eq!((p.size, p.png_size), ((2000, 40), (1600, 32)));
        assert_eq!((p.colour(0, 0, (4, 2)), p.colour(3, 1, (4, 2))), ([255, 0, 0], [0, 0, 255]));
        // the same one is the same
        assert_eq!(line, add(&b64(&png(2000, 40))));

        let f = std::env::temp_dir().join(format!("llamatop test {}.png", std::process::id()));
        std::fs::write(&f, png(3, 5)).unwrap();
        assert_eq!(ready(wait(&format!("file://{}", f.display()).replace(' ', "%20"))).size, (3, 5));
        std::fs::remove_file(f).unwrap();
        for k in ["/dev/zero", "/no/such.png", "a/b.png", "/etc/passwd"] {
            assert!(matches!(wait(k), State::Failed(_)), "{k}");
        }
        assert!(matches!(get("https://example.invalid/x.png"), State::Asks));
    }

    #[test]
    fn broken_pictures() {
        let p = png(64, 64);
        for n in 0..p.len() {
            let _ = decode(&p[..n]);
            let mut q = p.clone();
            q[n] ^= 0x55;
            if let Ok(q) = decode(&q) {
                q.colour(9, 9, (10, 10));
            }
        }
        for s in ["", "!!!", "AAAA", "/9j/4AAQ"] {
            assert!(matches!(wait(add(s).strip_prefix(MARK).unwrap()), State::Failed(_)), "{s}");
        }
        let one = decode(&png(1, 1)).unwrap();
        assert!((0..50).all(|i| one.colour(i, i, (50, 50)) == [0, 0, 255]));
    }
}
