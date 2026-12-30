//! Things worth a word when nobody looks: a long answer is done, the server is gone, the memory
//! is nearly full, or a model goes round in circles.

use crate::tap::{End, Kind, Talk};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// this much of the end of a text is looked at
const TAIL: usize = 8000;

/// Does the end of the text repeat itself?
pub fn repeats(text: &str) -> Option<String> {
    let from = text.len().saturating_sub(TAIL);
    let from = (from..=text.len()).find(|&i| text.is_char_boundary(i))?;
    let t = text[from..].trim_end();
    // Word for word: how long is the end that goes on with a period? The prefix function of the
    // text read backwards tells the shortest period of each end.
    let r: Vec<char> = t.chars().rev().collect();
    let mut pi = vec![0usize; r.len()];
    let mut best: Option<(usize, usize)> = None;
    for i in 1..r.len() {
        let mut k = pi[i - 1];
        while k > 0 && r[i] != r[k] {
            k = pi[k - 1];
        }
        pi[i] = k + (r[i] == r[k]) as usize;
        let (len, period) = (i + 1, i + 1 - pi[i]);
        // a ruler or the frame of a table is no loop
        let least = if period < 8 { 1500 } else { (period * 4).max(400) };
        if len >= least {
            best = Some((len, period));
        }
    }
    if let Some((len, period)) = best {
        return Some(format!("the same {period} characters, {} times", (len + period / 2) / period));
    }
    // nearly: most of the last lines are the same few
    let lines: Vec<&str> = t.lines().rev().map(str::trim).filter(|l| l.len() > 20).take(40).collect();
    let mut n: HashMap<&str, usize> = HashMap::new();
    lines.iter().for_each(|l| *n.entry(l).or_default() += 1);
    let again: usize = n.values().filter(|&&c| c >= 5).sum();
    let most = n.values().max().copied().unwrap_or(0);
    (lines.len() >= 20 && again * 10 >= lines.len() * 7).then(|| format!("the same lines, up to {most} times"))
}

/// The same tool call in the last three requests of a program.
pub fn same_call(talks: &[Arc<Talk>]) -> Option<(u64, String)> {
    let last = talks.iter().rev().find(|t| t.state == End::Done)?;
    let calls = |t: &Talk| t.out.iter().filter(|o| o.0 == Kind::Tool).map(|o| o.1.clone()).collect::<Vec<_>>();
    let c = calls(last);
    let mut same = talks.iter().rev().filter(|t| t.state == End::Done && t.from == last.from).take_while(|t| calls(t) == c);
    (!c.is_empty() && same.nth(2).is_some()).then(|| (last.id, "the same tool call three times in a row".into()))
}

/// The requests of a server that go round in circles.
pub fn loops(talks: &[Arc<Talk>]) -> Vec<(u64, String)> {
    let running = talks.iter().filter(|t| t.end.is_none());
    let of = |t: &Arc<Talk>| {
        // data in a tool call may well be the same all along
        let (_, s) = t.out.last().filter(|o| matches!(o.0, Kind::Thinking | Kind::Answer))?;
        Some((t.id, repeats(s)?))
    };
    running.filter_map(of).chain(same_call(talks)).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub title: String,
    pub body: String,
}

/// An answer that came to its end. The names are never used again, also not by another server.
pub struct Done {
    pub id: String,
    pub end: f64,
    pub took: f64,
    pub what: String,
}

/// What there is to know about one server.
#[derive(Default)]
pub struct Look {
    pub key: String,
    pub model: String,
    /// it answers
    pub up: bool,
    /// why it does not, once that lasts
    pub down: Option<String>,
    pub done: Vec<Done>,
    /// (id, how)
    pub loops: Vec<(String, String)>,
}

pub struct Watch {
    pub on: bool,
    /// an answer that took this long is worth a word
    pub after: f64,
    born: f64,
    was_up: HashSet<String>,
    /// said already
    told: HashSet<String>,
    low: HashMap<&'static str, bool>,
}

impl Watch {
    pub fn new(on: bool, after: f64, now: f64) -> Self {
        Watch { on, after, born: now, was_up: HashSet::new(), told: HashSet::new(), low: HashMap::new() }
    }

