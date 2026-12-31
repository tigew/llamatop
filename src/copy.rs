//! libllamatop_copy.so: for a llama-server on a machine where reading network packets is not permitted,
//! such as in a rented container. The server is started with it in LD_PRELOAD, and it gives llamatop a
//! copy of what the server receives and sends. It runs inside of the server, so it is kept small:
//! - It only stands before `listen`, `recv`, `send` and `shutdown`, and always does the real call first,
//!   with the same result. Without a reader that is all it does.
//! - The copy is put into a queue, and other threads pass it on. A reader that is too slow is cut off, so the
//!   server never waits for one.
//! - Readers come through a unix socket in a folder that only the user of the server can enter. It is not
//!   on the network. Nothing is written to a file.
//! - In any other program than llama-server it does nothing, and nothing of it can end the server.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, c_int, c_void};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixListener;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use std::{fs, thread};

/// bytes that may wait for one reader. A prompt of a million tokens has about 5 MB.
const WAITING: usize = 64 << 20;
const READERS: usize = 8;
/// data in one packet; its length has to fit in 16 bits
const PART: usize = 60_000;
const FIN: u8 = 1;

/// Is there any reader?
static ON: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static PORTS: Mutex<Vec<u16>> = Mutex::new(vec![]);
static HUB: Mutex<Option<Hub>> = Mutex::new(None);

type Address = (IpAddr, u16);

#[derive(Default)]
struct Hub {
    readers: Vec<Arc<Reader>>,
    flows: HashMap<c_int, Flow>,
}

struct Flow {
    peer: Address,
    own: Address,
    /// what was received and sent so far
    up: u32,
    down: u32,
}

struct Reader {
    fd: OwnedFd,
    queue: Mutex<Queue>,
    more: Condvar,
}

#[derive(Default)]
struct Queue {
    parts: VecDeque<Arc<Vec<u8>>>,
    size: usize,
    over: bool,
}

/// A panic elsewhere must not become one here.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- the calls

/// The function of the C library that ours stands before.
fn real(cache: &AtomicUsize, name: &CStr) -> Option<usize> {
    let mut p = cache.load(Relaxed);
    if p == 0 {
        p = unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) } as usize;
        cache.store(p, Relaxed);
    }
    (p != 0).then_some(p)
}

fn no_such_call() {
    unsafe { *libc::__errno_location() = libc::ENOSYS };
}

/// The caller sees neither a panic nor another errno.
fn aside(f: impl FnOnce()) {
    let e = unsafe { *libc::__errno_location() };
    let _ = catch_unwind(AssertUnwindSafe(f));
    unsafe { *libc::__errno_location() = e };
}

type Transfer = unsafe extern "C" fn(c_int, *mut c_void, usize, c_int) -> isize;

/// # Safety
/// As for recv(2).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn recv(fd: c_int, buf: *mut c_void, len: usize, flags: c_int) -> isize {
    static REAL: AtomicUsize = AtomicUsize::new(0);
    let Some(f) = real(&REAL, c"recv") else {
        no_such_call();
        return -1;
    };
    let n = unsafe { std::mem::transmute::<usize, Transfer>(f)(fd, buf, len, flags) };
    if ON.load(Acquire) && len > 0 {
        if n > 0 && flags & libc::MSG_PEEK == 0 {
            aside(|| copy(fd, true, unsafe { std::slice::from_raw_parts(buf as *const u8, (n as usize).min(len)) }));
        } else if n == 0 {
            aside(|| end(fd));
        }
    }
    n
}

/// # Safety
/// As for send(2).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn send(fd: c_int, buf: *const c_void, len: usize, flags: c_int) -> isize {
    static REAL: AtomicUsize = AtomicUsize::new(0);
    let Some(f) = real(&REAL, c"send") else {
        no_such_call();
        return -1;
    };
    let n = unsafe { std::mem::transmute::<usize, Transfer>(f)(fd, buf as *mut c_void, len, flags) };
    if n > 0 && ON.load(Acquire) {
        aside(|| copy(fd, false, unsafe { std::slice::from_raw_parts(buf as *const u8, (n as usize).min(len)) }));
    }
    n
}

