//! How often servers start, how long the loading takes, and what a longer idle time would save.
//!
//! The past comes from the systemd journal, and for other servers from the log since llamatop runs.

use std::process::{Command, Stdio};

/// days of the journal that are read
pub const DAYS: u32 = 14;
/// a server that stopped sooner after its last request was stopped by somebody, not for being idle
const IDLE: f64 = 60.0;
/// so many stops after the same time without work are no accident
const OFTEN: usize = 5;
/// what lines the journal is asked for
const WANTED: &str = "llama_server: initializing|loading model |initializing, n_slots|model loaded|cleaning up before exit|sleeping state|stop processing";
/// idle times in seconds that are looked at
const LIMITS: [f64; 7] = [300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0, 14400.0];

/// One start of a server, or one time that it woke up and loaded its model again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Start {
    pub pid: u32,
    pub model: String,
    pub at: f64,
    pub ready: Option<f64>,
    /// when the last request ended
    pub last: Option<f64>,
    pub stop: Option<f64>,
}

impl Start {
    pub fn load(&self) -> Option<f64> {
        self.ready.map(|r| (r - self.at).max(0.0))
    }

    /// Seconds without work before it stopped.
    fn idle(&self) -> Option<f64> {
        let last = self.last.or(self.ready)?;
        self.stop.map(|s| s - last).filter(|&i| i >= IDLE)
    }
}

/// Log lines, in order -> starts.
#[derive(Clone, Debug, Default)]
pub struct Parser {
    pub starts: Vec<Start>,
}

impl Parser {
    pub fn feed(&mut self, pid: u32, at: f64, text: &str) {
        let begin = |v: &mut Vec<Start>, model: String| v.push(Start { pid, at, model, ..Default::default() });
        if text.contains("llama_server: initializing") {
            return begin(&mut self.starts, String::new());
        }
        let i = self.starts.iter().rposition(|s| s.pid == pid);
        if text.contains("exiting sleeping state") {
            // it is said twice, by the queue and by the server
            let Some(s) = i.map(|i| &self.starts[i]).filter(|s| s.stop.is_some()) else { return };
            let model = s.model.clone();
            return begin(&mut self.starts, model);
        }
        let Some(s) = i.map(|i| &mut self.starts[i]) else { return };
        if s.stop.is_some() {
            return;
        }
        if let Some((_, m)) = text.split_once("loading model '") {
            if s.model.is_empty() {
                s.model = name(m.split('\'').next().unwrap_or(m));
            }
        } else if text.contains("initializing, n_slots") || text.trim_end().ends_with(": model loaded") {
            // the second one comes a little later, if it comes at all
            if s.last.is_none() {
                s.ready = Some(at);
            }
        } else if text.contains("stop processing") {
            s.last = Some(at);
        } else if text.contains("cleaning up before exit") || text.contains("entering sleeping state") {
            s.stop = Some(at);
        }
    }
}

pub fn name(path: &str) -> String {
    crate::ui::short_model(&crate::logs::sanitize(path.rsplit('/').next().unwrap_or(path)))
}

/// "1798641211.900633 host program[123]: text" -> (time, 123, text)
fn split(l: &str) -> Option<(f64, u32, &str)> {
    let (at, rest) = l.split_once(' ')?;
    let (who, text) = rest.split_once("]: ")?;
    Some((at.parse().ok()?, who.rsplit('[').next()?.parse().ok()?, text))
}

/// The starts in the journal, the oldest first.
pub fn read() -> Result<Vec<Start>, String> {
    let ask = |grep: bool| {
        let mut c = Command::new("journalctl");
        c.args(["_COMM=llama-server", "-q", "-o", "short-unix", "--no-pager", "--since", &format!("-{DAYS}d")]);
        if grep {
            c.args(["--case-sensitive=yes", "-g", WANTED]);
        }
        c.stdin(Stdio::null()).stderr(Stdio::piped()).output()
    };
    let out = ask(true).map_err(|e| format!("journalctl: {e}"))?;
    // finding nothing is an error too; a word about it means that this journalctl cannot search
    let out = if out.status.success() || out.stderr.is_empty() { out } else { ask(false).map_err(|e| e.to_string())? };
    let mut p = Parser::default();
    for l in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((at, pid, text)) = split(l) {
            p.feed(pid, at, text);
        }
    }
    Ok(p.starts)
}

/// Those of the journal, and of servers that do not write to it.
pub fn merge<'a>(journal: &[Start], others: impl Iterator<Item = &'a Start>) -> Vec<Start> {
    let mut v = journal.to_vec();
    v.extend(others.filter(|o| !journal.iter().any(|j| j.pid == o.pid && (j.at - o.at).abs() < 5.0)).cloned());
    v.sort_by(|a, b| a.at.total_cmp(&b.at));
    v
}

