//! Real pictures on terminals that can show them, with the graphics protocol of kitty (kitty,
//! Ghostty, Konsole, WezTerm). They lie on top of the text that ratatui draws, so after each
//! drawing they are moved to where their empty rows are now.

use crate::pics::Picture;
use base64::Engine;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// pictures that the terminal holds for us
const SENT: usize = 20;

/// The rows `from..from + count` of a picture that is `cols` x `rows` large, at (x, y).
#[derive(Clone, Debug)]
pub struct Spot {
    pub pic: Arc<Picture>,
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
    pub from: u16,
    pub count: u16,
}

impl Spot {
    fn same(&self, o: &Spot) -> bool {
        let k = |s: &Spot| (s.pic.id, s.x, s.y, s.cols, s.rows, s.from, s.count);
        k(self) == k(o)
    }
}

#[derive(Default)]
pub struct Sharp {
    sent: VecDeque<u32>,
    /// (number among the spots of the same picture, spot)
    shown: Vec<(usize, Spot)>,
}

/// Asks the terminal. All of them answer the second question, so the wait is short. Needs raw mode,
/// and nobody else who reads the keyboard.
pub fn supported() -> bool {
    let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    if unsafe { libc::isatty(0) != 1 || libc::isatty(1) != 1 } {
        return false;
    }
    let mut out = io::stdout();
    if out.write_all(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c").and_then(|_| out.flush()).is_err() {
        return false;
    }
    let (mut got, end) = (vec![], Instant::now() + Duration::from_secs(1));
    loop {
        let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
        if left == 0 || unsafe { libc::poll(&mut p, 1, left) } <= 0 {
            return false;
        }
        let mut b = [0u8; 256];
        let n = unsafe { libc::read(0, b.as_mut_ptr().cast(), b.len()) };
        if n <= 0 {
            return false;
        }
        got.extend(&b[..n as usize]);
        if let Some(i) = got.windows(3).position(|w| w == b"\x1b[?")
            && got[i..].contains(&b'c')
        {
            return got.windows(9).any(|w| w == b"\x1b_Gi=31;O");
        }
    }
}

impl Sharp {
    /// Brings the screen to these spots. `fresh`: the terminal was cleared or changed its size.
    pub fn show(&mut self, out: &mut impl Write, spots: Vec<Spot>, fresh: bool) -> io::Result<()> {
        let mut new: Vec<(usize, Spot)> = vec![];
        for s in spots {
            let n = new.iter().filter(|o| o.1.pic.id == s.pic.id).count();
            new.push((n + 1, s));
        }
        for (n, s) in &self.shown {
            if !new.iter().any(|(m, t)| (m, t.pic.id) == (n, s.pic.id)) {
                write!(out, "\x1b_Ga=d,d=i,i={},p={n},q=2\x1b\\", s.pic.id)?;
            }
        }
        for (n, s) in &new {
            if !fresh && self.shown.iter().any(|(m, t)| m == n && t.same(s)) {
                continue;
            }
            if !self.sent.contains(&s.pic.id) {
                send(out, &s.pic)?;
                self.sent.push_back(s.pic.id);
            }
            let (w, h) = s.pic.png_size;
            let row = |r: u16| (r as u64 * h as u64 / s.rows.max(1) as u64) as u32;
            let (a, b) = (row(s.from).min(h - 1), row(s.from + s.count));
            let tall = b.saturating_sub(a).max(1);
            write!(out, "\x1b[{};{}H\x1b_Ga=p,i={},p={n},x=0,y={a},w={w},h={tall},c={},r={},C=1,q=2\x1b\\", s.y + 1, s.x + 1, s.pic.id, s.cols, s.count)?;
        }
        self.shown = new;
        while self.sent.len() > SENT {
            let Some(i) = self.sent.iter().position(|id| !self.shown.iter().any(|s| s.1.pic.id == *id)) else { break };
            let id = self.sent.remove(i).unwrap();
            write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
        }
        out.flush()
    }

    /// Leaves nothing behind in the terminal.
    pub fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.shown.clear();
        for id in self.sent.drain(..) {
            write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
        }
        out.flush()
    }
}

fn send(out: &mut impl Write, p: &Picture) -> io::Result<()> {
    let mut first = format!("i={},a=t,f=100,", p.id);
    let mut from = p.png.as_slice();
    // 4096 characters at most in one piece
    let mut b = vec![0; 3072];
    loop {
        let n = from.read(&mut b)?;
        let d = base64::engine::general_purpose::STANDARD.encode(&b[..n]);
        write!(out, "\x1b_G{first}q=2,m={};{d}\x1b\\", !from.is_empty() as u8)?;
        first.clear();
        if from.is_empty() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pics::{self, State, tests as t};

    #[test]
    fn only_what_changes_is_written() {
        let State::Ready(pic) = t::wait(pics::add(&t::b64(&t::png(90, 60))).trim_start_matches(pics::MARK)) else { panic!() };
        let spot = |y, from, count| Spot { pic: pic.clone(), x: 2, y, cols: 9, rows: 6, from, count };
        let mut s = Sharp::default();
        let mut go = |v, fresh| {
            let mut out = vec![];
            s.show(&mut out, v, fresh).unwrap();
            String::from_utf8(out).unwrap()
        };
        let first = go(vec![spot(5, 0, 6)], false);
        assert!(first.contains("a=t,f=100") && first.contains("m=0;") && first.contains("\x1b[6;3H") && first.contains("y=0,w=90,h=60,c=9,r=6"), "{first}");
        assert_eq!(go(vec![spot(5, 0, 6)], false), "");
        // moved up and cut at the top: not sent again
        let moved = go(vec![spot(0, 2, 4)], false);
        assert!(!moved.contains("a=t") && moved.contains("y=20,w=90,h=40,c=9,r=4"), "{moved}");
        assert!(go(vec![spot(0, 2, 4)], true).contains("a=p"));
        let two = go(vec![spot(0, 2, 4), spot(9, 0, 6)], false);
        assert!(two.contains("p=2") && !two.contains("p=1"), "{two}");
        assert!(go(vec![], false).matches("a=d,d=i").count() == 2);
        let mut out = vec![];
        s.clear(&mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("a=d,d=I"));
    }
}