/// # Safety
/// As for shutdown(2).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shutdown(fd: c_int, how: c_int) -> c_int {
    static REAL: AtomicUsize = AtomicUsize::new(0);
    let Some(f) = real(&REAL, c"shutdown") else {
        no_such_call();
        return -1;
    };
    let r = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(c_int, c_int) -> c_int>(f)(fd, how) };
    if how != libc::SHUT_RD && ON.load(Acquire) {
        aside(|| end(fd));
    }
    r
}

/// # Safety
/// As for listen(2).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn listen(fd: c_int, backlog: c_int) -> c_int {
    static REAL: AtomicUsize = AtomicUsize::new(0);
    let Some(f) = real(&REAL, c"listen") else {
        no_such_call();
        return -1;
    };
    let r = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(c_int, c_int) -> c_int>(f)(fd, backlog) };
    if r == 0 {
        aside(|| {
            if let Some((_, port)) = name_of(fd, libc::getsockname)
                && is_server()
            {
                let mut p = lock(&PORTS);
                if !p.contains(&port) {
                    p.push(port);
                }
                drop(p);
                start();
            }
        });
    }
    r
}

fn is_server() -> bool {
    fs::read_to_string("/proc/self/comm").is_ok_and(|c| ["llama-server", "llama"].contains(&c.trim()))
}

type NameCall = unsafe extern "C" fn(c_int, *mut libc::sockaddr, *mut libc::socklen_t) -> c_int;

/// The address of a TCP socket, or None for anything else.
fn name_of(fd: c_int, call: NameCall) -> Option<Address> {
    let mut a: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut n = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    if unsafe { call(fd, (&raw mut a).cast(), &mut n) } != 0 {
        return None;
    }
    match a.ss_family as c_int {
        libc::AF_INET => {
            let a = unsafe { &*(&raw const a).cast::<libc::sockaddr_in>() };
            Some((Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)).into(), u16::from_be(a.sin_port)))
        }
        libc::AF_INET6 => {
            let a = unsafe { &*(&raw const a).cast::<libc::sockaddr_in6>() };
            Some((Ipv6Addr::from(a.sin6_addr.s6_addr), u16::from_be(a.sin6_port))).map(|(i, p)| (i.to_canonical(), p))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- the copy

fn copy(fd: c_int, up: bool, data: &[u8]) {
    // connections that the server itself opens are not of interest
    let Some(own) = name_of(fd, libc::getsockname).filter(|a| lock(&PORTS).contains(&a.1)) else { return };
    let Some(peer) = name_of(fd, libc::getpeername) else { return };
    // both have to be of the same kind in a packet
    let own = if own.0.is_ipv4() == peer.0.is_ipv4() { own } else { (peer.0, own.1) };
    let mut hub = lock(&HUB);
    let Some(hub) = hub.as_mut() else { return };
    if hub.flows.get(&fd).is_some_and(|f| f.peer != peer) {
        hub.end(fd);
    }
    let f = hub.flows.entry(fd).or_insert(Flow { peer, own, up: 1, down: 1 });
    let mut out = Vec::with_capacity(data.len() + 64 * (data.len() / PART + 1));
    for d in data.chunks(PART) {
        let (from, to, at) = if up { (f.peer, f.own, &mut f.up) } else { (f.own, f.peer, &mut f.down) };
        packet(&mut out, from, to, *at, 0, d);
        *at = at.wrapping_add(d.len() as u32);
    }
    hub.give(out);
}

fn end(fd: c_int) {
    if let Some(h) = lock(&HUB).as_mut() {
        h.end(fd);
    }
}

impl Hub {
    fn end(&mut self, fd: c_int) {
        if let Some(f) = self.flows.remove(&fd) {
            let mut out = vec![];
            packet(&mut out, f.own, f.peer, f.down, FIN, &[]);
            self.give(out);
        }
    }

    fn give(&mut self, b: Vec<u8>) {
        let b = Arc::new(b);
        self.readers.retain(|r| {
            let mut q = lock(&r.queue);
            if q.size + b.len() > WAITING {
                // with a hole in it the rest would be of no use, so it has to come again
                (q.over, q.size) = (true, 0);
                q.parts.clear();
            }
            if !q.over {
                q.size += b.len();
                q.parts.push_back(b.clone());
            }
            r.more.notify_one();
            !q.over
        });
        if self.readers.is_empty() {
            ON.store(false, Release);
        }
    }
}

/// As llamatop-tap passes it on: the length, and the packet as it could have been on the network.
fn packet(out: &mut Vec<u8>, from: Address, to: Address, seq: u32, flags: u8, data: &[u8]) {
    let tcp = 20 + data.len();
    match (from.0, to.0) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            out.extend((20 + tcp as u32).to_le_bytes());
            out.extend([0x45, 0]);
            out.extend((20 + tcp as u16).to_be_bytes());
            out.extend([0, 0, 0x40, 0, 64, 6, 0, 0]);
            out.extend(a.octets());
            out.extend(b.octets());
        }
        (a, b) => {
            let six = |a: IpAddr| match a {
                IpAddr::V4(a) => a.to_ipv6_mapped(),
                IpAddr::V6(a) => a,
            };
            out.extend((40 + tcp as u32).to_le_bytes());
            out.extend([0x60, 0, 0, 0]);
            out.extend((tcp as u16).to_be_bytes());
            out.extend([6, 64]);
            out.extend(six(a).octets());
            out.extend(six(b).octets());
        }
    }
    out.extend(from.1.to_be_bytes());
    out.extend(to.1.to_be_bytes());
    out.extend(seq.to_be_bytes());
    out.extend([0, 0, 0, 0, 0x50, flags, 0, 0, 0, 0, 0, 0]);
    out.extend(data);
}