/// What another idle time would have done.
#[derive(Clone, Debug, PartialEq)]
pub struct Saving {
    pub limit: f64,
    pub starts: usize,
    pub loading: f64,
    /// how much longer the memory would have been in use
    pub extra: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub starts: usize,
    pub since: f64,
    /// all loading, the mean and the longest, in seconds
    pub loading: f64,
    pub mean: f64,
    pub longest: f64,
    /// starts today, and their loading
    pub today: (usize, f64),
    pub newest: Option<Start>,
    /// the model that the rest is about, and the time without work after which something stops it.
    /// None if no such time shows: it is stopped by hand
    pub model: String,
    pub idle: Option<f64>,
    /// stops for being idle after which the same model was started again
    pub again: usize,
    pub savings: Vec<Saving>,
}

/// "30m", "2h"
pub fn whole(s: f64) -> String {
    if s < 3600.0 { format!("{:.0}m", s / 60.0) } else { format!("{:.0}h", s / 3600.0) }
}

fn slack(t: f64) -> f64 {
    (t * 0.1).max(20.0)
}

/// The time without work after which this model is stopped. With such a rule nearly no stop comes later.
fn timer(v: &[Start], model: &str) -> Option<f64> {
    let mut idles: Vec<f64> = v.iter().filter(|s| s.model == model).filter_map(Start::idle).collect();
    idles.sort_by(f64::total_cmp);
    let near = |i: usize| idles[i..].iter().take_while(|&&x| x <= idles[i] + slack(idles[i])).count();
    let i = (0..idles.len()).filter(|&i| near(i) >= OFTEN && near(i) * 2 >= idles.len() - i).max_by_key(|&i| near(i))?;
    Some(idles[i + near(i) / 2])
}

pub fn report(v: &[Start], now: f64) -> Option<Report> {
    let newest = v.last()?.clone();
    let loads: Vec<f64> = v.iter().filter_map(Start::load).collect();
    let loading: f64 = loads.iter().sum();
    let mean = if loads.is_empty() { 0.0 } else { loading / loads.len() as f64 };
    let today: Vec<&Start> = v.iter().filter(|s| crate::ui::day(s.at) == crate::ui::day(now)).collect();
    let timed = v.iter().rev().find_map(|s| Some((s.model.clone(), timer(v, &s.model)?)));
    let (model, idle) = timed.map_or((newest.model.clone(), None), |(m, i)| (m, Some(i)));
    let by_timer = |s: &Start| s.idle().filter(|i| s.model == model && idle.is_some_and(|t| (i - t).abs() <= slack(t)));
    // (time without work until the next start of the same model, how long it did stay, that loading)
    let gaps: Vec<(f64, f64, f64)> = v
        .windows(2)
        .filter(|w| w[0].model == w[1].model)
        .filter_map(|w| {
            let i = by_timer(&w[0])?;
            Some((w[1].at - (w[0].stop? - i), i, w[1].load().unwrap_or(mean)))
        })
        .collect();
    // every idle stop costs, also those after which something else was started
    let stays: Vec<(f64, f64)> = v
        .iter()
        .enumerate()
        .filter_map(|(k, s)| {
            let i = by_timer(s)?;
            Some((i, v.get(k + 1).map_or(now, |n| n.at) - (s.stop? - i)))
        })
        .collect();
    let mut savings: Vec<Saving> = LIMITS
        .iter()
        .filter(|&&l| idle.is_some_and(|i| l > i * 1.05))
        .map(|&limit| {
            let saved = gaps.iter().filter(|g| g.0 > g.1 && g.0 < limit);
            Saving {
                limit,
                starts: saved.clone().count(),
                loading: saved.map(|g| g.2).sum(),
                extra: stays.iter().map(|(i, until)| (limit.min(*until) - i).max(0.0)).sum(),
            }
        })
        .collect();
    // waiting still longer brings nothing more
    savings.dedup_by(|b, a| a.starts > 0 && a.starts == b.starts);
    Some(Report {
        starts: v.len(),
        since: v[0].at,
        loading,
        mean,
        longest: loads.iter().copied().fold(0.0, f64::max),
        today: (today.len(), today.iter().filter_map(|s| s.load()).sum()),
        newest: Some(newest),
        model,
        idle,
        again: gaps.len(),
        savings,
    })
}

