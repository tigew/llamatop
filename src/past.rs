//! The History tab: speeds of models and settings side by side.

use crate::context::from_row;
use crate::history::Group;
use crate::starts::{DAYS, Report, whole};
use crate::ui::{BAD, Bar, DIM, GEN, OK, PROMPT, WARN, clock, count, day, draw_bar, dur, fitted, panel, position, speed, table_row, widths};
use ratatui::prelude::*;
use ratatui::widgets::*;

/// columns of the panel about starts
const STARTS: u16 = 74;

/// The one to compare with: the same model with other settings, or else another model.
fn rival(v: &[Group], chosen: usize) -> Option<&Group> {
    let g = &v[chosen];
    let mut others = v.iter().enumerate().filter(|o| o.0 != chosen);
    others.clone().find(|o| o.1.setup.model == g.setup.model).or_else(|| others.next()).map(|o| o.1)
}

fn better(new: Option<f64>, old: Option<f64>) -> Span<'static> {
    match (new, old) {
        (Some(a), Some(b)) if b > 0.0 => {
            let p = (a / b - 1.0) * 100.0;
            let c = if p > 3.0 {
                OK
            } else if p < -3.0 {
                BAD
            } else {
                DIM
            };
            format!(" ({p:+.0}%)").fg(c)
        }
        _ => "".into(),
    }
}

fn secs(s: f64) -> String {
    dur(if s < 10.0 { s } else { s.round() })
}

fn starts_text(r: &Report, now: f64) -> Vec<Line<'static>> {
    let mut v = vec![Line::from(vec![
        format!(" {} starts", r.starts).bold(),
        format!("  {} of loading, {} each, {} at most", dur(r.loading), secs(r.mean), secs(r.longest)).into(),
    ])];
    let mut l: Vec<Span> = vec![format!(" today {}, {} of loading", r.today.0, dur(r.today.1)).into()];
    if let Some(n) = &r.newest {
        l.push(format!("   last {} {}", when(n.at, now), n.model).fg(DIM));
    }
    v.push(l.into());
    let Some(idle) = r.idle else {
        v.push(" No fixed time without work shows after which they stop".fg(DIM).into());
        return v;
    };
    v.push(format!(" {} stops after {} idle, came back {} times", r.model, dur(idle.round()), r.again).fg(DIM).into());
    let best = r.best().map(|b| b.limit);
    if r.again > 0 && !r.savings.is_empty() {
        v.push(" if it stayed for   that saves             and uses memory for".fg(DIM).into());
        for s in r.savings.iter().take(5) {
            let t = format!(" {:<17} {:<22} {} more", whole(s.limit), format!("{} starts, {}", s.starts, dur(s.loading.round())), dur(s.extra));
            v.push(if Some(s.limit) == best { t.fg(OK).bold().into() } else { t.into() });
        }
    }
    v
}

/// The file of the model is kept without its flag.
fn named(flag: &str) -> String {
    if flag.starts_with('-') || !flag.ends_with(".gguf") { flag.into() } else { format!("-m {flag}") }
}

/// The path of the history for the lower border. Its end says the most.
fn file(place: &str, w: u16) -> Line<'static> {
    let (n, room) = (place.chars().count(), w.saturating_sub(6) as usize);
    let t = if n > room { format!("…{}", place.chars().skip(n - room.saturating_sub(1).min(n)).collect::<String>()) } else { place.into() };
    Line::from(format!(" {t} ")).fg(DIM)
}

