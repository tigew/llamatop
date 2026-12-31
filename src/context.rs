//! The Context tab: what a prompt is made of, and what of it came from the cache.

use crate::cache::{self, Why};
use crate::pics::MARK;
use crate::tap::{Talk, Usage};
use crate::ui::{BAD, Bar, DIM, GEN, OK, WARN, clock, count, draw_bar, dur, gauge, panel, position};
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::sync::Arc;

const KINDS: [(&str, Color); 9] = [
    ("system prompt", Color::Magenta),
    ("tool descriptions", Color::LightBlue),
    ("user", Color::Green),
    ("answers", Color::Cyan),
    ("thinking", Color::Blue),
    ("tool calls", Color::Yellow),
    ("tool results", Color::LightRed),
    ("other", Color::Gray),
    ("pictures", Color::White),
];
const PICTURES: usize = 8;

/// bytes of text in a token, as long as nothing better is known
const USUAL: f64 = 3.8;

fn kind(role: &str) -> usize {
    match role {
        "system" | "developer" => 0,
        "tools" => 1,
        "user" => 2,
        "assistant" => 3,
        "thinking" => 4,
        "tool call" => 5,
        "tool" => 6,
        _ => 7,
    }
}

/// The length of the text, and the number of pictures.
fn measure(s: &str) -> (usize, usize) {
    if !s.contains(MARK) {
        return (s.len(), 0);
    }
    s.split('\n').fold((0, 0), |(n, p), l| if l.starts_with(MARK) { (n, p + 1) } else { (n + l.len() + 1, p) })
}

fn total(u: Option<&Usage>) -> Option<f64> {
    u.map(|u| (u.cached + u.read) as f64).filter(|&n| n > 0.0)
}

/// Bytes in a token of this model, from the last request whose count is known.
fn ratio(talks: &[Arc<Talk>]) -> f64 {
    let of = |t: &Arc<Talk>| {
        let n = total(t.usage.as_ref())?;
        let m = t.all.iter().map(|m| measure(&m.1)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        (m.1 == 0 && m.0 > 200).then(|| (m.0 as f64 / n).clamp(0.5, 12.0))
    };
    talks.iter().rev().find_map(of).unwrap_or(USUAL)
}

/// The tokens of a prompt. Only the sum can be known, the shares are estimated from the length of
/// the texts.
struct Parts {
    /// (kind, tokens) of each message
    each: Vec<(usize, f64)>,
    pictures: (usize, f64),
    sum: f64,
    known: bool,
    answer: f64,
}

fn parts(t: &Talk, ratio: f64) -> Parts {
    let m: Vec<(usize, usize)> = t.all.iter().map(|m| measure(&m.1)).collect();
    let (text, pictures) = m.iter().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    let known = total(t.usage.as_ref());
    let guess = text as f64 / ratio;
    let words = match known {
        Some(n) if pictures == 0 => n,
        Some(n) => guess.min(n),
        None => guess,
    };
    let each = t.all.iter().zip(&m).map(|(x, m)| (kind(&x.0), m.0 as f64 * words / text.max(1) as f64)).collect();
    let out: usize = t.out.iter().map(|o| o.1.len()).sum();
    let wrote = t.usage.as_ref().map(|u| u.wrote as f64).filter(|&n| n > 0.0);
    Parts {
        each,
        pictures: (pictures, known.map_or(0.0, |n| n - words)),
        sum: known.unwrap_or(words),
        known: known.is_some(),
        answer: wrote.unwrap_or(out as f64 / ratio),
    }
}

fn one_line(s: &str) -> String {
    let l = s.split('\n').find(|l| !l.trim().is_empty()).unwrap_or("");
    if l.starts_with(MARK) { "[image]".into() } else { l.trim().chars().take(300).collect() }
}

fn explain(t: &Talk) -> Vec<Line<'static>> {
    let mut v = vec![];
    let Some(c) = &t.change else {
        return vec![" The first request with a prompt that llamatop saw, so there is nothing to compare it with.".fg(DIM).into()];
    };
    let r = cache::verdict(c, t.usage.as_ref());
    v.push(Line::from(vec![
        if r.bad { " ↻ ".fg(WARN).bold() } else { " ✔ ".fg(OK).bold() },
        r.text.fg(if r.bad { WARN } else { Color::Reset }).bold(),
        format!("  compared with the request of {}", clock(c.since)).fg(DIM),
    ]));
    if let Why::Changed { was, now, .. } = &c.why {
        v.push(Line::from(vec![" was  ".fg(DIM), was.clone().fg(BAD)]));
        v.push(Line::from(vec![" now  ".fg(DIM), now.clone().fg(OK)]));
    }
    if r.bad && !matches!(c.why, Why::Grew(_) | Why::Repeated) {
        v.push(
            format!(
                " The first {} of {} characters are the same. The server can only reuse what comes before a change.",
                count(c.same as u64),
                count(c.all as u64)
            )
            .fg(DIM)
            .into(),
        );
    }
    v
}

