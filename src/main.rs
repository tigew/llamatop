//! llamatop: a terminal dashboard for llama-server. It only watches: GET requests, /proc, NVML, logs and
//! (through its helper llamatop-tap) the network traffic of the server.

#[cfg(not(target_os = "linux"))]
compile_error!("llamatop reads /proc and /sys, so it only works on Linux");

mod advice;
mod cache;
mod code;
mod context;
mod edits;
mod format;
mod gpu;
mod guess;
mod history;
mod latex;
mod listen;
mod live;
mod logs;
mod packet;
mod past;
mod pics;
mod runs;
mod save;
mod server;
mod sharp;
mod starts;
mod system;
mod tap;
mod template;
mod tree;
mod ui;
mod watch;
mod who;

use ratatui::crossterm::event::{self, DisableFocusChange, DisableMouseCapture, EnableFocusChange, Event, KeyEventKind};
use ratatui::crossterm::style::Print;
use ratatui::crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::crossterm::{execute, queue};
use server::Server;
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{io, thread};
use system::{ProcSampler, SysSampler};

const HELP: &str = "\
llamatop - terminal dashboard for llama-server

Usage: llamatop [OPTIONS] [URL...]

Finds the llama-server processes of this machine by itself, also ones that start later.
A URL (http://host:port) adds a server that runs somewhere else.

Options:
  -i, --interval SECONDS   time between two readings (default 1, at least 0.25)
  -k, --api-key KEY        key for servers that want one (or set LLAMA_API_KEY)
      --only-urls          do not look for local servers
      --snapshot [WxH]     print one picture of the screen as text and exit (default 140x45)
      --tab N              tab to start on, 1 to 8
      --no-live            do not read the text that goes through the servers (the Live tab)
      --notify-after SECS  tell the desktop when an answer took this long (default 60)
      --no-notify          no notifications: answers, a server that is gone, full memory, loops (or press a)
      --no-history         do not keep the speeds of finished requests in a file (the History tab)
      --no-mouse           leave the mouse to the terminal (or press m)
  -h, --help               this text
  -V, --version            version
";

pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

#[derive(Default)]
struct Opts {
    interval: f64,
    api_key: Option<String>,
    only_urls: bool,
    no_live: bool,
    no_mouse: bool,
    no_history: bool,
    no_notify: bool,
    notify_after: f64,
    snapshot: Option<(u16, u16)>,
    tab: usize,
    urls: Vec<String>,
}

fn parse_opts(args: impl Iterator<Item = String>) -> Result<Option<Opts>, String> {
    let mut o = Opts { interval: 1.0, notify_after: 60.0, api_key: std::env::var("LLAMA_API_KEY").ok(), ..Default::default() };
    let mut it = args.peekable();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("llamatop {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-i" | "--interval" => {
                let v: f64 = val("--interval")?.parse().map_err(|_| "--interval needs a number")?;
                if !(0.25..=3600.0).contains(&v) {
                    return Err("--interval must be between 0.25 and 3600".into());
                }
                o.interval = v;
            }
            "-k" | "--api-key" => o.api_key = Some(val("--api-key")?),
            "--only-urls" => o.only_urls = true,
            "--no-mouse" => o.no_mouse = true,
            "--no-history" => o.no_history = true,
            "--no-notify" => o.no_notify = true,
            "--notify-after" => match val("--notify-after")?.parse() {
                Ok(n @ 0.0..=1e6) => o.notify_after = n,
                _ => return Err("--notify-after needs a number of seconds".into()),
            },
            "--no-live" => o.no_live = true,
            "--tab" => match val("--tab")?.parse() {
                Ok(n @ 1..=8) => o.tab = n - 1,
                _ => return Err("--tab must be 1 to 8".into()),
            },
            "--snapshot" => {
                let size = it.peek().and_then(|s| s.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                if size.is_some() {
                    it.next();
                }
                let (w, h): (u16, u16) = size.unwrap_or((140, 45));
                o.snapshot = Some((w.clamp(20, 500), h.clamp(5, 300)));
            }
            _ if a.starts_with('-') => return Err(format!("unknown option {a} (see --help)")),
            _ => o.urls.push(a),
        }
    }
    Ok(Some(o))
}

/// Everything that is not tied to one server, plus the list of servers.
#[derive(Default)]
pub struct Shared {
    pub servers: Vec<Arc<Server>>,
    pub gpus: Vec<gpu::Gpu>,
    pub gpu_error: Option<String>,
    pub gpu_hist: VecDeque<f32>,
    pub sys: system::Sys,
    /// set when a server appears, so the screen can switch to it
    pub newest: Option<String>,
    pub history: history::History,
}

fn sampler(shared: Arc<Mutex<Shared>>, api_key: Option<String>, local: bool, live: bool, interval: Duration) {
    let gpu = gpu::GpuSampler::new();
    let mut sys = SysSampler::default();
    let mut procs: HashMap<String, ProcSampler> = HashMap::new();
    sys.sample();
    loop {
        let t = Instant::now();
        let found = if local { server::scan() } else { vec![] };
        let known: Vec<Arc<Server>> = shared.lock().unwrap().servers.clone();
        for s in known.iter().filter(|s| s.info.pid.is_some()) {
            let alive = found.iter().any(|&(p, st)| server::key_of(p, st) == s.info.key);
            if !alive && !s.is_stopped() {
                s.mark_stopped();
                procs.remove(&s.info.key);
                // give the log reader a moment for the last lines
                let s = s.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(2));
                    s.stop();
                });
            }
        }
        for &(pid, st) in &found {
            if known.iter().any(|s| s.info.key == server::key_of(pid, st)) {
                continue;
            }
            let Some(info) = server::inspect(pid, st, api_key.as_deref()) else { continue };
            let s = Server::start(info, interval, live);
            let mut g = shared.lock().unwrap();
            // the new server takes the place of a stopped one on the same address
            if let Some(o) = g.servers.iter().find(|o| o.info.pid.is_some() && o.info.base == s.info.base && o.is_stopped()) {
                s.tap.lock().unwrap().inherit(&o.tap.lock().unwrap());
            }
            g.servers.retain(|o| !(o.info.pid.is_some() && o.info.base == s.info.base && o.is_stopped()));
            g.newest = Some(s.info.key.clone());
            g.servers.push(s);
        }
        let servers = shared.lock().unwrap().servers.clone();
        for s in servers.iter().filter(|s| !s.is_stopped()) {
            s.tick(procs.entry(s.info.key.clone()).or_default(), now());
        }
        let (g, sy) = (gpu.sample(), sys.sample());
        {
            let mut sh = shared.lock().unwrap();
            match g {
                Ok(g) => {
                    let util = g.iter().map(|g| g.util).max().unwrap_or(0);
                    server::push(&mut sh.gpu_hist, util as f32);
                    sh.gpus = g;
                    sh.gpu_error = None;
                }
                Err(e) => sh.gpu_error = Some(e),
            }
            sh.sys = sy;
        }
        // stopped ones too, as the last lines of their log come late
        for s in &servers {
            if let Some((setup, reqs)) = s.finished() {
                shared.lock().unwrap().history.add(&s.info.key, &setup, &reqs);
            }
        }
        thread::sleep(interval.saturating_sub(t.elapsed()));
    }
}

