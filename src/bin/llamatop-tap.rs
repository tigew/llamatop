//! llamatop-tap: the one part of llamatop that needs a privilege (CAP_NET_RAW).
//!
//! It copies the network packets of one llama-server to its output, and does nothing else. It is
//! small so that it can be read in one go, because every program of the user can start it:
//! - It takes a process id, not an address. The process must be a llama-server whose sockets the
//!   caller may already inspect: one of the caller's own (or any, for root).
//! - For a server on another machine it can be an SSH process with a tunnel instead, also one of the
//!   caller's own. Then the port of the tunnel must be given, and only that one is read.
//! - Only packets from or to an address that this server itself listens on are passed on.
//! - The privilege is given up as soon as the socket is open.
//! - It ends when the server stops listening or when nobody reads its output.
//!
//! Output: the line "llamatop-tap 1 PORT...", then for each packet its length (u32, little endian)
//! and the packet, starting with the IP header.

#[path = "../packet.rs"]
mod packet;

use std::collections::HashSet;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};
use std::{fs, mem, process, ptr};

/// exit codes that llamatop knows
const NO_PERMISSION: i32 = 3;
const NO_SERVER: i32 = 4;

const BLOCK: usize = 1 << 20;
const BLOCKS: usize = 16;
/// blocks that wait in memory for the reader, when a large request comes in one burst
const WAITING: usize = 256;
/// a half full block is handed over after this many milliseconds
const FLUSH_MS: u32 = 40;
const CHECK: Duration = Duration::from_secs(1);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let numbers: Option<Vec<u32>> = args.iter().map(|a| a.parse().ok()).collect();
    let (pid, port) = match numbers.as_deref() {
        Some([pid]) => (*pid, None),
        Some([pid, port @ 1..=65535]) => (*pid, Some(*port as u16)),
        _ => fail(
            2,
            "usage: llamatop-tap PID [PORT]\nPasses on the network packets of one of your llama-server processes, or of an SSH tunnel to one. Meant to be started by llamatop.",
        ),
    };
    let r = Ring::open();
    // nothing below needs a privilege, and nothing below runs with one
    drop_privileges();
    let mut ring = match r {
        Ok(r) => r,
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => fail(NO_PERMISSION, "no permission to read network packets"),
        Err(e) => fail(1, &format!("cannot read network packets: {e}")),
    };
    let mut own = match Listening::of(pid, port) {
        Ok(l) => l,
        Err(e) => fail(NO_SERVER, &e),
    };
    let ports = own.ports();
    if let Err(e) = ring.start(&ports) {
        fail(1, &format!("cannot read network packets: {e}"));
    }
    let mut out = io::BufWriter::with_capacity(1 << 16, io::stdout());
    let names: Vec<String> = ports.iter().map(u16::to_string).collect();
    if writeln!(out, "llamatop-tap 1 {}", names.join(" ")).and_then(|_| out.flush()).is_err() {
        return;
    }
    drop(out);
    // passing on is slower than the packets can come, so it must not hold up taking them
    let (to, from) = sync_channel::<Vec<u8>>(WAITING);
    std::thread::spawn(move || {
        let mut out = io::stdout().lock();
        for b in from {
            if out.write_all(&b).and_then(|_| out.flush()).is_err() {
                break;
            }
        }
        process::exit(0);
    });
    let mut checked = Instant::now();
    let mut at = 0;
    loop {
        if checked.elapsed() >= CHECK {
            match Listening::of(pid, port) {
                // the kernel filter is fixed, so other ports need a new start
                Ok(l) if l.ports() == ports => own = l,
                _ => return,
            }
            checked = Instant::now();
        }
        match ring.wait(at) {
            Ok(Wait::Block) => {}
            Ok(Wait::Nothing) => continue,
            Ok(Wait::NoReader) => return,
            Err(e) => fail(1, &e.to_string()),
        }
        let mut b = vec![];
        ring.each(at, |loopback, outgoing, p| {
            if wanted(&own, loopback, outgoing, p) {
                b.extend((p.len() as u32).to_le_bytes());
                b.extend(p);
            }
        });
        ring.release(at);
        at = (at + 1) % BLOCKS;
        if !b.is_empty() && to.send(b).is_err() {
            return;
        }
    }
}