// ---------------------------------------------------------------- the readers

fn start() {
    if STARTED.swap(true, Relaxed) {
        return;
    }
    let uid = unsafe { libc::geteuid() };
    let dir = PathBuf::from(format!("/tmp/llamatop-{uid}"));
    match open(&dir, uid) {
        Ok(l) => {
            let _ = small().spawn(move || accept(l, uid));
        }
        // it goes to the log of the server
        Err(e) => eprintln!("llamatop: no copy of the text, {}: {e}", dir.display()),
    }
}

fn small() -> thread::Builder {
    thread::Builder::new().name("llamatop".into()).stack_size(256 << 10)
}

fn open(dir: &Path, uid: u32) -> io::Result<UnixListener> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    // someone else may have made it
    let m = fs::symlink_metadata(dir)?;
    if !m.is_dir() || m.uid() != uid || m.mode() & 0o077 != 0 {
        return Err(io::Error::other("this folder is not only for you"));
    }
    // of servers that were killed
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name();
        if let Some(pid) = name.to_str().and_then(|n| n.strip_suffix(".sock")?.parse::<u32>().ok())
            && (pid == std::process::id() || !Path::new(&format!("/proc/{pid}")).exists())
        {
            let _ = fs::remove_file(e.path());
        }
    }
    UnixListener::bind(dir.join(format!("{}.sock", std::process::id())))
}

/// The signals of the server are not for these threads.
fn no_signals() {
    unsafe {
        let mut s: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut s);
        libc::pthread_sigmask(libc::SIG_BLOCK, &s, std::ptr::null_mut());
    }
}

