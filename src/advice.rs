//! Do the settings of a server fit what it is used for? Only rules that rest on numbers that
//! were measured here; each piece of advice names them.

use crate::history::Group;
use crate::logs::Req;
use crate::server;
use crate::starts::{Report, whole};
use crate::ui::{count, dur, speed};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Bad,
    /// worth a try
    Try,
    Good,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tip {
    pub level: Level,
    pub text: String,
    /// the numbers behind it
    pub why: String,
}

/// What is known about a server and its use.
#[derive(Default)]
pub struct Facts<'a> {
    pub args: &'a [String],
    pub env: &'a [(String, String)],
    /// tokens for one slot
    pub n_ctx: u64,
    pub slots: u64,
    /// all requests with these settings, and other settings of the same model
    pub here: Option<&'a Group>,
    pub others: Vec<&'a Group>,
    pub done: Vec<&'a Req>,
    pub offloaded: Option<(u64, u64)>,
    pub vram_free: Option<u64>,
    pub swap: u64,
    /// requests that waited for a slot, and for how long in all
    pub waits: (usize, f64),
    pub starts: Option<&'a Report>,
    /// the file of the model, as in the starts
    pub file: String,
    pub no_log: bool,
}

/// fewer requests than this say nothing
const ENOUGH: u64 = 20;
const GIB: u64 = 1 << 30;

impl Facts<'_> {
    /// The value of a setting, from the command line or the environment.
    fn set(&self, flags: &[&str], var: &str) -> Option<&str> {
        server::arg(self.args, flags).or_else(|| self.env.iter().find(|e| e.0 == var).map(|e| e.1.as_str()))
    }

    fn has(&self, flags: &[&str], var: &str) -> bool {
        self.args.iter().any(|a| flags.contains(&a.split('=').next().unwrap_or(a))) || self.env.iter().any(|e| e.0 == var)
    }
}

/// `n` tokens and a quarter more, as a round number.
fn roomy(n: u64) -> u64 {
    (n + n / 4).div_ceil(8192).max(1) * 8192
}

/// The settings of `a` that `b` does not have.
fn only(a: &Group, b: &Group) -> Vec<String> {
    a.setup.flags.iter().filter(|x| !b.setup.flags.contains(x)).cloned().collect()
}

