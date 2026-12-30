//! Why a prompt was not found in the cache: where it stops being the same as an earlier one.
//!
//! The server keeps what it has read for as long as the next prompt begins the same way. One
//! changed character near the start, such as a time of day in the system prompt, makes it read
//! everything behind it again.

use crate::tap::{Kind, Msg, Talk, Usage};

#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    /// the earlier prompt is all there, with more behind it
    Grew(Answer),
    /// the same prompt again, or only the beginning of it
    Repeated,
    /// message `msg` is another one, from character `at` on
    Changed {
        msg: usize,
        role: String,
        at: usize,
        was: String,
        now: String,
    },
    /// `n` messages are missing, from `msg` on
    Removed {
        msg: usize,
        n: usize,
    },
    Added {
        msg: usize,
        n: usize,
    },
    /// another conversation, with the same first `msg` messages
    Other {
        msg: usize,
    },
}

/// What became of the last answer in the next prompt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Same,
    NoThinking,
    Different,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// when the earlier request began
    pub since: f64,
    pub why: Why,
    /// characters of this prompt that are the same, and of all
    pub same: usize,
    pub all: usize,
}

/// how much is shown before and after the place of a change
const BEFORE: usize = 24;
const AFTER: usize = 60;

fn snippet(s: &str, at: usize) -> String {
    let from = s[..at].char_indices().rev().nth(BEFORE - 1).map_or(0, |c| c.0);
    let to = s[at..].char_indices().nth(AFTER).map_or(s.len(), |c| at + c.0);
    let cut = |c: bool| if c { "…" } else { "" };
    format!("{}{}{}", cut(from > 0), s[from..to].replace('\n', "⏎"), cut(to < s.len()))
}

pub fn compare(old: &Talk, new: &[Msg]) -> Change {
    let was = &old.all;
    let n = was.iter().zip(new).take_while(|(a, b)| a == b).count();
    let len = |m: &[Msg]| m.iter().map(|m| m.1.len()).sum::<usize>();
    let mut same = len(&new[..n]);
    let why = if n == new.len() {
        Why::Repeated
    } else if n == was.len() {
        let (a, len) = answer(old, &new[n..]);
        same += len;
        Why::Grew(a)
    } else {
        let (a, b) = (&was[n], &new[n]);
        let near = |l: &[Msg], m: &Msg| l.iter().skip(1).position(|x| x == m && x.1.len() > 1).map(|i| i + 1);
        let common =
            if a.0 == b.0 { a.1.char_indices().zip(b.1.chars()).take_while(|(x, y)| x.1 == *y).last().map_or(0, |(x, _)| x.0 + x.1.len_utf8()) } else { 0 };
        let fixed = |m: &Msg| matches!(m.0.as_str(), "system" | "developer" | "tools");
        if let Some(k) = near(&was[n..], b) {
            Why::Removed { msg: n, n: k }
        } else if let Some(k) = near(&new[n..], a) {
            Why::Added { msg: n, n: k }
        } else if was[..n].iter().all(fixed) && !fixed(b) && common * 3 < a.1.len().min(b.1.len()) || n == 0 && common < 20 {
            Why::Other { msg: n }
        } else {
            same += common;
            Why::Changed { msg: n, role: b.0.clone(), at: a.1[..common].chars().count(), was: snippet(&a.1, common), now: snippet(&b.1, common) }
        }
    };
    Change { since: old.start, why, same, all: len(new) }
}

/// Is the answer to `old` in the next prompt as it was? With the number of characters that are.
fn answer(old: &Talk, next: &[Msg]) -> (Answer, usize) {
    let part = |k: Kind| old.out.iter().filter(|o| o.0 == k).map(|o| o.1.trim()).collect::<String>();
    let sent = |role: &str| {
        let own = next.iter().take_while(|m| matches!(m.0.as_str(), "assistant" | "thinking" | "tool call"));
        own.filter(|m| m.0 == role).map(|m| m.1.trim()).collect::<String>()
    };
    let (thinking, text) = (part(Kind::Thinking), part(Kind::Answer));
    if sent("assistant") != text {
        (Answer::Different, 0)
    } else if !thinking.is_empty() && sent("thinking") != thinking {
        (Answer::NoThinking, 0)
    } else {
        (Answer::Same, thinking.len() + text.len())
    }
}

/// The verdict on one request.
#[derive(Debug, PartialEq)]
pub struct Verdict {
    /// a lot was read that could have come from the cache
    pub bad: bool,
    pub text: String,
}