/// Where a list has to begin so that the chosen row is on the screen.
pub fn from_row(chosen: usize, vis: usize, n: usize) -> usize {
    chosen.saturating_sub(vis / 2).min(n.saturating_sub(vis))
}

/// `chosen` counts from the newest request. Returns the scroll bar, and where the rows of requests
/// are with the number of the first one.
pub fn draw(f: &mut Frame, a: Rect, talks: &[Arc<Talk>], chosen: usize, n_ctx: u64) -> (Option<Bar>, Rect, usize) {
    let Some(t) = talks.iter().rev().nth(chosen) else { return (None, Rect::ZERO, 0) };
    // another server has another model
    let near: Vec<Arc<Talk>> = talks.iter().filter(|x| x.who.place == t.who.place).cloned().collect();
    let ratio = ratio(&near);
    let p = parts(t, ratio);
    let about = if p.known { "" } else { "about " };

    // what there is of each kind
    let mut kinds = [(0usize, 0.0f64); 9];
    for (k, n) in &p.each {
        kinds[*k] = (kinds[*k].0 + 1, kinds[*k].1 + n);
    }
    kinds[PICTURES] = p.pictures;
    let used = kinds.iter().filter(|k| k.0 > 0).count() as u16;
    let why = explain(t);
    let [top, mid, low] = Layout::vertical([Constraint::Length(used + 7), Constraint::Length(why.len() as u16 + 2), Constraint::Min(4)]).areas(a);

    let mut title = vec!["Context".bold(), format!("  request of {}", clock(t.start)).into()];
    if !t.from.is_empty() {
        title.push(format!(" for {}", t.from).fg(DIM));
    }
    if chosen > 0 {
        title.push("  looking back, gg follows".fg(WARN));
    }
    let b = panel(title);
    let r = b.inner(top);
    f.render_widget(b, top);
    let w = r.width.saturating_sub(2) as usize;
    let full = p.sum + p.answer;
    let mut l: Vec<Line> = vec![];
    let mut s = vec![" ".into()];
    if n_ctx > 0 {
        let share = full / n_ctx as f64;
        s.extend(gauge(
            share,
            24.min(w / 3),
            if share > 0.95 {
                BAD
            } else if share > 0.8 {
                WARN
            } else {
                GEN
            },
        ));
        s.push(format!(" {:.0}%  ", share * 100.0).bold());
        s.push(format!("{about}{} of {} tokens", count(full as u64), count(n_ctx)).into());
    } else {
        s.push(format!("{about}{} tokens", count(full as u64)).into());
    }
    s.push(format!("  {} prompt + {} answer", count(p.sum as u64), count(p.answer as u64)).fg(DIM));
    l.push(s.into());
    // the prompt from its beginning to its end, and below it what was in the cache
    let mut cells = vec![];
    let mut done = 0.0;
    for (k, n) in &p.each {
        done += n;
        let words = (p.sum - p.pictures.1).max(1.0);
        cells.resize(((done / words * w as f64).round() as usize).min(w), "█".fg(KINDS[*k].1));
    }
    l.push(std::iter::once(" ".into()).chain(cells).collect::<Vec<_>>().into());
    match &t.usage {
        Some(u) if p.known => {
            let n = (u.cached as f64 / p.sum * w as f64).round() as usize;
            l.push(vec![" ".into(), "▀".repeat(n.min(w)).fg(OK), "▀".repeat(w.saturating_sub(n)).fg(WARN)].into());
            let time = if u.read_ms > 0.0 { format!(" in {}", dur(u.read_ms / 1000.0)) } else { String::new() };
            l.push(
                vec![" ▀".fg(OK), format!(" from the cache {}   ", count(u.cached)).into(), "▀".fg(WARN), format!(" read {}{time}", count(u.read)).into()]
                    .into(),
            );
        }
        _ => {
            l.push("".into());
            let s =
                if t.end.is_none() { " The server tells the exact numbers at the end of the answer." } else { " The server did not tell the exact numbers." };
            l.push(s.fg(DIM).into());
        }
    }
    l.push("".into());
    let most = kinds.iter().map(|k| k.1).fold(1.0, f64::max);
    for ((name, c), (n, tok)) in KINDS.iter().zip(kinds).filter(|k| k.1.0 > 0) {
        let what = if *name == "pictures" { "picture" } else { "message" };
        let mut s = vec![format!(" ■ {name:<18}").fg(*c), format!("{:>7} {:>4.0}%  ", count(tok as u64), tok * 100.0 / p.sum.max(1.0)).bold()];
        s.push(format!("{:<13}", format!("{n} {what}{}", if n == 1 { "" } else { "s" })).fg(DIM));
        s.push("━".repeat((tok / most * w.saturating_sub(50) as f64) as usize).fg(*c));
        l.push(s.into());
    }
    f.render_widget(Paragraph::new(l), r);
    f.render_widget(Paragraph::new(why).block(panel("Cache".bold())), mid);

    let [left, right] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(low);
    // the requests, the newest first
    let vis = left.height.saturating_sub(3) as usize;
    let from = from_row(chosen, vis, talks.len());
    let rows = talks.iter().rev().enumerate().skip(from).take(vis).map(|(i, t)| {
        let u = t.usage.as_ref();
        let c = t.change.as_ref().map(|c| cache::verdict(c, u));
        let n = total(u).map_or_else(|| format!("~{}", count(parts(t, ratio).sum as u64)), |n| count(n as u64));
        let part = u.filter(|u| u.cached + u.read > 0).map_or("–".into(), |u| format!("{:.0}%", u.cached as f64 * 100.0 / (u.cached + u.read) as f64));
        let r = Row::new(vec![
            Span::raw(clock(t.start)),
            n.into(),
            part.into(),
            match c {
                Some(c) if c.bad => format!("↻ {}", c.text).fg(WARN),
                Some(c) => c.text.fg(DIM),
                None if t.all.is_empty() => "the prompt was not seen".fg(DIM),
                None => "first request".fg(DIM),
            },
        ]);
        if i == chosen { r.style(Style::new().reversed()) } else { r }
    });
    let w = [Constraint::Length(8), Constraint::Length(8), Constraint::Length(6), Constraint::Fill(1)];
    let head = Row::new(["start", "prompt", "cached", "compared with before"]).fg(DIM);
    f.render_widget(Table::new(rows, w).header(head).block(panel(vec!["Requests".bold(), position(from, vis, talks.len())])), left);
    let bar = draw_bar(f, left, 1, from, vis, talks.len());

    // what takes the most room
    let mut big: Vec<(usize, f64)> = p.each.iter().enumerate().map(|(i, e)| (i, e.1)).collect();
    big.sort_by(|a, b| b.1.total_cmp(&a.1));
    let rows = big.iter().take(right.height.saturating_sub(3) as usize).map(|&(i, n)| {
        let k = KINDS[p.each[i].0];
        Row::new(vec![
            count(n as u64).bold(),
            format!("{:.0}%", n * 100.0 / p.sum.max(1.0)).into(),
            k.0.fg(k.1),
            format!("{}", i + 1).fg(DIM),
            one_line(&t.all[i].1).into(),
        ])
    });
    let w = [Constraint::Length(7), Constraint::Length(4), Constraint::Length(17), Constraint::Length(4), Constraint::Fill(1)];
    let head = Row::new(["tokens", "", "kind", "no.", "begins with"]).fg(DIM);
    f.render_widget(Table::new(rows, w).header(head).block(panel(vec!["Biggest messages".bold(), "  estimated from their length".fg(DIM)])), right);
    (bar, Rect::new(left.x, left.y + 2, left.width, vis as u16).intersection(left), from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tap::{End, tests::talk};

    #[test]
    fn shares_add_up() {
        let mut t =
            (*talk(1, vec![], vec![("system", "s".repeat(3000)), ("user", format!("{}\n{MARK}k", "u".repeat(999))), ("tool", "r".into())], End::Done)).clone();
        let p = parts(&t, 4.0);
        assert!(!p.known && (p.sum - 1000.25).abs() < 1.0 && p.pictures == (1, 0.0), "{}", p.sum);
        t.usage = Some(Usage { cached: 500, read: 1500, wrote: 7, ..Default::default() });
        let p = parts(&t, 4.0);
        // the rest is the picture
        assert!(p.known && (p.pictures.1 - 999.75).abs() < 1.0 && p.answer == 7.0);
        assert!((p.each.iter().map(|e| e.1).sum::<f64>() + p.pictures.1 - 2000.0).abs() < 0.1);
        let mut plain = (*talk(2, vec![], vec![("user", "u".repeat(1000))], End::Done)).clone();
        plain.usage = Some(Usage { read: 500, ..Default::default() });
        assert_eq!(ratio(&[Arc::new(plain), Arc::new(t)]), 2.0);
        assert_eq!(ratio(&[]), USUAL);
    }
}