fn fail(code: i32, msg: &str) -> ! {
    eprintln!("{msg}");
    process::exit(code)
}

/// Only what this server sends or receives. The kernel filter knows just the ports.
fn wanted(own: &Listening, loopback: bool, outgoing: bool, p: &[u8]) -> bool {
    let Some(s) = packet::parse(p) else { return false };
    if loopback {
        // every packet passes here twice, on its way out and in
        return !outgoing && (own.has(s.src) || own.has(s.dst));
    }
    if outgoing { own.has(s.src) } else { own.has(s.dst) }
}

// ---------------------------------------------------------------- whose server it is

/// The listening TCP sockets of this machine, and which of them belong to the server.
struct Listening(Vec<(IpAddr, u16, bool)>);

impl Listening {
    /// `port`: only this one of them.
    fn of(pid: u32, port: Option<u16>) -> Result<Self, String> {
        let comm = fs::read_to_string(format!("/proc/{pid}/comm")).map_err(|_| "the server has ended")?;
        // a tunnel can lead to anything, so it must be said which one
        let known = ["llama-server", "llama"].contains(&comm.trim()) || comm.trim() == "ssh" && port.is_some();
        if !known {
            return Err(format!("process {pid} is not a llama-server"));
        }
        let only = port;
        // the kernel lets only the owner (and root) follow these links
        let closed = "the server belongs to another user, or has more rights than you";
        let fds = fs::read_dir(format!("/proc/{pid}/fd")).map_err(|_| closed)?;
        let links: Vec<_> = fds.flatten().filter_map(|f| fs::read_link(f.path()).ok()).collect();
        if links.is_empty() {
            return Err(closed.into());
        }
        let mine: HashSet<&str> = links.iter().filter_map(|l| l.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')).collect();
        let mut v = vec![];
        for file in ["/proc/self/net/tcp", "/proc/self/net/tcp6"] {
            for line in fs::read_to_string(file).unwrap_or_default().lines().skip(1) {
                let f: Vec<&str> = line.split_whitespace().collect();
                if let [_, local, _, "0A", _, _, _, _, _, inode, ..] = f[..]
                    && let Some((ip, port)) = address(local)
                {
                    v.push((ip, port, mine.contains(inode) && only.is_none_or(|o| o == port)));
                }
            }
        }
        if !v.iter().any(|l| l.2) {
            return Err("the server does not listen on this machine's network".into());
        }
        Ok(Listening(v))
    }

    fn ports(&self) -> Vec<u16> {
        let mut p: Vec<u16> = self.0.iter().filter(|l| l.2).map(|l| l.1).collect();
        p.sort();
        p.dedup();
        p.truncate(8);
        p
    }

    /// Does this address lead to the server? An exact listener wins over one for all addresses,
    /// and one that is not the server's says no.
    fn has(&self, (ip, port): (IpAddr, u16)) -> bool {
        let ip = ip.to_canonical();
        let on_port = || self.0.iter().filter(|l| l.1 == port);
        let mut exact = on_port().filter(|l| l.0 == ip).peekable();
        if exact.peek().is_some() {
            return exact.all(|l| l.2);
        }
        let mut any = on_port().filter(|l| l.0.is_unspecified() && (l.0.is_ipv6() || ip.is_ipv4())).peekable();
        any.peek().is_some() && any.all(|l| l.2)
    }
}

/// "0100007F:1F90": each group of four bytes is in the byte order of the machine
fn address(s: &str) -> Option<(IpAddr, u16)> {
    let (ip, port) = s.split_once(':')?;
    let words: Option<Vec<[u8; 4]>> = (0..ip.len() / 8).map(|i| Some(u32::from_str_radix(ip.get(i * 8..i * 8 + 8)?, 16).ok()?.to_ne_bytes())).collect();
    let bytes = words?.concat();
    let ip = match bytes.len() {
        4 => Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?).into(),
        16 => IpAddr::from(Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?)).to_canonical(),
        _ => return None,
    };
    Some((ip, u16::from_str_radix(port, 16).ok()?))
}