fn main() -> io::Result<()> {
    let o = match parse_opts(std::env::args().skip(1)) {
        Ok(Some(o)) => o,
        Ok(None) => return Ok(()),
        Err(e) => {
            eprintln!("llamatop: {e}");
            std::process::exit(2);
        }
    };
    let interval = Duration::from_secs_f64(o.interval);
    let shared = Arc::new(Mutex::new(Shared::default()));
    // a snapshot changes nothing
    shared.lock().unwrap().history = history::History::open(if o.no_history { None } else { history::default_path() }, o.snapshot.is_none());
    for u in &o.urls {
        shared.lock().unwrap().servers.push(Server::start(server::remote(u, o.api_key.as_deref()), interval, !o.no_live));
    }
    {
        let (s, k, local, live) = (shared.clone(), o.api_key.clone(), !o.only_urls, !o.no_live);
        thread::spawn(move || sampler(s, k, local, live, interval));
    }
    let mut app = ui::App::new(o.tab, o.interval, (!o.no_notify).then_some(o.notify_after));
    app.mouse = !o.no_mouse;
    app.local = !o.only_urls;
    let r = match o.snapshot {
        Some((w, h)) => {
            thread::sleep(Duration::from_secs(4).max(interval * 3));
            app.update(&shared);
            // the journal is read in the background
            thread::sleep(Duration::from_millis(1500));
            app.update(&shared);
            app.update_live(&shared);
            match io::stdout().write_all(ui::to_text(&mut app, w, h).as_bytes()) {
                // the reader had enough, as in `| head`
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                r => r,
            }
        }
        None => run(&shared, &mut app),
    };
    let servers = shared.lock().unwrap().servers.clone();
    servers.iter().for_each(|s| s.stop());
    r
}