    /// `memory`: name, free bytes, bytes at which it is nearly full. `quiet`: the user looks at it.
    pub fn check(&mut self, servers: &[Look], memory: &[(&'static str, u64, u64)], quiet: bool) -> Vec<Notice> {
        let mut out = vec![];
        let mut say = |title: String, body: String| out.push(Notice { title, body });
        for s in servers {
            if s.up {
                self.was_up.insert(s.key.clone());
            } else if let Some(why) = &s.down
                && self.was_up.remove(&s.key)
            {
                say("The model server is gone".into(), format!("{}: {why}", s.model));
            }
            for d in s.done.iter().filter(|d| d.end > self.born && d.took >= self.after) {
                if self.told.insert(format!("done {}", d.id)) {
                    say(format!("Answer finished after {}", crate::ui::dur(d.took)), format!("{}{}", s.model, d.what));
                }
            }
            for (id, how) in &s.loops {
                if self.told.insert(format!("loop {id}")) {
                    say("The model seems to repeat itself".into(), format!("{}: {how}", s.model));
                }
            }
        }
        for &(name, free, least) in memory {
            // full from the start is nothing new
            let low = self.low.entry(name).or_insert(free < least);
            if !*low && free < least {
                *low = true;
                say(format!("{name} is nearly full"), format!("{} MiB left", free >> 20));
            } else if free > least * 3 {
                *low = false;
            }
        }
        // what was seen on the screen is not said later
        if quiet || !self.on { vec![] } else { out }
    }
}

/// Through the desktop, or else through the terminal.
pub fn send(n: &Notice) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    // the body may hold simple marks, so the text of others is made harmless
    let body = n.body.replace('&', "&amp;").replace('<', "&lt;");
    let mut c = Command::new("notify-send");
    c.args(["--app-name=llamatop", "--", &n.title, &body]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match c.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            Ok(())
        }
        Err(_) => ratatui::crossterm::execute!(std::io::stdout(), ratatui::crossterm::style::Print(format!("\x1b]9;{}: {}\x07", n.title, n.body))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loops() {
        let some = "First I look at the file. Then I change the second line, and run the tests.\n";
        assert_eq!(repeats(&format!("{some}{}", "But wait, maybe I should check it again. ".repeat(12))), Some("the same 41 characters, 12 times".into()));
        // cut in the middle of a round, and with other letters
        assert!(repeats(&"Ünd noch einmal von vorn, 日本. ".repeat(40)[..900]).is_some());
        let near: String = (0..30).map(|i| format!("Let me look at the parser once more.\nThat is step {i} of my plan now.\n")).collect();
        assert!(repeats(&near).is_none());
        let near: String = (0..30).map(|i| format!("Let me look at the parser once more.\nNo, that is not the reason for it.\n{i}\n")).collect();
        assert!(repeats(&near).unwrap().contains("same lines"));
    }

    #[test]
    fn no_loops() {
        let code: String = (0..80).map(|i| format!("    if x == {i} {{\n        return Some({});\n    }}\n", i * 7)).collect();
        let table: String = (0..60).map(|i| format!("| row {i} | {} | yes |\n", i * i)).collect();
        for s in ["", "short", &"-".repeat(200), &"=".repeat(120), &code, &table, &"ha".repeat(50), &"| --- ".repeat(20)] {
            assert_eq!(repeats(s), None, "{s}");
        }
    }

    #[test]
    fn loops_of_calls() {
        use crate::tap::tests::talk;
        let call = |id, c: &str| talk(id, vec![(Kind::Answer, "a".into()), (Kind::Tool, c.into())], vec![], End::Done);
        let v = vec![call(1, "ls"), call(2, "ls"), call(3, "ls")];
        assert_eq!(super::loops(&v).iter().map(|l| l.0).collect::<Vec<_>>(), [3]);
        assert!(super::loops(&v[1..]).is_empty());
        assert!(super::loops(&[v[0].clone(), v[1].clone(), call(3, "pwd"), call(4, "ls")]).is_empty());
        let run = talk(5, vec![(Kind::Thinking, "Wait, let me check that again. ".repeat(30))], vec![], End::Running);
        assert_eq!(super::loops(&[run])[0].0, 5);
    }

    #[test]
    fn each_thing_is_said_once() {
        let mut w = Watch::new(true, 60.0, 100.0);
        let done = |id: &str, end, took| Done { id: id.into(), end, took, what: ", 12 tokens".into() };
        let mut s = Look {
            key: "k".into(),
            model: "M".into(),
            up: true,
            done: vec![done("1", 90.0, 99.0), done("2", 200.0, 5.0), done("3", 200.0, 75.0)],
            ..Default::default()
        };
        let titles = |v: Vec<Notice>| v.into_iter().map(|n| n.title).collect::<Vec<_>>();
        let see = |w: &mut Watch, s: &Look, free| titles(w.check(std::slice::from_ref(s), &[("VRAM", free, 100)], false));
        assert_eq!(see(&mut w, &s, 1000), ["Answer finished after 1m15s"]);
        assert!(see(&mut w, &s, 1000).is_empty());
        s.loops = vec![("4".into(), "x".into())];
        assert_eq!(see(&mut w, &s, 50), ["The model seems to repeat itself", "VRAM is nearly full"]);
        // around the limit it stays quiet
        assert!(see(&mut w, &s, 150).is_empty() && see(&mut w, &s, 50).is_empty());
        assert!(see(&mut w, &s, 400).is_empty());
        assert_eq!(see(&mut w, &s, 50), ["VRAM is nearly full"]);
        (s.up, s.down) = (false, Some("it ended".into()));
        assert_eq!(see(&mut w, &s, 50), ["The model server is gone"]);
        assert!(see(&mut w, &s, 50).is_empty());
        // seen on the screen: not said again later
        s.done.push(done("5", 300.0, 80.0));
        assert!(w.check(std::slice::from_ref(&s), &[], true).is_empty());
        assert!(see(&mut w, &s, 50).is_empty());
    }
}