fn accept(l: UnixListener, uid: u32) {
    no_signals();
    loop {
        let Ok((s, _)) = l.accept() else {
            thread::sleep(Duration::from_secs(1));
            continue;
        };
        let mut c = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
        let mut n = size_of::<libc::ucred>() as libc::socklen_t;
        let known = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut c).cast(), &mut n) } == 0;
        if !known || c.uid != uid && c.uid != 0 {
            continue;
        }
        let names: Vec<String> = lock(&PORTS).iter().map(u16::to_string).collect();
        let r = Arc::new(Reader { fd: s.into(), queue: Mutex::default(), more: Condvar::new() });
        lock(&r.queue).parts.push_back(Arc::new(format!("llamatop-tap 1 {}\n", names.join(" ")).into_bytes()));
        {
            let mut hub = lock(&HUB);
            let hub = hub.get_or_insert_default();
            if hub.readers.len() >= READERS {
                continue;
            }
            if hub.readers.is_empty() {
                // nobody counted along
                hub.flows.clear();
            }
            hub.readers.push(r.clone());
            ON.store(true, Release);
        }
        let mine = r.clone();
        if small().spawn(move || pass_on(&mine)).is_err() {
            leave(&r);
        }
    }
}

fn leave(r: &Arc<Reader>) {
    lock(&r.queue).over = true;
    if let Some(h) = lock(&HUB).as_mut() {
        h.readers.retain(|o| !Arc::ptr_eq(o, r));
        if h.readers.is_empty() {
            ON.store(false, Release);
        }
    }
}

fn pass_on(r: &Arc<Reader>) {
    no_signals();
    loop {
        let part = {
            let q = lock(&r.queue);
            let mut q = if q.parts.is_empty() && !q.over { r.more.wait_timeout(q, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0 } else { q };
            if q.over {
                break;
            }
            let p = q.parts.pop_front();
            q.size -= p.as_ref().map_or(0, |p| p.len()).min(q.size);
            p
        };
        let fine = match part {
            Some(p) => write(&r.fd, &p),
            None => is_there(&r.fd),
        };
        if !fine {
            break;
        }
    }
    leave(r);
}

/// Not with `write`, whose signal for a closed socket would end the server.
fn write(fd: &OwnedFd, mut b: &[u8]) -> bool {
    while !b.is_empty() {
        let n = unsafe { libc::sendto(fd.as_raw_fd(), b.as_ptr().cast(), b.len(), libc::MSG_NOSIGNAL, std::ptr::null(), 0) };
        match n {
            0 => return false,
            n if n > 0 => b = &b[n as usize..],
            _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            _ => return false,
        }
    }
    true
}

fn is_there(fd: &OwnedFd) -> bool {
    let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLRDHUP, revents: 0 };
    unsafe { libc::poll(&mut p, 1, 0) <= 0 }
}

#[cfg(test)]
#[path = "packet.rs"]
mod packets;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_as_on_the_network() {
        let v4 = |p| (IpAddr::from([127, 0, 0, 1]), p);
        let v6 = |p| (IpAddr::from(Ipv6Addr::LOCALHOST), p);
        let big = vec![7; PART];
        for (a, b) in [(v4(5), v4(8080)), (v6(5), v6(8080))] {
            let mut out = vec![];
            packet(&mut out, a, b, 9, FIN, &big);
            let (len, p) = out.split_at(4);
            assert_eq!(u32::from_le_bytes(len.try_into().unwrap()) as usize, p.len());
            let s = packets::parse(p).unwrap();
            assert_eq!((s.src, s.dst, s.seq, s.fin, s.data), (a, b, 9, true, &big[..]));
        }
    }

    #[test]
    fn a_slow_reader_is_cut_off() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let r = Arc::new(Reader { fd: a.into(), queue: Mutex::default(), more: Condvar::new() });
        let mut h = Hub { readers: vec![r.clone()], ..Default::default() };
        h.give(vec![0; WAITING]);
        let state = |h: &Hub| {
            let q = lock(&r.queue);
            (h.readers.len(), q.parts.len(), q.over)
        };
        assert_eq!(state(&h), (1, 1, false));
        h.give(vec![0]);
        assert_eq!(state(&h), (0, 0, true));
    }

    #[test]
    fn a_folder_of_someone_else() {
        let d = std::env::temp_dir().join(format!("llamatop-copy-{}", std::process::id()));
        let uid = unsafe { libc::geteuid() };
        assert!(open(&d, uid).is_ok() && open(&d, uid).is_ok() && open(&d, uid + 1).is_err());
        fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(open(&d, uid).is_err());
        fs::remove_dir_all(d).unwrap();
    }
}