pub fn advice(f: &Facts) -> Vec<Tip> {
    let mut v = vec![];
    let mut say = |level, text: String, why: String| v.push(Tip { level, text, why });
    let known = f.here.filter(|g| g.requests >= ENOUGH);

    // the context
    if f.done.iter().rev().take(200).any(|r| r.truncated) {
        say(Level::Bad, "Make the context larger (-c)".into(), format!("a request was cut off at {} tokens", count(f.n_ctx)));
    } else if let Some(g) = known.filter(|g| g.largest > 0 && f.n_ctx > 0) {
        let share = g.largest as f64 / f.n_ctx as f64;
        let why = format!("the largest of {} requests used {} of {} tokens", g.requests, count(g.largest), count(f.n_ctx));
        // -c is for all slots together, unless they share it
        let given = f.set(&["-c", "--ctx-size"], "LLAMA_ARG_CTX_SIZE").and_then(|c| c.parse::<u64>().ok()).unwrap_or(0);
        let slots = if given > f.n_ctx { given / f.n_ctx } else { 1 };
        let less = roomy(g.largest);
        if share > 0.95 {
            say(Level::Bad, "The context is nearly too small: raise -c".into(), why);
        } else if share < 0.4 && less * 2 <= f.n_ctx {
            say(Level::Try, format!("A smaller context would do and free memory: -c {}", less * slots), why);
        } else {
            say(Level::Good, "context".into(), why);
        }
    }

    // slots
    if f.waits.0 >= 5 && f.waits.1 >= 30.0 && f.slots > 0 {
        say(
            Level::Try,
            format!("More slots: -np {} (without --kv-unified each gets a smaller part of the context)", f.slots + 1),
            format!("{} requests waited for a free slot, {} in all", f.waits.0, dur(f.waits.1)),
        );
    } else if f.slots > 1 && f.done.len() as u64 >= 3 * ENOUGH {
        let mut used: Vec<i64> = f.done.iter().map(|r| r.slot).collect();
        used.sort();
        used.dedup();
        let most = busiest(&f.done);
        let why = format!("at most {most} of {} slots worked at the same time, in {} requests", f.slots, f.done.len());
        // slots that only keep a conversation in the cache are of use too
        if most as u64 * 2 <= f.slots && used.len() as u64 * 2 <= f.slots {
            say(Level::Try, format!("Fewer slots: -np {}", used.len().max(most)), why);
        } else {
            say(Level::Good, "slots".into(), why);
        }
    }

    // drafts
    let max = ["--spec-draft-n-max", "--draft-max", "--draft-n", "--draft"];
    if let Some(g) = known.filter(|g| g.drafts.1 >= 1000) {
        let share = g.drafts.0 as f64 / g.drafts.1 as f64;
        let why = format!("{:.0}% of {} drafted tokens were accepted", share * 100.0, count(g.drafts.1));
        let flag = max.iter().find_map(|m| Some((*m, server::arg(f.args, &[m])?.parse::<u64>().ok()?)));
        // longer drafts that were tried with this model
        let tried = |n: u64| {
            f.others.iter().find(|o| {
                let of = |x: &String| x.split_once(' ').filter(|x| max.contains(&x.0)).and_then(|x| x.1.parse::<u64>().ok());
                o.requests >= ENOUGH && o.setup.flags.iter().filter_map(of).any(|m| m > n)
            })
        };
        match flag {
            _ if share < 0.4 => say(Level::Try, "Shorter drafts, or none: most of that work is thrown away".into(), why),
            Some((name, n)) if share > 0.8 && n < 16 => match tried(n) {
                None => say(Level::Try, format!("Longer drafts: {name} {}", n + 1), why),
                Some(o) => say(Level::Good, "drafts".into(), format!("{why}; longer ones wrote {} t/s", o.write_tps().map_or("–".into(), speed))),
            },
            _ => say(Level::Good, "drafts".into(), why),
        }
    }

    // the cache
    if let Some(g) = known.filter(|g| g.all_read / g.requests >= 1000) {
        let share = g.cached as f64 / (g.cached + g.all_read) as f64;
        let why = format!("{:.0}% of the prompt tokens came from the cache, {} were read", share * 100.0, count(g.all_read));
        if share < 0.3 {
            say(Level::Try, "Much is read again: the Context tab tells why".into(), why);
        } else {
            say(Level::Good, "cache".into(), why);
        }
        // the usual 512 is small for long prompts
        if g.all_read / g.requests >= 4000 && !f.has(&["-ub", "--ubatch-size"], "LLAMA_ARG_UBATCH") {
            say(
                Level::Try,
                "Larger steps when reading: -ub 2048 (takes some more VRAM)".into(),
                format!("a request reads {} new tokens on average, at {} t/s", count(g.all_read / g.requests), g.read_tps().map_or("–".into(), speed)),
            );
        }
    }

    // memory
    if f.swap > 256 << 20 {
        say(Level::Bad, "The server is partly in swap: a smaller model or context".into(), format!("{} MiB are swapped out", f.swap >> 20));
    }
    if let Some(free) = f.vram_free.filter(|&n| n > 2 * GIB) {
        let why = format!("{:.1} GiB of VRAM are free", free as f64 / GIB as f64);
        if let Some((a, b)) = f.offloaded.filter(|(a, b)| a < b) {
            say(Level::Try, "More layers on the GPU (-ngl)".into(), format!("{a} of {b} are there, and {why}"));
        } else if f.has(&["--cpu-moe", "-cmoe", "-ncmoe", "--n-cpu-moe"], "LLAMA_ARG_N_CPU_MOE") {
            say(Level::Try, "Fewer layers with experts on the CPU (--n-cpu-moe)".into(), why);
        }
    }

    // other settings of this model that did better
    if let Some(g) = known.filter(|g| g.written() >= 5000)
        && let Some(now) = g.write_tps()
        && let Some((o, then)) =
            f.others.iter().filter(|o| o.requests >= ENOUGH && o.written() >= 5000).filter_map(|o| Some((o, o.write_tps()?))).max_by(|a, b| a.1.total_cmp(&b.1))
    {
        let why = format!("{} t/s then, {} now", speed(then), speed(now));
        if then > now * 1.1 {
            let (had, has) = (only(o, g), only(g, o));
            let what = match (had.len() + has.len(), o.setup.build == g.setup.build) {
                (0, false) => format!("build {} wrote faster", o.setup.build),
                (1..=6, _) => {
                    let part = |v: Vec<String>, w: &str| if v.is_empty() { String::new() } else { format!(" {w} {}", v.join(" ")) };
                    format!("Other settings wrote faster:{}{}", part(had, "with"), part(has, "without"))
                }
                _ => "Other settings wrote faster, see the History tab".into(),
            };
            say(Level::Try, what, why);
        } else {
            say(Level::Good, "speed".into(), format!("the best other settings wrote {} t/s, these {}", speed(then), speed(now)));
        }
    }

    // cold starts
    if let Some((r, b)) = f.starts.filter(|r| r.model == f.file).and_then(|r| Some((r, r.best()?))) {
        let at = r.idle.map_or(String::new(), |i| format!(" instead of {}", dur(i)));
        let flag =
            if f.has(&["--sleep-idle-seconds"], "LLAMA_ARG_SLEEP_IDLE_SECONDS") { format!(" (--sleep-idle-seconds {})", b.limit) } else { String::new() };
        say(
            Level::Try,
            format!("Let it stay for {} without work{at}{flag}", whole(b.limit)),
            format!("would have saved {} starts and {} of loading, for {} more in memory", b.starts, dur(b.loading), dur(b.extra)),
        );
    }
    if f.no_log {
        say(Level::Try, "Start it with --log-file, so that its requests can be counted".into(), "there is no log in reach".into());
    }
    v.sort_by_key(|t| t.level);
    v
}