pub fn verdict(c: &Change, u: Option<&Usage>) -> Verdict {
    let place = |msg: usize| format!("message {}", msg + 1);
    let mut text = match &c.why {
        Why::Grew(Answer::Same) => "the prompt only grew".to_string(),
        Why::Grew(Answer::NoThinking) => "the prompt grew, without the thinking of the last answer".into(),
        Why::Grew(Answer::Different) => "the prompt grew, but the last answer came back changed".into(),
        Why::Repeated => "the same prompt as before".into(),
        Why::Changed { role, at, .. } if role == "system" || role == "developer" => format!("the system prompt changed at character {}", at + 1),
        Why::Changed { role, at, .. } if role == "tools" => format!("the list of tools changed at character {}", at + 1),
        Why::Changed { msg, role, at, .. } => format!("{} ({role}) changed at character {}", place(*msg), at + 1),
        Why::Removed { msg, n } => format!("{n} older message{} removed, from {} on", if *n == 1 { " was" } else { "s were" }, place(*msg)),
        Why::Added { msg, n } => format!("{n} message{} put in before {}", if *n == 1 { " was" } else { "s were" }, place(*msg)),
        Why::Other { msg: 0 } => "another conversation".into(),
        Why::Other { msg } => format!("another conversation with the same first {msg} message{}", if *msg == 1 { "" } else { "s" }),
    };
    let mut bad = matches!(c.why, Why::Changed { .. } | Why::Removed { .. } | Why::Added { .. }) && c.all - c.same.min(c.all) > 4000;
    if let Some(u) = u {
        let all = (u.cached + u.read) as f64;
        let could = all * c.same as f64 / c.all.max(1) as f64;
        // the text was the same, so it is not the program that asked
        if could - u.cached as f64 > (0.3 * could).max(1000.0) {
            bad = true;
            text = format!("{text}, but the server had dropped its cache (another request, a restart, or a model that cannot go back)");
        } else if (u.read as f64) < 1000.0 {
            bad = false;
        }
    }
    Verdict { bad, text }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tap::{End, tests::talk};
    use std::sync::Arc;

    fn msgs(l: &[(&str, &str)]) -> Vec<Msg> {
        l.iter().map(|m| Arc::new((m.0.to_string(), m.1.to_string()))).collect()
    }

    fn why(old: &[(&str, &str)], out: &[(Kind, &str)], new: &[(&str, &str)]) -> Change {
        let t = talk(1, out.iter().map(|o| (o.0, o.1.to_string())).collect(), old.iter().map(|m| (m.0, m.1.to_string())).collect(), End::Done);
        compare(&t, &msgs(new))
    }

    #[test]
    fn finds_the_reason() {
        let old = [("system", "You are kind. It is 12:01 now. Be brief."), ("user", "one"), ("assistant", "first"), ("user", "two")];
        let with = |l: &[(&'static str, &'static str)]| [&old[..], l].concat();
        let out = [(Kind::Thinking, "hm"), (Kind::Answer, "second")];
        assert_eq!(why(&old, &out, &with(&[("thinking", "hm"), ("assistant", "second"), ("user", "x")])).why, Why::Grew(Answer::Same));
        assert_eq!(why(&old, &out, &with(&[("assistant", "second"), ("user", "x")])).why, Why::Grew(Answer::NoThinking));
        assert_eq!(why(&old, &out, &with(&[("assistant", "2nd"), ("user", "x")])).why, Why::Grew(Answer::Different));
        assert_eq!(why(&old, &out, &old).why, Why::Repeated);
        let mut new = old;
        new[0].1 = "You are kind. It is 12:02 now. Be brief.";
        let c = why(&old, &out, &new);
        assert_eq!(c.why, Why::Changed { msg: 0, role: "system".into(), at: 24, was: "You are kind. It is 12:01 now. Be brief.".into(), now: new[0].1.into() });
        assert_eq!((c.same, verdict(&c, None).text.as_str()), (24, "the system prompt changed at character 25"));
        assert_eq!(why(&old, &out, &[old[0], old[3]]).why, Why::Removed { msg: 1, n: 2 });
        assert_eq!(why(&old, &out, &[old[0], ("user", "new"), old[1]]).why, Why::Added { msg: 1, n: 1 });
        assert_eq!(why(&old, &out, &[old[0], ("user", "zzz")]).why, Why::Other { msg: 1 });
        assert_eq!(why(&old, &out, &[("system", "Quite another one.")]).why, Why::Other { msg: 0 });
    }

    #[test]
    fn tells_who_is_to_blame() {
        let long = "x".repeat(40_000);
        let c = why(&[("system", &long), ("user", "a")], &[], &[("system", &long), ("user", "a"), ("user", "b")]);
        let u = |cached, read| Usage { cached, read, ..Default::default() };
        assert!(!verdict(&c, Some(&u(9990, 10))).bad);
        let v = verdict(&c, Some(&u(0, 10_000)));
        assert!(v.bad && v.text.contains("dropped its cache"), "{v:?}");
        let c = why(&[("system", &format!("a{long}"))], &[], &[("system", &format!("b{long}"))]);
        // too little in common to call it the same one
        assert_eq!(c.why, Why::Other { msg: 0 });
        let c = why(&[("system", &format!("{}1{long}", "p".repeat(30)))], &[], &[("system", &format!("{}2{long}", "p".repeat(30)))]);
        assert!(verdict(&c, None).bad && verdict(&c, Some(&u(8, 10_000))).bad);
    }

    #[test]
    fn snippets_are_short() {
        let s = format!("{}é日{}", "a\n".repeat(40), "b".repeat(100));
        let t = snippet(&s, 80);
        assert!(t.starts_with('…') && t.ends_with('…') && t.contains("⏎é日") && t.chars().count() == BEFORE + AFTER + 2, "{t}");
    }
}
