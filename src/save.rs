//! Text that leaves the program, because the user asked for it: the clipboard and Markdown files.

use crate::pics::MARK;
use crate::tap::{Kind, Talk};
use base64::Engine;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Gives the text to the desktop, or else to the terminal, which also works over SSH. False if
/// nobody tells whether it arrived: not every terminal takes it.
pub fn copy(s: &str) -> io::Result<bool> {
    if cfg!(test) {
        return Ok(true);
    }
    let has = |v: &str| std::env::var_os(v).is_some_and(|v| !v.is_empty());
    if has("WAYLAND_DISPLAY") && wayland(s) {
        return Ok(true);
    }
    let tools: [(&str, &[&str]); 2] = [("xclip", &["-selection", "clipboard"]), ("xsel", &["-ib"])];
    for (name, args) in tools.into_iter().filter(|_| has("DISPLAY")) {
        let Ok(mut c) = Command::new(name).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { continue };
        let sent = c.stdin.take().unwrap().write_all(s.as_bytes());
        // they go to the background once they have the text
        if sent.is_ok() && c.wait().is_ok_and(|s| s.success()) {
            return Ok(true);
        }
    }
    let mut out = io::stdout();
    write!(out, "\x1b]52;c;{}\x07", base64::engine::general_purpose::STANDARD.encode(s))?;
    out.flush()?;
    Ok(false)
}

fn wayland(s: &str) -> bool {
    use wl_clipboard_rs::copy::{MimeType, Options, Source};
    // a thread of this program answers those who paste
    Options::new().copy(Source::Bytes(s.as_bytes().into()), MimeType::Text).is_ok()
}

pub fn no_pictures(s: &str) -> String {
    s.split('\n').map(|l| if l.starts_with(MARK) { "[image]" } else { l }).collect::<Vec<_>>().join("\n")
}

/// More backticks than the text has in a row.
fn fence(s: &str) -> String {
    let (mut most, mut n) = (0, 0);
    for c in s.chars() {
        n = if c == '`' { n + 1 } else { 0 };
        most = most.max(n);
    }
    "`".repeat((most + 1).max(3))
}

/// A conversation up to this request, with its answer.
pub fn markdown(t: &Talk, model: &str) -> String {
    let mut out = format!("# {model}\n\n{} {}\n", crate::ui::day(t.start), crate::ui::clock(t.start));
    let mut add = |role: &str, s: &str| {
        let s = no_pictures(s);
        let s = s.trim_matches('\n');
        if s.trim().is_empty() {
            return;
        }
        let f = fence(s);
        out.push_str(&format!("\n## {}{}\n\n", role[..1].to_uppercase(), &role[1..]));
        match role {
            "tools" => out.push_str(&format!("{f}json\n{s}\n{f}\n")),
            "tool" | "tool call" | "before" | "after" | "prompt" => out.push_str(&format!("{f}\n{s}\n{f}\n")),
            "thinking" => out.push_str(&format!("<details><summary>Thinking</summary>\n\n{s}\n\n</details>\n")),
            _ => out.push_str(&format!("{s}\n")),
        }
    };
    for m in t.all.iter() {
        add(if m.0.is_ascii() && !m.0.is_empty() { &m.0 } else { "message" }, &m.1);
    }
    for (k, s) in &t.out {
        add(
            match k {
                Kind::Answer => "assistant",
                Kind::Thinking => "thinking",
                Kind::Tool => "tool call",
                Kind::Turn(r) => r,
            },
            s,
        );
    }
    out
}

/// With ~ for the home folder.
pub fn short(p: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.parent().is_some());
    match home.and_then(|h| p.strip_prefix(h).ok().map(|p| p.display().to_string())) {
        Some(p) => format!("~/{p}"),
        None => p.display().to_string(),
    }
}

fn folder() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let docs = home.join("Documents");
    Some(if docs.is_dir() { docs.join("llamatop") } else { home.join("llamatop") })
}

/// Writes a new file that only the user can read. Never over an old one.
pub fn write(text: &str, model: &str, at: f64) -> io::Result<PathBuf> {
    write_in(&folder().ok_or(io::Error::other("HOME is not set"))?, text, model, at)
}

fn write_in(dir: &Path, text: &str, model: &str, at: f64) -> io::Result<PathBuf> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let model: String = model.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).take(60).collect();
    let name = format!("{} {} {}", crate::ui::day(at), crate::ui::clock(at).replace(':', "."), model.trim_start_matches('.'));
    for n in 1..1000 {
        let p = dir.join(if n == 1 { format!("{name}.md") } else { format!("{name} ({n}).md") });
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p) {
            Ok(mut f) => return f.write_all(text.as_bytes()).map(|_| p),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("too many files with this name"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tap::{End, tests::talk};

    #[test]
    fn a_conversation_as_markdown() {
        let t = talk(
            1,
            vec![(Kind::Thinking, "hm".into()), (Kind::Answer, "Use\n```sh\nls\n```".into()), (Kind::Tool, "sh {\"cmd\": \"ls\"}".into())],
            vec![("system", "S".into()), ("user", format!("see\n{MARK}abc")), ("tool", "a ``` b".into())],
            End::Done,
        );
        let m = markdown(&t, "M");
        assert!(m.starts_with("# M\n\n19"), "{m}");
        for x in [
            "## System\n\nS\n",
            "## User\n\nsee\n[image]\n",
            "````\na ``` b\n````",
            "<details><summary>Thinking</summary>\n\nhm\n",
            "## Assistant\n\nUse\n```sh\nls\n```\n",
            "## Tool call\n\n```\nsh {",
        ] {
            assert!(m.contains(x), "{x}\n{m}");
        }
    }

    /// Replaces the clipboard of the desktop, so only on request, in a desktop of its own.
    #[test]
    #[ignore]
    fn clipboard() {
        use std::io::Read;
        use wl_clipboard_rs::paste::{ClipboardType, MimeType, Seat, get_contents};
        assert!(wayland("Grüße\n  x"));
        let mut got = String::new();
        get_contents(ClipboardType::Regular, Seat::Unspecified, MimeType::Text).unwrap().0.read_to_string(&mut got).unwrap();
        assert_eq!(got, "Grüße\n  x");
    }

    #[test]
    fn files_are_private_and_never_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("llamatop-test-{}", std::process::id()));
        let a = write_in(&d, "a", "../x/M é", 0.0).unwrap();
        let b = write_in(&d, "b", "../x/M é", 0.0).unwrap();
        assert!(a != b && a.parent() == Some(&d) && b.parent() == Some(&d));
        assert_eq!((fs::read_to_string(&a).unwrap(), fs::metadata(&a).unwrap().permissions().mode() & 0o777), ("a".into(), 0o600));
        fs::remove_dir_all(d).unwrap();
    }
}
