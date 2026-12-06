//! A user-mode IP gateway for the emulated phone's packet data, like QEMU's slirp: the guest's
//! TCP connections and UDP datagrams become the host's own sockets, so no root, no tun device and
//! no host routing changes. ICMP echo to the gateway is answered; other ICMP is dropped.
//!
//! Addresses (guest view): the phone 10.64.0.2, the gateway 10.64.0.1, DNS 10.64.0.3 (relayed to
//! the host's first resolver in /etc/resolv.conf). Other destinations are the real ones.
//!
//! `PALM_NET_LOG=1` logs connections (host and port only, never payloads).

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

pub const GUEST: Ipv4Addr = Ipv4Addr::new(10, 64, 0, 2);
pub const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 64, 0, 1);
pub const DNS: Ipv4Addr = Ipv4Addr::new(10, 64, 0, 3);

const MSS: usize = 1360;
const WINDOW: u32 = 16384;

fn csum(data: &[u8], init: u32) -> u16 {
    let mut s = init;
    for c in data.chunks(2) {
        s += if c.len() == 2 { u16::from_be_bytes([c[0], c[1]]) as u32 } else { (c[0] as u32) << 8 };
    }
    while s >> 16 != 0 {
        s = (s & 0xffff) + (s >> 16);
    }
    !(s as u16)
}

fn pseudo(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, len: usize) -> u32 {
    let (a, b) = (src.octets(), dst.octets());
    u16::from_be_bytes([a[0], a[1]]) as u32
        + u16::from_be_bytes([a[2], a[3]]) as u32
        + u16::from_be_bytes([b[0], b[1]]) as u32
        + u16::from_be_bytes([b[2], b[3]]) as u32
        + proto as u32
        + len as u32
}

fn ipv4(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, payload: &[u8], id: u16) -> Vec<u8> {
    let len = 20 + payload.len();
    let mut p = vec![0x45, 0, (len >> 8) as u8, len as u8, (id >> 8) as u8, id as u8, 0x40, 0, 64, proto, 0, 0];
    p.extend_from_slice(&src.octets());
    p.extend_from_slice(&dst.octets());
    let c = csum(&p, 0);
    p[10..12].copy_from_slice(&c.to_be_bytes());
    p.extend_from_slice(payload);
    p
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    gport: u16,
    dst: Ipv4Addr,
    dport: u16,
}

#[derive(PartialEq, Debug)]
enum TcpState {
    /// the host connect is in progress; SYN-ACK when it lands
    Connecting,
    /// SYN-ACK sent, waiting for the guest's ACK
    SynReceived,
    Established,
    /// the host side closed: our FIN is queued or sent
    HostClosed,
    Closed,
}

struct Tcp {
    state: TcpState,
    stream: Option<TcpStream>,
    pending: Option<Receiver<std::io::Result<TcpStream>>>,
    /// next sequence number we send, the oldest unacknowledged one
    snd_nxt: u32,
    snd_una: u32,
    /// the next byte expected from the guest
    rcv_nxt: u32,
    /// the guest's window and MSS
    wnd: u32,
    mss: usize,
    /// bytes from the host not yet acknowledged by the guest, starting at snd_una
    unacked: VecDeque<u8>,
    /// guest data not yet written to the host
    to_host: Vec<u8>,
    host_eof: bool,
    fin_sent: bool,
    guest_fin: bool,
    last_send: Instant,
}

struct Udp {
    sock: UdpSocket,
    last: Instant,
}

pub struct Nat {
    tcp: HashMap<Key, Tcp>,
    udp: HashMap<Key, Udp>,
    /// IP packets for the guest
    pub out: VecDeque<Vec<u8>>,
    resolver: Option<Ipv4Addr>,
    ip_id: u16,
    isn: u32,
    log: bool,
}

impl Default for Nat {
    fn default() -> Self {
        Self::new()
    }
}

impl Nat {
    pub fn new() -> Nat {
        let resolver = std::fs::read_to_string("/etc/resolv.conf").ok().and_then(|t| {
            t.lines().filter_map(|l| l.trim().strip_prefix("nameserver")).find_map(|a| a.trim().parse::<Ipv4Addr>().ok())
        });
        Nat { tcp: HashMap::new(), udp: HashMap::new(), out: VecDeque::new(), resolver, ip_id: 1, isn: 0x1000_0000, log: std::env::var("PALM_NET_LOG").is_ok() }
    }

