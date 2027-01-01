//! llama-server log parsing: turns log lines into requests, live rates and problems.

use std::collections::{BTreeMap, VecDeque};

const MAX_LINES: usize = 5000;
const MAX_DONE: usize = 2000;

#[derive(Clone, Debug)]
pub struct Line {
    /// unix time, if known
    pub at: Option<f64>,
    /// 'I', 'W', 'E', 'D', or ' ' when the line has no level
    pub level: char,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Req {
    pub task: i64,
    pub slot: i64,
    pub start: f64,
    pub end: Option<f64>,
    pub saw_launch: bool,
    /// prompt tokens reused from the cache
    pub cached: Option<u64>,
    /// prompt tokens evaluated (cache hits excluded) and the time that took
    pub prompt_tok: u64,
    pub prompt_ms: f64,
    pub gen_tok: u64,
    pub gen_ms: f64,
    pub thinking: Option<u64>,
    pub accepted: u64,
    pub drafted: u64,
    /// tokens in the slot when it was released
    pub ctx_end: Option<u64>,
    pub truncated: bool,
    pub cancelled: bool,
    /// live values, only while the request runs
    pub progress: Option<f64>,
    pub live_prompt_tps: Option<f64>,
    pub live_gen_tps: Option<f64>,
}

impl Req {
    pub fn prompt_tps(&self) -> Option<f64> {
        rate(self.prompt_tok, self.prompt_ms)
    }
    pub fn gen_tps(&self) -> Option<f64> {
        rate(self.gen_tok, self.gen_ms).or(self.live_gen_tps)
    }
    pub fn acceptance(&self) -> Option<f64> {
        (self.drafted > 0).then_some(self.accepted as f64 / self.drafted as f64)
    }
}

fn rate(tok: u64, ms: f64) -> Option<f64> {
    (tok > 0 && ms > 0.0).then_some(tok as f64 * 1000.0 / ms)
}

#[derive(Clone, Debug, Default)]
pub struct Totals {
    pub requests: u64,
    pub cancelled: u64,
    pub prompt_tok: u64,
    pub prompt_ms: f64,
    pub cached_tok: u64,
    pub gen_tok: u64,
    pub gen_ms: f64,
    pub accepted: u64,
    pub drafted: u64,
}

#[derive(Default)]
pub struct LogState {
    /// unix time at which the server process started; log stamps count from there
    pub start_epoch: Option<f64>,
    pub lines: VecDeque<Line>,
    pub active: BTreeMap<i64, Req>,
    pub done: VecDeque<Req>,
    pub totals: Totals,
    pub warnings: u64,
    pub errors: u64,
    pub last_error: Option<Line>,
    /// true once a request was seen, so an empty `active` means idle
    pub tracks_requests: bool,
    /// layers on the GPU, and all of them
    pub offloaded: Option<(u64, u64)>,
    /// when this server loaded its model
    pub starts: crate::starts::Parser,
}

impl LogState {
    pub fn new(start_epoch: Option<f64>) -> Self {
        Self { start_epoch, ..Default::default() }
    }

    pub fn feed(&mut self, raw: &str, now: f64) {
        let raw = sanitize(raw);
        if raw.trim().is_empty() {
            return;
        }
        let (stamp, level, text) = split_prefix(&raw);
        // an appended log file can hold earlier runs: their stamps count from another start
        if text.contains("llama_server: initializing") {
            *self = Self::new(self.start_epoch);
        }
        let at = match (self.start_epoch, stamp) {
            (Some(s), Some(t)) => Some(s + t),
            _ => None,
        };
        let line = Line { at, level, text: text.to_string() };
        match level {
            'W' => self.warnings += 1,
            'E' => {
                self.errors += 1;
                self.last_error = Some(line.clone());
            }
            _ => {}
        }
        self.track(text, at.unwrap_or(now));
        self.starts.feed(0, at.unwrap_or(now), text);
        if text.contains("layers to GPU")
            && let Some((a, b)) = text.split_once("offloaded ").and_then(|t| t.1.split(' ').next()?.split_once('/'))
            && let (Ok(a), Ok(b)) = (a.parse(), b.parse())
        {
            // a draft model has its own line, after the one of the main model
            self.offloaded = self.offloaded.or(Some((a, b)));
        }
        self.lines.push_back(line);
        if self.lines.len() > MAX_LINES {
            self.lines.pop_front();
        }
    }