/// Clicks, the wheel, and moves with a button held down. Not every move, as crossterm would ask for.
const MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";

fn run(shared: &Mutex<Shared>, app: &mut ui::App) -> io::Result<()> {
    let mut term = ratatui::try_init()?;
    // the terminal gets its mouse back after a crash too
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        let _ = execute!(io::stdout(), DisableMouseCapture, DisableFocusChange);
        hook(p);
    }));
    let mut mouse = false;
    execute!(io::stdout(), EnableFocusChange)?;
    app.set_sharp(sharp::supported());
    let mut sharp = sharp::Sharp::default();
    let mut size = term.size()?;
    let r = (|| {
        let mut next = Instant::now();
        loop {
            if Instant::now() >= next {
                for n in app.watch(shared) {
                    watch::send(&n)?;
                }
                app.update(shared);
                next = Instant::now() + Duration::from_millis(500);
            }
            app.update_live(shared);
            if mouse != app.mouse {
                mouse = app.mouse;
                if mouse { execute!(io::stdout(), Print(MOUSE))? } else { execute!(io::stdout(), DisableMouseCapture)? }
            }
            // text and pictures move together, where the terminal can do that
            queue!(io::stdout(), BeginSynchronizedUpdate)?;
            let area = term.draw(|f| ui::draw(f, app))?.area.as_size();
            sharp.show(&mut io::stdout().lock(), app.pictures(), size != area)?;
            size = area;
            execute!(io::stdout(), EndSynchronizedUpdate)?;
            let mut wait = next.saturating_duration_since(Instant::now());
            if app.is_live() {
                wait = wait.min(Duration::from_millis(50));
            }
            let tab = app.tab();
            // all that is there, as a wheel sends many at once
            while event::poll(wait)? {
                let e = event::read()?;
                let quit = match e {
                    Event::Key(k) => k.kind != KeyEventKind::Release && app.key(k, shared),
                    Event::Mouse(m) => app.mouse(m, shared),
                    Event::FocusGained | Event::FocusLost => {
                        app.focus = Some(e == Event::FocusGained);
                        false
                    }
                    _ => false,
                };
                if quit {
                    return Ok(());
                }
                if app.tab() != tab {
                    // some tabs have data of their own
                    next = Instant::now();
                    break;
                }
                wait = Duration::ZERO;
            }
        }
    })();
    let _ = sharp.clear(&mut io::stdout());
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableFocusChange);
    ratatui::restore();
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let p = |a: &[&str]| parse_opts(a.iter().map(|s| s.to_string()));
        let o = p(&["--snapshot", "100x30", "-i", "2", "http://a:1"]).unwrap().unwrap();
        assert_eq!((o.snapshot, o.interval, o.urls.len()), (Some((100, 30)), 2.0, 1));
        let o = p(&["--snapshot", "http://a:1"]).unwrap().unwrap();
        assert_eq!((o.snapshot, o.urls.len()), (Some((140, 45)), 1));
        assert!(
            p(&["-i", "0"]).is_err() && p(&["--tab", "9"]).is_err() && p(&["--notify-after", "-1"]).is_err() && p(&["--nope"]).is_err() && p(&["-k"]).is_err()
        );
    }
}
