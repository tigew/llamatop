//! One TCP segment out of a raw IP packet. Shared by llamatop and its helper llamatop-tap.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Debug, PartialEq)]
pub struct Segment<'a> {
    pub src: (IpAddr, u16),
    pub dst: (IpAddr, u16),
    pub seq: u32,
    pub syn: bool,
    pub fin: bool,
    pub rst: bool,
    pub data: &'a [u8],
}

fn be16(p: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(p.get(at..at + 2)?.try_into().ok()?))
}

/// None for anything that is not a whole TCP header. A packet that was cut short gives less data.
pub fn parse(p: &[u8]) -> Option<Segment<'_>> {
    let (src, dst, tcp_at, end): (IpAddr, IpAddr, usize, usize) = match p.first()? >> 4 {
        4 => {
            let head = (p[0] & 15) as usize * 4;
            if head < 20 || *p.get(9)? != 6 || be16(p, 6)? & 0x1fff != 0 {
                return None;
            }
            let ip = |at: usize| Some(IpAddr::from(Ipv4Addr::from(<[u8; 4]>::try_from(p.get(at..at + 4)?).ok()?)));
            (ip(12)?, ip(16)?, head, be16(p, 2)? as usize)
        }
        6 => {
            if *p.get(6)? != 6 {
                return None;
            }
            let ip = |at: usize| Some(IpAddr::from(Ipv6Addr::from(<[u8; 16]>::try_from(p.get(at..at + 16)?).ok()?)));
            let len = be16(p, 4)? as usize;
            (ip(8)?, ip(24)?, 40, if len == 0 { 0 } else { 40 + len })
        }
        _ => return None,
    };
    // a length of 0 is a packet that was too big for the field; what follows a real one is padding
    let p = if end == 0 { p } else { &p[..end.min(p.len())] };
    let t = p.get(tcp_at..)?;
    let head = (*t.get(12)? >> 4) as usize * 4;
    let flags = *t.get(13)?;
    if head < 20 {
        return None;
    }
    Some(Segment {
        src: (src, be16(t, 0)?),
        dst: (dst, be16(t, 2)?),
        seq: u32::from_be_bytes(t.get(4..8)?.try_into().ok()?),
        fin: flags & 1 != 0,
        syn: flags & 2 != 0,
        rst: flags & 4 != 0,
        data: t.get(head..).unwrap_or(&[]),
    })
}

/// A packet for the tests, IPv4 without options.
#[cfg(test)]
pub fn build(src: ([u8; 4], u16), dst: ([u8; 4], u16), seq: u32, flags: u8, data: &[u8]) -> Vec<u8> {
    let mut p = vec![0x45, 0];
    p.extend(((40 + data.len()) as u16).to_be_bytes());
    p.extend([0, 0, 0x40, 0, 64, 6, 0, 0]);
    p.extend(src.0);
    p.extend(dst.0);
    p.extend(src.1.to_be_bytes());
    p.extend(dst.1.to_be_bytes());
    p.extend(seq.to_be_bytes());
    p.extend([0, 0, 0, 0, 0x50, flags, 0, 0, 0, 0, 0, 0]);
    p.extend(data);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments() {
        let mut p = build(([127, 0, 0, 1], 5000), ([127, 0, 0, 1], 8080), 7, 2, b"hey");
        p.extend([0; 6]); // Ethernet padding
        let s = parse(&p).unwrap();
        assert_eq!((s.src.1, s.dst.1, s.seq, s.syn, s.fin, s.data), (5000, 8080, 7, true, false, &b"hey"[..]));
        for n in 0..p.len() {
            parse(&p[..n]);
        }
        p[9] = 17; // UDP
        assert!(parse(&p).is_none());
    }

    #[test]
    fn segments_v6() {
        let v4 = build(([0; 4], 1), ([0; 4], 2), 9, 1, b"x");
        let mut p = vec![0x60, 0, 0, 0, 0, 21, 6, 64];
        p.extend([0; 32]);
        p.extend(&v4[20..]);
        let s = parse(&p).unwrap();
        assert_eq!((s.src.1, s.dst.1, s.seq, s.fin, s.data), (1, 2, 9, true, &b"x"[..]));
    }
}