    fn track(&mut self, text: &str, at: f64) {
        if let Some(id) = num_after(text, "cancel task, id_task =") {
            if let Some(r) = self.active.values_mut().find(|r| r.task == id as i64) {
                r.cancelled = true;
            }
            return;
        }
        let Some((slot, task, msg)) = split_slot(text) else { return };
        if task < 0 {
            return;
        }
        self.tracks_requests = true;

        let stale = self.active.get(&slot).is_some_and(|r| r.task != task);
        if stale {
            self.finish(slot, at);
        }
        let r = self.active.entry(slot).or_insert_with(|| Req { task, slot, start: at, ..Default::default() });

        if msg.starts_with("processing task") {
            r.saw_launch = true;
            r.start = at;
        } else if msg.starts_with("prompt with") {
            // "prompt with 39660 tokens: the first 39581 are known, 39581 are reused"
            r.cached = num_after(msg, "are known,").map(|n| n as u64);
        } else if msg.starts_with("prompt processing") {
            r.progress = num_after(msg, "progress =");
            r.live_prompt_tps = num_after(msg, "s /");
        } else if msg.starts_with("n_gen =") {
            r.progress = None;
            r.live_prompt_tps = None;
            r.gen_tok = num_after(msg, "n_gen =").unwrap_or(0.0) as u64;
            r.live_gen_tps = num_after(msg, "tg_3s =").or(num_after(msg, "tg ="));
        } else if msg.starts_with("prompt eval time") {
            r.prompt_ms = num_after(msg, "=").unwrap_or(0.0);
            r.prompt_tok = num_after(msg, "ms /").unwrap_or(0.0) as u64;
        } else if msg.starts_with("eval time") {
            r.gen_ms = num_after(msg, "=").unwrap_or(0.0);
            r.gen_tok = num_after(msg, "ms /").unwrap_or(0.0) as u64;
        } else if msg.starts_with("total time") && !r.saw_launch {
            r.start = at - num_after(msg, "=").unwrap_or(0.0) / 1000.0;
        } else if msg.starts_with("thinking =") {
            r.thinking = num_after(msg, "=").map(|n| n as u64);
        } else if msg.starts_with("draft acceptance") {
            r.accepted = num_after(msg, "(").unwrap_or(0.0) as u64;
            r.drafted = num_after(msg, "accepted /").unwrap_or(0.0) as u64;
        } else if msg.starts_with("stop processing") {
            r.ctx_end = num_after(msg, "n_tokens =").map(|n| n as u64);
            r.truncated = num_after(msg, "truncated =").is_some_and(|n| n != 0.0);
            self.finish(slot, at);
        }
    }