    fn send_ip(&mut self, src: Ipv4Addr, proto: u8, payload: &[u8]) {
        self.ip_id = self.ip_id.wrapping_add(1);
        let p = ipv4(src, GUEST, proto, payload, self.ip_id);
        self.out.push_back(p);
    }

    /// A packet from the guest.
    pub fn input(&mut self, p: &[u8]) {
        if p.len() < 20 || p[0] >> 4 != 4 {
            return;
        }
        let ihl = ((p[0] & 15) as usize) * 4;
        let total = (u16::from_be_bytes([p[2], p[3]]) as usize).min(p.len());
        if total < ihl {
            return;
        }
        let proto = p[9];
        let src = Ipv4Addr::new(p[12], p[13], p[14], p[15]);
        let dst = Ipv4Addr::new(p[16], p[17], p[18], p[19]);
        let body = &p[ihl..total];
        match proto {
            1 => self.icmp(src, dst, body),
            6 => self.tcp_in(dst, body),
            17 => self.udp_in(dst, body),
            _ => {}
        }
    }

    fn icmp(&mut self, _src: Ipv4Addr, dst: Ipv4Addr, b: &[u8]) {
        if b.len() >= 8 && b[0] == 8 && (dst == GATEWAY || dst == DNS) {
            let mut r = b.to_vec();
            r[0] = 0;
            r[2] = 0;
            r[3] = 0;
            let c = csum(&r, 0);
            r[2..4].copy_from_slice(&c.to_be_bytes());
            self.send_ip(dst, 1, &r);
        }
    }

    fn real_dst(&self, dst: Ipv4Addr) -> Option<Ipv4Addr> {
        if dst == DNS {
            self.resolver
        } else if dst == GATEWAY {
            Some(Ipv4Addr::LOCALHOST)
        } else {
            Some(dst)
        }
    }