/// Returns the scroll bar, and where the rows are with the number of the first one.
pub fn draw(f: &mut Frame, a: Rect, v: &[Group], chosen: usize, place: &str, starts: Option<&Report>, now: f64) -> (Option<Bar>, Rect, usize) {
    if v.is_empty() {
        let t = "\n Nothing yet. Each finished request adds its speed here, sorted by model and settings.\n Only numbers and settings are kept, never text.";
        f.render_widget(Paragraph::new(t).fg(DIM).block(panel("History".bold(), a.width).title_bottom(file(place, a.width))), a);
        return (None, Rect::ZERO, 0);
    }
    let g = &v[chosen];
    let other = rival(v, chosen);
    let gone: Vec<&String> = other.map_or(vec![], |o| o.setup.flags.iter().filter(|x| !g.setup.flags.contains(x)).collect());
    let mut info: Vec<Line> = vec![];
    let room = (a.width as usize - if starts.is_some() && a.width >= 130 { STARTS as usize } else { 0 }).max(2);
    let tps = |x: Option<f64>| x.map_or("–".into(), |x| format!("{} t/s", speed(x)));
    let first = format!("  build {}  first used {} {}", g.setup.build, day(g.first), clock(g.first));
    info.push(fitted(vec![" ".into(), g.setup.model.clone().bold(), first.fg(DIM)], room - 2));
    let mut l: Vec<Span> = vec![" writes ".fg(DIM), tps(g.write_tps()).fg(GEN).bold()];
    l.push(better(g.write_tps(), other.and_then(Group::write_tps)));
    l.extend(["   reads ".fg(DIM), tps(g.read_tps()).fg(PROMPT).bold(), better(g.read_tps(), other.and_then(Group::read_tps))]);
    let with = other.map(|o| {
        let what = if o.setup.model == g.setup.model { "it with other settings" } else { &o.setup.model };
        format!("   compared with {what}, last used {}", when(o.last, now)).fg(DIM)
    });
    let used: usize = l.iter().map(Span::width).sum();
    match with {
        // on a line of its own if there is no room
        Some(t) if used + t.width() + 2 > room => info.extend([l.into(), fitted(t.content[2..].to_string().fg(DIM), room - 2)]),
        t => {
            l.extend(t);
            info.push(l.into());
        }
    }
    info.push("".into());
    // the settings, with what is not the same there
    let flags = g.setup.flags.iter().map(|x| {
        let new = other.is_some_and(|o| !o.setup.flags.contains(x));
        if new { format!("+ {}", named(x)).fg(OK).bold() } else { named(x).into() }
    });
    let mut s: Vec<Span> = vec![];
    let mut width = 0;
    for x in flags.chain(gone.iter().map(|x| format!("- {}", named(x)).fg(BAD))) {
        if width > 0 && width + x.width() + 4 > room {
            info.push(std::mem::take(&mut s).into());
            width = 0;
        }
        width += x.width() + 3;
        s.extend([" ".into(), x, "  ".into()]);
    }
    info.push(s.into());
    // the starts are beside it, or below if there is room
    let starts = starts.map(|s| starts_text(s, now));
    let side = starts.as_ref().filter(|_| a.width >= 130).map_or(0, |s| s.len() as u16);
    let below = starts.as_ref().filter(|_| side == 0 && a.height >= 30).map_or(0, |s| s.len() as u16 + 2);
    let want = (info.len() as u16).max(side) + 2;
    // the list gets what it needs, up to half of the height
    let h = want.min(a.height.saturating_sub(below + (v.len() as u16 + 3).min(a.height / 2)).max(a.height / 2));
    let info = Paragraph::new(info);
    let [top, low, under] = Layout::vertical([Constraint::Min(4), Constraint::Length(h), Constraint::Length(below)]).areas(a);
    let [low, right] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(if side > 0 { STARTS } else { 0 })]).areas(low);
    if let Some(s) = starts {
        let title = vec!["Starts".bold(), format!("  of all models, the last {DAYS} days").fg(DIM)];
        f.render_widget(Paragraph::new(s).block(panel(title, if side > 0 { right } else { under }.width)), if side > 0 { right } else { under });
    }

    let vis = top.height.saturating_sub(3) as usize;
    let from = from_row(chosen, vis, v.len());
    let w = [
        Constraint::Fill(1),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Length(9),
        Constraint::Length(if a.width >= 110 { 16 } else { 0 }),
        Constraint::Length(6),
        Constraint::Length(6),
        Constraint::Length(10),
    ];
    // a column that is not there takes no room at all
    let there = |i: usize| i != 4 || a.width >= 110;
    let w: Vec<Constraint> = w.into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1).collect();
    let room = widths(&w, 2, top.width.saturating_sub(2))[0];
    let most = v.iter().filter_map(Group::write_tps).fold(1.0, f64::max);
    let rows = v.iter().enumerate().skip(from).take(vis).map(|(i, g)| {
        let pct = |a: u64, b: u64| if b > 0 { format!("{:.0}%", a as f64 * 100.0 / b as f64) } else { "–".into() };
        let num = |x: Option<f64>| x.map_or("–".into(), speed);
        let cells: Vec<Line> = vec![
            fitted(g.setup.model.clone(), room),
            count(g.requests).into(),
            num(g.read_tps()).fg(PROMPT).into(),
            num(g.write_tps()).fg(GEN).bold().into(),
            "━".repeat((g.write_tps().unwrap_or(0.0) / most * 16.0).round() as usize).fg(GEN).into(),
            pct(g.cached, g.cached + g.all_read).into(),
            pct(g.drafts.0, g.drafts.1).into(),
            when(g.last, now).fg(DIM).into(),
        ];
        table_row(cells.into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1).collect(), i == chosen)
    });
    let head = ["model", "requests", "read t/s", "write t/s", "", "cached", "drafts", "last used"];
    let head = Row::new(head.into_iter().enumerate().filter(|c| there(c.0)).map(|c| c.1)).fg(DIM);
    let b = panel(vec!["History".bold(), "  speed of each model and its settings".fg(DIM), position(from, vis, v.len())], top.width);
    f.render_widget(Table::new(rows, w).header(head).column_spacing(2).block(b.title_bottom(file(place, top.width))), top);
    let bar = draw_bar(f, top, 1, from, vis, v.len());
    let mut title = vec!["Settings".bold(), "  + only here  - only there".fg(if other.is_some() { WARN } else { DIM })];
    if want > h {
        title.push(format!("  {} more in a larger window", want - h).fg(WARN));
    }
    f.render_widget(info.block(panel(title, low.width)), low);
    (bar, Rect::new(top.x, top.y + 2, top.width, vis as u16).intersection(top), from)
}

fn when(t: f64, now: f64) -> String {
    if day(t) == day(now) { clock(t) } else { day(t) }
}