    fn finish(&mut self, slot: i64, at: f64) {
        let Some(mut r) = self.active.remove(&slot) else { return };
        r.end = Some(at);
        r.progress = None;
        let t = &mut self.totals;
        t.requests += 1;
        t.cancelled += r.cancelled as u64;
        t.prompt_tok += r.prompt_tok;
        t.prompt_ms += r.prompt_ms;
        t.cached_tok += r.cached.unwrap_or(0);
        t.gen_tok += r.gen_tok;
        t.gen_ms += r.gen_ms;
        t.accepted += r.accepted;
        t.drafted += r.drafted;
        self.done.push_back(r);
        if self.done.len() > MAX_DONE {
            self.done.pop_front();
        }
    }
}

/// Log text is untrusted: drop escape sequences and control characters before it reaches the terminal.
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.peek() == Some(&'[') {
                it.next();
                for c in it.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
        } else if c == '\t' || c == '\n' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// "48.31.982.234 I slot ..." -> (seconds since start, level, rest). The stamp is min.sec.ms.us
fn split_prefix(s: &str) -> (Option<f64>, char, &str) {
    let mut rest = s.trim_start();
    let mut stamp = None;
    if let Some((first, tail)) = rest.split_once(' ') {
        let p: Vec<u64> = first.split('.').map_while(|x| x.parse().ok()).collect();
        if p.len() == 4 && first.split('.').count() == 4 {
            stamp = Some(p[0] as f64 * 60.0 + p[1] as f64 + p[2] as f64 / 1e3 + p[3] as f64 / 1e6);
            rest = tail.trim_start();
        }
    }
    let b = rest.as_bytes();
    if b.len() > 1 && b"IWED".contains(&b[0]) && b[1] == b' ' {
        return (stamp, b[0] as char, rest[2..].trim_end());
    }
    // some lines say it themselves
    let level = match rest.split(':').next() {
        Some("WARNING" | "warning") => 'W',
        Some("ERROR" | "error") => 'E',
        _ => ' ',
    };
    (stamp, level, rest.trim_end())
}

/// "slot print_timing: id  0 | task 3807 | message" -> (0, 3807, "message")
fn split_slot(s: &str) -> Option<(i64, i64, &str)> {
    if !s.starts_with("slot ") {
        return None;
    }
    let mut p = s.splitn(3, " | ");
    let slot = num_after(p.next()?, ": id")?;
    let task = num_after(p.next()?, "task")?;
    Some((slot as i64, task as i64, p.next()?.trim_start()))
}

/// The first number right after `key` (spaces skipped).
pub fn num_after(s: &str, key: &str) -> Option<f64> {
    let s = s[s.find(key)? + key.len()..].trim_start();
    let end = s.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && c == '-'))).map_or(s.len(), |(i, _)| i);
    s[..end].trim_end_matches('.').parse().ok()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    // real lines from llama-server
    pub const FULL: &str = "\
46.21.379.220 I srv  handle_compl: 1 parts of earlier replies keep the tokens of the model
46.21.381.119 I slot       select: id  0 | task -1 | selected slot by LCP similarity, f_sim_best = 0.998 (> 0.100 thold), f_keep = 0.988
46.21.383.652 I slot launch_slot_: id  0 | task 3807 | processing task, is_child = 0
46.21.385.000 I slot   operator(): id  0 | task 3807 | prompt with 39660 tokens: the first 39581 are known, 39581 are reused
46.21.500.000 I slot print_timing: id  0 | task 3807 | prompt processing, n_tokens =    136, progress = 0.50, t =   3.33 s / 40.83 tokens per second
46.24.862.406 I slot print_timing: id  0 | task 3807 | n_gen =    133, tg =  43.06 t/s, tg_3s =  43.38 t/s
46.33.768.843 I slot print_timing: id  0 | task 3807 | prompt eval time =     413.04 ms /    79 tokens (    5.23 ms per token,   191.27 tokens per second)
46.33.768.849 I slot print_timing: id  0 | task 3807 |        eval time =   11972.11 ms /   715 tokens (   16.77 ms per token,    59.64 tokens per second)
46.33.768.850 I slot print_timing: id  0 | task 3807 |       total time =   12385.15 ms /   794 tokens
46.33.768.851 I slot print_timing: id  0 | task 3807 |         thinking =        600    /   715 tokens
46.33.768.851 I slot print_timing: id  0 | task 3807 |    graphs reused =       3710
46.33.768.856 I slot print_timing: id  0 | task 3807 | draft acceptance = 0.75806 (  564 accepted /   744 generated), mean len =  4.76
46.33.770.384 I slot      release: id  0 | task 3807 | stop processing: n_tokens = 40374, truncated = 0
";

    fn fed(s: &str) -> LogState {
        let mut l = LogState::new(Some(1000.0));
        s.lines().for_each(|x| l.feed(x, 5.0));
        l
    }

    #[test]
    fn lines_without_a_level_can_say_it() {
        let level = |s| split_prefix(s).1;
        assert_eq!((level("WARNING: odd"), level("ERROR: bad"), level("the WARNING: x"), level("I WARNING: x")), ('W', 'E', ' ', 'I'));
    }

    #[test]
    fn full_request() {
        let l = fed(FULL);
        assert!(l.active.is_empty());
        let r = &l.done[0];
        assert_eq!((r.task, r.slot, r.cached), (3807, 0, Some(39581)));
        assert_eq!((r.prompt_tok, r.gen_tok, r.thinking), (79, 715, Some(600)));
        assert_eq!((r.accepted, r.drafted, r.ctx_end), (564, 744, Some(40374)));
        assert!((r.gen_tps().unwrap() - 59.72).abs() < 0.1);
        assert!((r.prompt_tps().unwrap() - 191.27).abs() < 0.1);
        assert!((r.start - (1000.0 + 46.0 * 60.0 + 21.383652)).abs() < 1e-6);
        assert_eq!(l.totals.requests, 1);
    }

    #[test]
    fn live_values() {
        let upto = |n: usize| fed(&FULL.lines().take(n).collect::<Vec<_>>().join("\n"));
        let l = upto(5);
        assert_eq!(l.active[&0].progress, Some(0.5));
        assert_eq!(l.active[&0].live_prompt_tps, Some(40.83));
        let l = upto(6);
        assert_eq!(l.active[&0].progress, None);
        assert_eq!(l.active[&0].live_gen_tps, Some(43.38));
    }

    #[test]
    fn cancelled_request_keeps_last_count() {
        let l = fed("48.51.980.767 I slot launch_slot_: id  0 | task 105707 | processing task, is_child = 0
48.59.245.843 I slot print_timing: id  0 | task 105707 | n_gen =   1192, tg = 198.18 t/s, tg_3s = 192.14 t/s
48.59.674.690 W srv          stop: cancel task, id_task = 105707
48.59.688.346 I slot      release: id  0 | task 105707 | stop processing: n_tokens = 450731, truncated = 0");
        let r = &l.done[0];
        assert!(r.cancelled);
        assert_eq!((r.gen_tok, r.gen_tps()), (1192, Some(192.14)));
        assert_eq!((l.totals.cancelled, l.warnings), (1, 1));
    }

    #[test]
    fn joined_in_the_middle_and_restart() {
        // the tail of a file starts inside a request
        let mut l = fed(&FULL.lines().skip(6).collect::<Vec<_>>().join("\n"));
        assert!((l.done[0].start - (1000.0 + 46.0 * 60.0 + 33.76885 - 12.38515)).abs() < 1e-3);
        l.feed("0.00.043.067 I srv  llama_server: initializing ...", 0.0);
        assert!(l.done.is_empty());
        assert_eq!(l.totals.requests, 0);
    }

    #[test]
    fn prefix_forms() {
        assert_eq!(split_prefix("124.14.500.000 W srv x"), (Some(124.0 * 60.0 + 14.5), 'W', "srv x"));
        assert_eq!(split_prefix("plain text"), (None, ' ', "plain text"));
        assert_eq!(split_prefix("E bad"), (None, 'E', "bad"));
        assert_eq!(sanitize("\x1b[31mred\x1b[0m\x07 a\tb"), "red a b");
        assert_eq!(num_after("x = -1.5 y", "x ="), Some(-1.5));
        assert_eq!(num_after("x = abc", "x ="), None);
    }

    #[test]
    fn hostile_lines_do_not_panic() {
        for s in ["slot", "slot : id", "slot a: id é | task | ", "slot x: id 1 | task 2 | ", "1.2.3 I", "W ", "é.é", "slot x: id 1 | task 5 | n_gen ="] {
            fed(s);
        }
    }
}