    fn udp_in(&mut self, dst: Ipv4Addr, b: &[u8]) {
        if b.len() < 8 {
            return;
        }
        let gport = u16::from_be_bytes([b[0], b[1]]);
        let dport = u16::from_be_bytes([b[2], b[3]]);
        let len = (u16::from_be_bytes([b[4], b[5]]) as usize).clamp(8, b.len());
        let data = &b[8..len];
        let Some(real) = self.real_dst(dst) else { return };
        let key = Key { gport, dst, dport };
        if !self.udp.contains_key(&key) {
            let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return };
            let _ = sock.set_nonblocking(true);
            if self.log {
                eprintln!("net: udp {}:{} from guest port {gport}", if dst == DNS { "dns".to_string() } else { real.to_string() }, dport);
            }
            self.udp.insert(key, Udp { sock, last: Instant::now() });
        }
        let u = self.udp.get_mut(&key).unwrap();
        u.last = Instant::now();
        let _ = u.sock.send_to(data, SocketAddrV4::new(real, dport));
    }

    fn tcp_segment(&mut self, key: Key, seq: u32, ack: u32, flags: u8, data: &[u8], wnd: u16, mss: bool) {
        let mut h = Vec::with_capacity(24 + data.len());
        h.extend_from_slice(&key.dport.to_be_bytes());
        h.extend_from_slice(&key.gport.to_be_bytes());
        h.extend_from_slice(&seq.to_be_bytes());
        h.extend_from_slice(&ack.to_be_bytes());
        h.push(if mss { 0x60 } else { 0x50 });
        h.push(flags);
        h.extend_from_slice(&wnd.to_be_bytes());
        h.extend_from_slice(&[0, 0, 0, 0]);
        if mss {
            h.extend_from_slice(&[2, 4, (MSS >> 8) as u8, MSS as u8]);
        }
        h.extend_from_slice(data);
        let c = csum(&h, pseudo(key.dst, GUEST, 6, h.len()));
        h[16..18].copy_from_slice(&c.to_be_bytes());
        self.send_ip(key.dst, 6, &h);
    }

    fn rst(&mut self, key: Key, seq: u32, ack: u32) {
        self.tcp_segment(key, seq, ack, 0x14, &[], 0, false);
    }

    fn tcp_in(&mut self, dst: Ipv4Addr, b: &[u8]) {
        if b.len() < 20 {
            return;
        }
        let gport = u16::from_be_bytes([b[0], b[1]]);
        let dport = u16::from_be_bytes([b[2], b[3]]);
        let seq = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
        let ack = u32::from_be_bytes([b[8], b[9], b[10], b[11]]);
        let off = ((b[12] >> 4) as usize * 4).clamp(20, b.len());
        let flags = b[13];
        let wnd = u16::from_be_bytes([b[14], b[15]]) as u32;
        let data = &b[off..];
        let key = Key { gport, dst, dport };
        let (syn, ackf, fin, rst) = (flags & 2 != 0, flags & 0x10 != 0, flags & 1 != 0, flags & 4 != 0);

        if syn && !ackf {
            if self.tcp.contains_key(&key) {
                return; // a retransmitted SYN while connecting
            }
            let mut mss = 536;
            let mut i = 20;
            while i + 1 < off {
                match b[i] {
                    0 => break,
                    1 => i += 1,
                    k => {
                        let l = b[i + 1] as usize;
                        if k == 2 && l == 4 && i + 4 <= off {
                            mss = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
                        }
                        i += l.max(2);
                    }
                }
            }
            let Some(real) = self.real_dst(dst) else {
                self.rst(key, 0, seq.wrapping_add(1));
                return;
            };
            if self.log {
                eprintln!("net: tcp connect {real}:{dport} from guest port {gport}");
            }
            let (tx, rx) = channel();
            let addr = SocketAddr::V4(SocketAddrV4::new(real, dport));
            std::thread::spawn(move || {
                let _ = tx.send(TcpStream::connect_timeout(&addr, Duration::from_secs(15)));
            });
            self.isn = self.isn.wrapping_add(0x0101_7777);
            let isn = self.isn;
            self.tcp.insert(
                key,
                Tcp {
                    state: TcpState::Connecting,
                    stream: None,
                    pending: Some(rx),
                    snd_nxt: isn,
                    snd_una: isn,
                    rcv_nxt: seq.wrapping_add(1),
                    wnd,
                    mss: mss.min(MSS),
                    unacked: VecDeque::new(),
                    to_host: Vec::new(),
                    host_eof: false,
                    fin_sent: false,
                    guest_fin: false,
                    last_send: Instant::now(),
                },
            );
            return;
        }
        let Some(t) = self.tcp.get_mut(&key) else {
            if !rst {
                let a = seq.wrapping_add(data.len() as u32 + (syn as u32) + (fin as u32));
                self.rst(key, ack, a);
            }
            return;
        };
        if rst {
            t.state = TcpState::Closed;
            self.tcp.remove(&key);
            return;
        }
        t.wnd = wnd;
        if ackf {
            if t.state == TcpState::SynReceived && ack == t.snd_nxt {
                t.state = TcpState::Established;
            }
            // drop what the guest acknowledged
            let acked = ack.wrapping_sub(t.snd_una);
            let inflight = t.snd_nxt.wrapping_sub(t.snd_una);
            if acked as i32 > 0 && acked <= inflight {
                let mut n = acked as usize;
                if t.fin_sent && ack == t.snd_nxt {
                    n -= 1; // the FIN's sequence number
                }
                let n = n.min(t.unacked.len());
                t.unacked.drain(..n);
                t.snd_una = ack;
            }
        }
        let mut need_ack = false;
        if !data.is_empty() {
            if seq == t.rcv_nxt {
                t.to_host.extend_from_slice(data);
                t.rcv_nxt = t.rcv_nxt.wrapping_add(data.len() as u32);
            }
            need_ack = true;
        }
        if fin && seq.wrapping_add(data.len() as u32) == t.rcv_nxt && !t.guest_fin {
            t.guest_fin = true;
            t.rcv_nxt = t.rcv_nxt.wrapping_add(1);
            need_ack = true;
        }
        let (snd, rcv) = (t.snd_nxt, t.rcv_nxt);
        if need_ack {
            self.tcp_segment(key, snd, rcv, 0x10, &[], WINDOW as u16, false);
        }
        self.flush_to_host(key);
    }

    fn flush_to_host(&mut self, key: Key) {
        let Some(t) = self.tcp.get_mut(&key) else { return };
        if let Some(s) = t.stream.as_mut() {
            while !t.to_host.is_empty() {
                match s.write(&t.to_host) {
                    Ok(0) => break,
                    Ok(n) => {
                        t.to_host.drain(..n);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        t.to_host.clear();
                        break;
                    }
                }
            }
            if t.guest_fin && t.to_host.is_empty() {
                let _ = s.shutdown(std::net::Shutdown::Write);
            }
        }
    }

    /// Move host data toward the guest. Call often (each USB frame).
    pub fn poll(&mut self) {
        // UDP replies
        let mut got = Vec::new();
        let mut buf = [0u8; 2048];
        for (k, u) in self.udp.iter() {
            while let Ok((n, _)) = u.sock.recv_from(&mut buf) {
                got.push((*k, buf[..n].to_vec()));
            }
        }
        for (k, d) in got {
            let mut h = Vec::with_capacity(8 + d.len());
            h.extend_from_slice(&k.dport.to_be_bytes());
            h.extend_from_slice(&k.gport.to_be_bytes());
            h.extend_from_slice(&((8 + d.len()) as u16).to_be_bytes());
            h.extend_from_slice(&[0, 0]);
            h.extend_from_slice(&d);
            let c = csum(&h, pseudo(k.dst, GUEST, 17, h.len()));
            h[6..8].copy_from_slice(&(if c == 0 { 0xffff } else { c }).to_be_bytes());
            self.send_ip(k.dst, 17, &h);
        }
        self.udp.retain(|_, u| u.last.elapsed() < Duration::from_secs(60));

        let keys: Vec<Key> = self.tcp.keys().copied().collect();
        for key in keys {
            self.tcp_poll(key);
        }
        self.tcp.retain(|_, t| t.state != TcpState::Closed);
    }

    fn tcp_poll(&mut self, key: Key) {
        let t = self.tcp.get_mut(&key).unwrap();
        if t.state == TcpState::Connecting {
            let r = t.pending.as_ref().and_then(|rx| rx.try_recv().ok());
            match r {
                None => return,
                Some(Ok(s)) => {
                    let _ = s.set_nonblocking(true);
                    let _ = s.set_nodelay(true);
                    t.stream = Some(s);
                    t.pending = None;
                    t.state = TcpState::SynReceived;
                    let (isn, rcv) = (t.snd_nxt, t.rcv_nxt);
                    t.snd_nxt = isn.wrapping_add(1);
                    t.snd_una = t.snd_nxt;
                    t.last_send = Instant::now();
                    self.tcp_segment(key, isn, rcv, 0x12, &[], WINDOW as u16, true);
                    return;
                }
                Some(Err(e)) => {
                    if self.log {
                        eprintln!("net: tcp connect failed: {e}");
                    }
                    let rcv = t.rcv_nxt;
                    t.state = TcpState::Closed;
                    self.rst(key, 0, rcv);
                    return;
                }
            }
        }
        if t.state == TcpState::SynReceived {
            if t.last_send.elapsed() > Duration::from_secs(2) {
                let (isn, rcv) = (t.snd_nxt.wrapping_sub(1), t.rcv_nxt);
                t.last_send = Instant::now();
                self.tcp_segment(key, isn, rcv, 0x12, &[], WINDOW as u16, true);
            }
            return;
        }
        self.flush_to_host(key);
        let t = self.tcp.get_mut(&key).unwrap();
        // read from the host while the guest has room
        let inflight = t.unacked.len();
        let room = (t.wnd as usize).saturating_sub(inflight).min(64 * 1024);
        if room > 0 && !t.host_eof {
            if let Some(s) = t.stream.as_mut() {
                let mut buf = vec![0u8; room];
                match s.read(&mut buf) {
                    Ok(0) => t.host_eof = true,
                    Ok(n) => {
                        let start = t.unacked.len();
                        t.unacked.extend(&buf[..n]);
                        let rcv = t.rcv_nxt;
                        let mss = t.mss;
                        let seq0 = t.snd_una.wrapping_add(start as u32);
                        let data: Vec<u8> = t.unacked.iter().skip(start).copied().collect();
                        t.snd_nxt = seq0.wrapping_add(n as u32);
                        t.last_send = Instant::now();
                        for (i, c) in data.chunks(mss).enumerate() {
                            let flags = if (i + 1) * mss >= data.len() { 0x18 } else { 0x10 };
                            self.tcp_segment(key, seq0.wrapping_add((i * mss) as u32), rcv, flags, c, WINDOW as u16, false);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(_) => t.host_eof = true,
                }
            }
        }
        let t = self.tcp.get_mut(&key).unwrap();
        // retransmit what has waited too long
        if !t.unacked.is_empty() && t.last_send.elapsed() > Duration::from_millis(1500) {
            let (una, rcv, mss) = (t.snd_una, t.rcv_nxt, t.mss);
            let data: Vec<u8> = t.unacked.iter().take((t.wnd as usize).max(mss)).copied().collect();
            t.last_send = Instant::now();
            for (i, c) in data.chunks(mss).enumerate() {
                self.tcp_segment(key, una.wrapping_add((i * mss) as u32), rcv, 0x10, c, WINDOW as u16, false);
            }
            return;
        }
        let t = self.tcp.get_mut(&key).unwrap();
        if t.host_eof && t.unacked.is_empty() {
            if !t.fin_sent {
                t.fin_sent = true;
                t.state = TcpState::HostClosed;
                let (snd, rcv) = (t.snd_nxt, t.rcv_nxt);
                t.snd_nxt = snd.wrapping_add(1);
                t.last_send = Instant::now();
                self.tcp_segment(key, snd, rcv, 0x11, &[], WINDOW as u16, false);
            } else if t.guest_fin && t.snd_una == t.snd_nxt {
                t.state = TcpState::Closed;
            } else if t.snd_una != t.snd_nxt && t.last_send.elapsed() > Duration::from_millis(1500) {
                let (snd, rcv) = (t.snd_nxt.wrapping_sub(1), t.rcv_nxt);
                t.last_send = Instant::now();
                self.tcp_segment(key, snd, rcv, 0x11, &[], WINDOW as u16, false);
            }
        }
    }

    /// Drop every connection (the data call ended).
    pub fn reset(&mut self) {
        self.tcp.clear();
        self.udp.clear();
        self.out.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn tcp_pkt(src_port: u16, dst: Ipv4Addr, dport: u16, seq: u32, ack: u32, flags: u8, data: &[u8]) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&src_port.to_be_bytes());
        h.extend_from_slice(&dport.to_be_bytes());
        h.extend_from_slice(&seq.to_be_bytes());
        h.extend_from_slice(&ack.to_be_bytes());
        h.extend_from_slice(&[0x50, flags, 0x40, 0, 0, 0, 0, 0]);
        h.extend_from_slice(data);
        let c = csum(&h, pseudo(GUEST, dst, 6, h.len()));
        h[16..18].copy_from_slice(&c.to_be_bytes());
        let mut p = ipv4(GUEST, dst, 6, &h, 7);
        p[12..16].copy_from_slice(&GUEST.octets());
        p
    }

    fn wait_out(n: &mut Nat) -> Vec<u8> {
        for _ in 0..300 {
            n.poll();
            if let Some(p) = n.out.pop_front() {
                return p;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no packet");
    }

    #[test]
    fn checksums() {
        let p = ipv4(GATEWAY, GUEST, 17, &[1, 2, 3], 1);
        assert_eq!(csum(&p[..20], 0), 0);
    }

    #[test]
    fn tcp_through_gateway() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 5];
            s.read_exact(&mut b).unwrap();
            assert_eq!(&b, b"hello");
            s.write_all(b"world").unwrap();
        });
        let mut n = Nat::new();
        // the gateway address reaches the host's loopback
        n.input(&tcp_pkt(4000, GATEWAY, port, 100, 0, 0x02, &[]));
        let synack = wait_out(&mut n);
        assert_eq!(synack[20 + 13], 0x12);
        let isn = u32::from_be_bytes(synack[24..28].try_into().unwrap());
        n.input(&tcp_pkt(4000, GATEWAY, port, 101, isn + 1, 0x10, &[]));
        n.input(&tcp_pkt(4000, GATEWAY, port, 101, isn + 1, 0x18, b"hello"));
        let ack = wait_out(&mut n);
        assert_eq!(u32::from_be_bytes(ack[28..32].try_into().unwrap()), 106);
        let data = wait_out(&mut n);
        assert_eq!(&data[40..], b"world");
    }
}