/// The most requests that ran at the same time.
fn busiest(done: &[&Req]) -> usize {
    let mut e: Vec<(f64, i32)> = done.iter().filter_map(|r| Some([(r.start, 1), (r.end?, -1)])).flatten().collect();
    e.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let (mut n, mut most) = (0, 0);
    for (_, d) in e {
        n += d;
        most = most.max(n);
    }
    most as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{History, Setup};

    /// 30 requests each: (flags, tokens in the context, milliseconds of writing, accepted of 100 drafts)
    fn groups(v: &[(&[&str], u64, f64, u64)]) -> Vec<Group> {
        let mut h = History::open(None, true);
        for (i, (flags, ctx, ms, ok)) in v.iter().enumerate() {
            let setup = Setup { model: "M".into(), flags: flags.iter().map(|f| f.to_string()).collect(), ..Default::default() };
            let req = |task| Req {
                task,
                end: Some(100.0 - i as f64),
                cached: Some(ctx - 5500),
                prompt_tok: 5000,
                prompt_ms: 1000.0,
                gen_tok: 500,
                gen_ms: *ms,
                accepted: *ok,
                drafted: 100,
                ..Default::default()
            };
            h.add(&i.to_string(), &setup, &(0..30).map(req).collect::<Vec<_>>());
        }
        h.groups(&Default::default(), &Default::default())
    }

    fn args(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    fn tries(v: &[Tip]) -> Vec<&str> {
        v.iter().filter(|t| t.level != Level::Good).map(|t| t.text.as_str()).collect()
    }

    #[test]
    fn what_does_not_fit() {
        let g = groups(&[(&["-c 262144", "--spec-draft-n-max 2"], 20_000, 10_000.0, 90), (&["-c 262144"], 20_000, 5000.0, 0)]);
        let a = args("llama-server -c 262144 -np 4 --spec-draft-n-max 2 --cpu-moe");
        let reqs: Vec<Req> = (0..60).map(|i| Req { start: i as f64, end: Some(i as f64 + 1.0), ..Default::default() }).collect();
        let f = Facts {
            args: &a,
            n_ctx: 65_536,
            slots: 4,
            here: Some(&g[0]),
            others: vec![&g[1]],
            done: reqs.iter().collect(),
            vram_free: Some(3 * GIB),
            swap: GIB,
            no_log: true,
            ..Default::default()
        };
        let v = advice(&f);
        assert_eq!(
            tries(&v),
            [
                "The server is partly in swap: a smaller model or context",
                "A smaller context would do and free memory: -c 131072",
                "Fewer slots: -np 1",
                "Longer drafts: --spec-draft-n-max 3",
                "Larger steps when reading: -ub 2048 (takes some more VRAM)",
                "Fewer layers with experts on the CPU (--n-cpu-moe)",
                "Other settings wrote faster: without --spec-draft-n-max 2",
                "Start it with --log-file, so that its requests can be counted",
            ]
        );
        assert_eq!(v.last().unwrap().why, "74% of the prompt tokens came from the cache, 150.0k were read");
    }

    #[test]
    fn what_fits_and_what_nobody_knows() {
        let g = groups(&[(&["--draft-max 4"], 60_000, 5000.0, 90), (&["--draft-max 8"], 60_000, 6000.0, 50)]);
        let a = args("llama-server --draft-max 4 -ub 1024");
        let f = Facts { args: &a, n_ctx: 65_536, slots: 1, here: Some(&g[0]), others: vec![&g[1]], ..Default::default() };
        let v = advice(&f);
        assert_eq!((tries(&v).len(), v.len()), (0, 4), "{v:#?}");
        assert!(v[1].why.contains("longer ones wrote 83.3 t/s"));
        // nothing is said about a server that has done nothing yet
        assert!(advice(&Facts { n_ctx: 4096, slots: 4, args: &a, ..Default::default() }).is_empty());
        let r = Req { truncated: true, ..Default::default() };
        let v = advice(&Facts { n_ctx: 4096, done: vec![&r], waits: (5, 100.0), slots: 1, ..Default::default() });
        assert_eq!((v[0].level, tries(&v).len()), (Level::Bad, 2));
    }

    #[test]
    fn side_by_side() {
        let r = |a: f64, b: f64| Req { start: a, end: Some(b), ..Default::default() };
        let v = [r(0.0, 5.0), r(5.0, 6.0), r(1.0, 3.0), r(2.0, 4.0)];
        assert_eq!((busiest(&v.iter().collect::<Vec<_>>()), busiest(&[])), (3, 0));
    }
}