fn drop_privileges() {
    #[repr(C)]
    struct Head {
        version: u32,
        pid: i32,
    }
    let head = Head { version: 0x2008_0522, pid: 0 };
    let none = [0u32; 6];
    // SAFETY: version 3 of the call takes this header and 2 x 3 words
    let ok = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 && libc::syscall(libc::SYS_capset, &head as *const Head, none.as_ptr()) == 0 };
    if !ok {
        fail(1, "cannot give up the privilege");
    }
}

// ---------------------------------------------------------------- packet socket

/// if_packet.h, not in the libc crate
const PACKET_RX_RING: libc::c_int = 5;
const PACKET_VERSION: libc::c_int = 10;
const TPACKET_V3: libc::c_int = 2;
const STATUS_USER: u32 = 1;
const PACKET_OUTGOING: u8 = 4;

/// Packets land in memory shared with the kernel, so a burst (a long prompt) is not lost.
struct Ring {
    fd: libc::c_int,
    mem: *mut u8,
}

enum Wait {
    Block,
    Nothing,
    NoReader,
}

impl Ring {
    /// Protocol 0: nothing arrives before `start`.
    fn open() -> io::Result<Self> {
        // SAFETY: plain socket call; SOCK_DGRAM leaves out the link header
        let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(Ring { fd, mem: ptr::null_mut() }) }
    }

    fn start(&mut self, ports: &[u16]) -> io::Result<()> {
        let mut code = filter(ports);
        let prog = libc::sock_fprog { len: code.len() as u16, filter: code.as_mut_ptr() };
        self.set(libc::SOL_SOCKET, libc::SO_ATTACH_FILTER, &prog)?;
        self.set(libc::SOL_PACKET, PACKET_VERSION, &TPACKET_V3)?;
        const FRAME: usize = 2048;
        // tpacket_req3: block size and count, frame size and count, flush time, private area, features
        let req = [BLOCK as u32, BLOCKS as u32, FRAME as u32, (BLOCK / FRAME * BLOCKS) as u32, FLUSH_MS, 0, 0];
        self.set(libc::SOL_PACKET, PACKET_RX_RING, &req)?;
        // SAFETY: a new mapping of the ring that was just made, kept until the process ends
        let m = unsafe { libc::mmap(ptr::null_mut(), BLOCK * BLOCKS, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, self.fd, 0) };
        if m == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        self.mem = m.cast();
        // SAFETY: all zero is a valid sockaddr_ll, interface 0 means all
        let mut a: libc::sockaddr_ll = unsafe { mem::zeroed() };
        a.sll_family = libc::AF_PACKET as u16;
        a.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
        // SAFETY: the address and its size belong together
        check(unsafe { libc::bind(self.fd, (&raw const a).cast(), mem::size_of_val(&a) as u32) })
    }

    fn set<T>(&self, level: libc::c_int, name: libc::c_int, v: &T) -> io::Result<()> {
        // SAFETY: the pointer and the size are those of `v`
        check(unsafe { libc::setsockopt(self.fd, level, name, (v as *const T).cast(), mem::size_of::<T>() as u32) })
    }

    fn word(&self, block: usize, at: usize) -> *mut u32 {
        // SAFETY: callers stay inside the block
        unsafe { self.mem.add(block * BLOCK + at).cast() }
    }

    fn ready(&self, block: usize) -> bool {
        // SAFETY: block_status, written by the kernel
        unsafe { std::sync::atomic::AtomicU32::from_ptr(self.word(block, 8)) }.load(std::sync::atomic::Ordering::Acquire) & STATUS_USER != 0
    }

    fn release(&self, block: usize) {
        // SAFETY: as above, gives the block back
        unsafe { std::sync::atomic::AtomicU32::from_ptr(self.word(block, 8)) }.store(0, std::sync::atomic::Ordering::Release);
    }

    fn wait(&self, block: usize) -> io::Result<Wait> {
        if self.ready(block) {
            return Ok(Wait::Block);
        }
        let mut p = [libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: 1, events: 0, revents: 0 }];
        // SAFETY: two entries, as said
        let n = unsafe { libc::poll(p.as_mut_ptr(), 2, CHECK.as_millis() as i32) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted { Ok(Wait::Nothing) } else { Err(e) };
        }
        if p[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Ok(Wait::NoReader);
        }
        if p[0].revents & libc::POLLERR != 0 {
            // an interface went down: reading the error clears it
            let (mut e, mut l) = (0i32, 4u32);
            // SAFETY: an int and its size
            unsafe { libc::getsockopt(self.fd, libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut e).cast(), &mut l) };
        }
        Ok(if self.ready(block) { Wait::Block } else { Wait::Nothing })
    }

    /// Calls `f(on loopback, outgoing, packet)` for each packet of a ready block.
    fn each(&self, block: usize, mut f: impl FnMut(bool, bool, &[u8])) {
        // SAFETY: the kernel filled this block and does not touch it until `release`; every offset
        // is checked against the block before it is used
        unsafe {
            let b = std::slice::from_raw_parts(self.mem.add(block * BLOCK), BLOCK);
            let u32_at = |i: usize| b.get(i..i + 4).map_or(0, |x| u32::from_ne_bytes(x.try_into().unwrap()) as usize);
            let u16_at = |i: usize| b.get(i..i + 2).map_or(0, |x| u16::from_ne_bytes(x.try_into().unwrap()));
            let mut at = u32_at(16);
            for _ in 0..u32_at(12) {
                let (next, len, net) = (u32_at(at), u32_at(at + 12), u16_at(at + 26) as usize);
                // the sockaddr_ll behind the 48 byte header: hatype at 8, pkttype at 10
                let kind = b.get(at + 58).copied().unwrap_or(0);
                if let Some(p) = b.get(at + net..at + net + len) {
                    f(u16_at(at + 56) == libc::ARPHRD_LOOPBACK, kind == PACKET_OUTGOING, p);
                }
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
    }
}

fn check(r: libc::c_int) -> io::Result<()> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Kernel filter: TCP packets from or to one of the ports. The packet starts with the IP header.
/// On loopback only the copy that comes in, as each packet passes there twice.
fn filter(ports: &[u16]) -> Vec<libc::sock_filter> {
    // places that stand for facts about the packet (SKF_AD_OFF and what is behind it)
    const PKTTYPE: u32 = 0xffff_f004;
    const HATYPE: u32 = 0xffff_f01c;
    const LD_B: u16 = 0x30;
    const LD_H: u16 = 0x28;
    const LD_H_X: u16 = 0x48;
    const LDX_HEAD: u16 = 0xb1;
    const AND: u16 = 0x54;
    const JEQ: u16 = 0x15;
    const JSET: u16 = 0x45;
    const RET: u16 = 0x06;
    let op = |code, k| libc::sock_filter { code, jt: 0, jf: 0, k };
    let jump = |code, k, jt: usize, jf: usize| libc::sock_filter { code, jt: jt as u8, jf: jf as u8, k };
    // the ports of one IP version: 2 loads, 2 x n compares, drop, pass
    let tail = |load, at: u32| {
        let n = ports.len();
        let mut v = vec![];
        for (part, off) in [0, 2].into_iter().enumerate() {
            v.push(op(load, at + off));
            for (i, &p) in ports.iter().enumerate() {
                // to "pass": the rest of this part, the other part, and the drop
                let left = (n - 1 - i) + if part == 0 { n + 1 } else { 0 } + 1;
                v.push(jump(JEQ, p as u32, left, 0));
            }
        }
        v.push(op(RET, 0));
        v.push(op(RET, u32::MAX));
        v
    };
    let v4 = tail(LD_H_X, 0);
    let mut c = vec![op(LD_B, PKTTYPE), jump(JEQ, PACKET_OUTGOING as u32, 0, 3), op(LD_H, HATYPE), jump(JEQ, libc::ARPHRD_LOOPBACK as u32, 0, 1), op(RET, 0)];
    c.extend([op(LD_B, 0), op(AND, 0xf0), jump(JEQ, 0x40, 0, 6 + v4.len())]);
    // IPv4: TCP, not a later fragment
    c.extend([op(LD_B, 9), jump(JEQ, 6, 1, 0), op(RET, 0), op(LD_H, 6), jump(JSET, 0x1fff, v4.len() - 1, 0), op(LDX_HEAD, 0)]);
    c.extend(v4);
    c.extend([jump(JEQ, 0x60, 1, 0), op(RET, 0), op(LD_B, 6), jump(JEQ, 6, 1, 0), op(RET, 0)]);
    c.extend(tail(LD_H, 40));
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The filter language, as far as it is used here.
    fn run(code: &[libc::sock_filter], p: &[u8]) -> u32 {
        run_on(code, p, 0, 772)
    }

    fn run_on(code: &[libc::sock_filter], p: &[u8], pkttype: u32, hatype: u32) -> u32 {
        let h = |i: usize| p.get(i..i + 2).map(|x| u16::from_be_bytes([x[0], x[1]]) as u32);
        let (mut a, mut x, mut pc) = (0u32, 0usize, 0);
        loop {
            let c = &code[pc];
            pc += 1;
            let k = c.k as usize;
            let v = match c.code {
                0x30 if c.k == 0xffff_f004 => Some(pkttype),
                0x28 if c.k == 0xffff_f01c => Some(hatype),
                0x30 => p.get(k).map(|&b| b as u32),
                0x28 => h(k),
                0x48 => h(x + k),
                0xb1 => {
                    x = (p[k] & 15) as usize * 4;
                    Some(a)
                }
                0x54 => Some(a & c.k),
                0x15 | 0x45 => {
                    let yes = if c.code == 0x15 { a == c.k } else { a & c.k != 0 };
                    pc += if yes { c.jt } else { c.jf } as usize;
                    Some(a)
                }
                0x06 => return c.k,
                _ => unreachable!(),
            };
            let Some(v) = v else { return 0 };
            a = v;
        }
    }

    #[test]
    fn kernel_filter() {
        for ports in [&[8080u16][..], &[80, 8080, 9000]] {
            let f = filter(ports);
            let v4 = |a, b| packet::build(([1, 2, 3, 4], a), ([5, 6, 7, 8], b), 0, 0, b"");
            for (a, b, ok) in [(8080, 5, true), (5, 8080, true), (5, 6, false), (8081, 8079, false)] {
                let p = v4(a, b);
                assert_eq!(run(&f, &p) != 0, ok, "{ports:?} {a} {b}");
                let mut six = vec![0x60, 0, 0, 0, 0, 20, 6, 64];
                six.extend([0; 32]);
                six.extend(&p[20..]);
                assert_eq!(run(&f, &six) != 0, ok, "v6 {ports:?} {a} {b}");
                six[6] = 17;
                assert_eq!(run(&f, &six), 0);
            }
            let mut p = v4(8080, 8080);
            // (going out, on loopback)
            assert_eq!((run_on(&f, &p, 4, 772), run_on(&f, &p, 4, 1) != 0, run_on(&f, &p, 0, 1) != 0), (0, true, true));
            p[7] = 1; // a later fragment
            assert_eq!(run(&f, &p), 0);
            p[7] = 0;
            p[9] = 17;
            assert_eq!(run(&f, &p), 0);
            assert_eq!(run(&f, &[0, 1, 8, 0, 6, 4, 0, 1]), 0); // ARP
        }
    }

    #[test]
    fn addresses() {
        assert_eq!(address("0100007F:1F90"), Some(("127.0.0.1".parse().unwrap(), 8080)));
        assert_eq!(address("00000000000000000000000001000000:0050"), Some(("::1".parse().unwrap(), 80)));
        assert_eq!(address("0000000000000000FFFF00000100007F:0050"), Some(("127.0.0.1".parse().unwrap(), 80)));
        assert_eq!(address("nonsense"), None);
    }

    #[test]
    fn only_the_servers_own_address() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        // someone else has 127.0.0.1:8080, the server has the rest
        let l = Listening(vec![(ip("127.0.0.1"), 8080, false), (ip("0.0.0.0"), 8080, true), (ip("::"), 90, true), (ip("0.0.0.0"), 70, false)]);
        assert_eq!(l.ports(), [90, 8080]);
        assert!(l.has((ip("10.0.0.1"), 8080)) && l.has((ip("::ffff:10.0.0.1"), 8080)));
        assert!(!l.has((ip("127.0.0.1"), 8080)) && !l.has((ip("::1"), 8080)) && !l.has((ip("10.0.0.1"), 70)) && !l.has((ip("10.0.0.1"), 81)));
        assert!(l.has((ip("::1"), 90)) && l.has((ip("10.0.0.1"), 90)));
    }
}
