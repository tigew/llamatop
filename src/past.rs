//! The History tab: speeds of models and settings side by side.

use crate::context::from_row;
use crate::history::Group;
use crate::ui::{BAD, Bar, DIM, GEN, OK, PROMPT, WARN, clock, count, day, draw_bar, panel, position, speed};
use ratatui::prelude::*;
use ratatui::widgets::*;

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

/// Returns the scroll bar, and where the rows are with the number of the first one.
pub fn draw(f: &mut Frame, a: Rect, v: &[Group], chosen: usize, place: &str, now: f64) -> (Option<Bar>, Rect, usize) {
    if v.is_empty() {
        let t = "\n Nothing yet. Each finished request adds its speed here, sorted by model and settings.\n Only numbers and settings are kept, never text.";
        f.render_widget(Paragraph::new(t).fg(DIM).block(panel("History".bold()).title_bottom(Line::from(format!(" {place} ")).fg(DIM))), a);
        return (None, Rect::ZERO, 0);
    }
    let g = &v[chosen];
    let other = rival(v, chosen);
    let gone: Vec<&String> = other.map_or(vec![], |o| o.setup.flags.iter().filter(|x| !g.setup.flags.contains(x)).collect());
    let mut info: Vec<Line> = vec![];
    let tps = |x: Option<f64>| x.map_or("–".into(), |x| format!("{} t/s", speed(x)));
    info.push(
        vec![" ".into(), g.setup.model.clone().bold(), format!("  build {}  first used {} {}", g.setup.build, day(g.first), clock(g.first)).fg(DIM)].into(),
    );
    let mut l: Vec<Span> = vec![" writes ".fg(DIM), tps(g.write_tps()).fg(GEN).bold()];
    l.push(better(g.write_tps(), other.and_then(Group::write_tps)));
    l.extend(["   reads ".fg(DIM), tps(g.read_tps()).fg(PROMPT).bold(), better(g.read_tps(), other.and_then(Group::read_tps))]);
    if let Some(o) = other {
        l.push(
            format!(
                "   compared with {}, last used {}",
                if o.setup.model == g.setup.model { "it with other settings" } else { &o.setup.model },
                when(o.last, now)
            )
            .fg(DIM),
        );
    }
    info.push(l.into());
    info.push("".into());
    // the settings, with what is not the same there
    let flags = g.setup.flags.iter().map(|x| {
        let new = other.is_some_and(|o| !o.setup.flags.contains(x));
        if new { format!("+ {x}").fg(OK).bold() } else { x.clone().into() }
    });
    let mut s: Vec<Span> = vec![];
    let mut width = 0;
    for x in flags.chain(gone.iter().map(|x| format!("- {x}").fg(BAD))) {
        if width > 0 && width + x.width() + 4 > a.width as usize {
            info.push(std::mem::take(&mut s).into());
            width = 0;
        }
        width += x.width() + 3;
        s.extend([" ".into(), x, "  ".into()]);
    }
    info.push(s.into());
    let h = (info.len() as u16 + 2).min(a.height / 2);
    let info = Paragraph::new(info);
    let [top, low] = Layout::vertical([Constraint::Min(4), Constraint::Length(h)]).areas(a);

    let vis = top.height.saturating_sub(3) as usize;
    let from = from_row(chosen, vis, v.len());
    let most = v.iter().filter_map(Group::write_tps).fold(1.0, f64::max);
    let rows = v.iter().enumerate().skip(from).take(vis).map(|(i, g)| {
        let pct = |a: u64, b: u64| if b > 0 { format!("{:.0}%", a as f64 * 100.0 / b as f64) } else { "–".into() };
        let num = |x: Option<f64>| x.map_or("–".into(), speed);
        let r = Row::new(vec![
            Span::raw(g.setup.model.clone()),
            count(g.requests).into(),
            num(g.read_tps()).fg(PROMPT),
            num(g.write_tps()).fg(GEN).bold(),
            "━".repeat((g.write_tps().unwrap_or(0.0) / most * 16.0).round() as usize).fg(GEN),
            pct(g.cached, g.cached + g.all_read).into(),
            pct(g.drafts.0, g.drafts.1).into(),
            when(g.last, now).fg(DIM),
        ]);
        if i == chosen { r.style(Style::new().reversed()) } else { r }
    });
    let w = [
        Constraint::Fill(1),
        Constraint::Length(8),
        Constraint::Length(9),
        Constraint::Length(9),
        Constraint::Length(if a.width >= 110 { 16 } else { 0 }),
        Constraint::Length(6),
        Constraint::Length(6),
        Constraint::Length(12),
    ];
    let head = Row::new(["model", "requests", "read t/s", "write t/s", "", "cached", "drafts", "last used"]).fg(DIM);
    let b = panel(vec!["History".bold(), "  speed of each model and its settings".fg(DIM), position(from, vis, v.len())]);
    f.render_widget(Table::new(rows, w).header(head).column_spacing(2).block(b.title_bottom(Line::from(format!(" {place} ")).fg(DIM))), top);
    let bar = draw_bar(f, top, 1, from, vis, v.len());
    let title = vec!["Settings".bold(), "  + only here  - only there".fg(if other.is_some() { WARN } else { DIM })];
    f.render_widget(info.block(panel(title)), low);
    (bar, Rect::new(top.x, top.y + 2, top.width, vis as u16).intersection(top), from)
}

fn when(t: f64, now: f64) -> String {
    if day(t) == day(now) { clock(t) } else { day(t) }
}
