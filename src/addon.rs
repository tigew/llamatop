//! Small add-ons for programs that keep the output of a running command to themselves. They pass
//! it on to llamatop, and only while it is open. Nothing is installed without `--connect`.

use std::path::PathBuf;
use std::{fs, io};

const MARK: &str = "// Written by llamatop";

struct Addon {
    /// for the command line, and as in the tree
    name: &'static str,
    title: &'static str,
    /// below the home folder; the program is there if the first one exists
    home: &'static str,
    file: &'static str,
    text: &'static str,
}

const ALL: [Addon; 3] = [
    Addon { name: "omp", title: "oh-my-pi", home: ".omp/agent", file: "extensions/llamatop.ts", text: include_str!("addon/pi.ts") },
    Addon { name: "pi", title: "Pi", home: ".pi/agent", file: "extensions/llamatop.ts", text: include_str!("addon/pi.ts") },
    Addon { name: "kilo", title: "Kilo", home: ".config/kilo", file: "plugin/llamatop.js", text: include_str!("addon/kilo.js") },
];

impl Addon {
    fn home(&self) -> Option<PathBuf> {
        Some(PathBuf::from(std::env::var_os("HOME")?).join(self.home))
    }
}

/// The name for `--connect`, if there is an add-on for this program and it is not there yet.
pub fn missing(harness: &str) -> Option<&'static str> {
    let a = ALL.iter().find(|a| a.title == harness)?;
    (!a.home()?.join(a.file).exists()).then_some(a.name)
}

/// Puts the add-on in its place, or takes it away. Returns what was done.
pub fn set(name: &str, on: bool) -> Result<String, String> {
    let names = ALL.map(|a| a.name).join(", ");
    let a = ALL.iter().find(|a| a.name == name).ok_or(format!("there is an add-on for {names}, not for {name}"))?;
    let home = a.home().ok_or("HOME is not set")?;
    let p = home.join(a.file);
    let bad = |e: io::Error| format!("{}: {e}", p.display());
    match fs::read_to_string(&p) {
        Ok(s) if !s.starts_with(MARK) => return Err(format!("{} is not from llamatop, so it stays as it is", p.display())),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(bad(e)),
        Err(_) if !on => return Ok(format!("{} has no add-on of llamatop", a.title)),
        _ => {}
    }
    if !on {
        fs::remove_file(&p).map_err(bad)?;
        return Ok(format!("removed {}", p.display()));
    }
    if !home.is_dir() {
        return Err(format!("{} is not here: there is no {}", a.title, home.display()));
    }
    fs::create_dir_all(p.parent().unwrap()).map_err(bad)?;
    fs::write(&p, a.text.replace("%NAME%", a.title)).map_err(bad)?;
    Ok(format!("wrote {}\nStart {} again, and the Live tab shows what its commands print.", p.display(), a.title))
}