impl Report {
    /// The shortest idle time that saves most of what can be saved, if it is worth it.
    pub fn best(&self) -> Option<&Saving> {
        let most = self.savings.iter().map(|s| s.starts).max()?;
        self.savings.iter().find(|s| s.starts >= 3 && s.starts * 10 >= most * 7)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Starts at `at`, is ready 10 s later, works until `last` and stops at `stop`.
    fn run(p: &mut Parser, pid: u32, model: &str, at: f64, last: f64, stop: f64) {
        p.feed(pid, at, "0.00.091.795 I srv  llama_server: initializing ...");
        p.feed(pid, at, &format!("0.00.1 I srv    load_model: loading model '/home/me/{model}.gguf'"));
        p.feed(pid, at + 9.8, "0.19.6 I srv    load_model: initializing, n_slots = 1, n_ctx_slot = 1048576");
        p.feed(pid, at + 10.0, "0.19.8 I srv  server_run_i: model loaded");
        p.feed(pid, last, "1.1 I slot      release: id  0 | task 3 | stop processing: n_tokens = 303129, truncated = 0");
        p.feed(pid, stop, "9.1 I srv    operator(): operator(): cleaning up before exit...");
    }

    #[test]
    fn idle_times_and_what_they_cost() {
        let mut p = Parser::default();
        run(&mut p, 1, "A", 1000.0, 2000.0, 2600.0);
        // 15 minutes after the last work of the one before
        run(&mut p, 2, "A", 2900.0, 3000.0, 3600.0);
        // another model, that one had to go anyway
        run(&mut p, 3, "B", 3700.0, 4000.0, 4100.0);
        run(&mut p, 4, "A", 4700.0, 5000.0, 5610.0);
        // stopped by hand: no idle time saves this one
        run(&mut p, 5, "A", 12_000.0, 12_100.0, 12_300.0);
        run(&mut p, 6, "A", 12_400.0, 12_500.0, 13_100.0);
        assert_eq!(report(&p.starts, 20_000.0).unwrap().idle, None);
        run(&mut p, 7, "A", 13_400.0, 13_500.0, 14_100.0);
        let r = report(&p.starts, 20_000.0).unwrap();
        assert_eq!((r.starts, r.loading, r.mean, r.idle, r.again), (7, 70.0, 10.0, Some(600.0), 3));
        let s = |l: f64| r.savings.iter().find(|s| s.limit == l).map(|s| (s.starts, s.loading));
        assert_eq!((s(600.0), s(900.0), s(1800.0), s(7200.0)), (None, Some((0, 0.0)), Some((2, 20.0)), Some((3, 30.0))));
        // 300 s until 2 and 7, 100 s until 3, then half an hour less 10 minutes twice
        assert_eq!(r.savings.iter().find(|s| s.limit == 1800.0).unwrap().extra, 300.0 + 100.0 + 1190.0 + 300.0 + 1200.0);
        assert_eq!(r.best().map(|b| b.limit), Some(7200.0));
        assert_eq!((p.starts[0].model.as_str(), report(&[], 1.0)), ("A", None));
    }

    #[test]
    fn a_server_that_sleeps_loads_again() {
        let mut p = Parser::default();
        p.feed(7, 5.0, "a line of a server whose start was long ago: stop processing");
        run(&mut p, 1, "A", 1000.0, 2000.0, f64::NAN);
        p.starts[0].stop = None;
        for x in ["que    entering sleeping state", "srv  server is entering sleeping state"] {
            p.feed(1, 2300.0, x);
        }
        for x in ["que    exiting sleeping state", "srv  server is exiting sleeping state"] {
            p.feed(1, 2400.0, x);
        }
        p.feed(1, 2412.0, "srv    load_model: initializing, n_slots = 1");
        assert_eq!(p.starts.len(), 2);
        assert_eq!((p.starts[1].load(), p.starts[1].model.as_str(), p.starts[0].idle()), (Some(12.0), "A", Some(300.0)));
        let same = merge(&p.starts, [Start { pid: 1, at: 1001.0, ..Default::default() }, Start { pid: 9, at: 1.0, ..Default::default() }].iter());
        assert_eq!(same.iter().map(|s| s.pid).collect::<Vec<_>>(), [9, 1, 1]);
    }

    #[test]
    fn lines_of_the_journal() {
        assert_eq!(split("1798641211.900633 host run-server.sh[41]: 548.4 I slot"), Some((1798641211.900633, 41, "548.4 I slot")));
        assert_eq!(split("-- Boot --"), None);
    }

    /// The numbers of this machine: cargo test real_starts -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_starts() {
        let v = read().unwrap();
        println!("{:#?}", report(&v, crate::now()));
        for s in &v {
            println!("{} {} load {:?} idle {:?}", crate::ui::clock(s.at), s.model, s.load(), s.idle());
        }
    }
}
