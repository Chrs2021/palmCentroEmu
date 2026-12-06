//! The network side of a PPP link (RFC 1661/1662/1332), as the radio's packet data service runs
//! it after `ATD#777`: async HDLC framing, LCP, PAP or CHAP accepted as sent, IPCP giving the
//! phone its address and DNS servers, and IPv4 handed to the user-mode gateway (`nat`).

use crate::nat::{Nat, DNS, GATEWAY, GUEST};
use std::collections::VecDeque;

const FCS_INIT: u16 = 0xffff;
const FCS_GOOD: u16 = 0xf0b8;

fn fcs16(mut fcs: u16, data: &[u8]) -> u16 {
    for &b in data {
        fcs ^= b as u16;
        for _ in 0..8 {
            fcs = if fcs & 1 != 0 { (fcs >> 1) ^ 0x8408 } else { fcs >> 1 };
        }
    }
    fcs
}

const LCP: u16 = 0xc021;
const PAP: u16 = 0xc023;
const CHAP: u16 = 0xc223;
const IPCP: u16 = 0x8021;
const IP: u16 = 0x0021;

pub struct Ppp {
    /// framed bytes for the guest
    pub out: VecDeque<u8>,
    rx: Vec<u8>,
    esc: bool,
    in_frame: bool,
    id: u8,
    lcp_open: bool,
    lcp_acked: bool,
    ipcp_acked: bool,
    pub up: bool,
    /// IP packets carried either way (the radio's dormancy timer watches this)
    pub ip_packets: u64,
    /// the link was torn down (LCP Terminate-Request)
    pub ended: bool,
    pub nat: Nat,
    log: bool,
}

impl Default for Ppp {
    fn default() -> Self {
        Self::new()
    }
}

impl Ppp {
    pub fn new() -> Ppp {
        Ppp {
            out: VecDeque::new(),
            rx: Vec::new(),
            esc: false,
            in_frame: false,
            id: 1,
            lcp_open: false,
            lcp_acked: false,
            ipcp_acked: false,
            up: false,
            ip_packets: 0,
            ended: false,
            nat: Nat::new(),
            log: std::env::var("PALM_NET_LOG").is_ok(),
        }
    }

    /// Bytes from the guest (the data port in online mode).
    pub fn input(&mut self, data: &[u8]) {
        for &b in data {
            match b {
                0x7e => {
                    if self.in_frame && self.rx.len() >= 4 {
                        let f = std::mem::take(&mut self.rx);
                        self.frame_in(&f);
                    }
                    self.rx.clear();
                    self.in_frame = true;
                    self.esc = false;
                }
                0x7d => self.esc = true,
                _ => {
                    if self.in_frame {
                        self.rx.push(if self.esc { b ^ 0x20 } else { b });
                        self.esc = false;
                        if self.rx.len() > 4096 {
                            self.rx.clear();
                            self.in_frame = false;
                        }
                    }
                }
            }
        }
    }

    fn frame_in(&mut self, f: &[u8]) {
        if fcs16(FCS_INIT, f) != FCS_GOOD {
            return;
        }
        let mut p = &f[..f.len() - 2];
        if p.len() >= 2 && p[0] == 0xff && p[1] == 0x03 {
            p = &p[2..];
        }
        let (proto, info) = if !p.is_empty() && p[0] & 1 == 1 {
            (p[0] as u16, &p[1..])
        } else if p.len() >= 2 {
            (u16::from_be_bytes([p[0], p[1]]), &p[2..])
        } else {
            return;
        };
        match proto {
            LCP => self.lcp(info),
            PAP => {
                // Authenticate-Request: ack with an empty message
                if info.first() == Some(&1) && info.len() >= 2 {
                    self.send(PAP, &[2, info[1], 0, 5, 0]);
                }
            }
            CHAP => {}
            IPCP => self.ipcp(info),
            IP => {
                if self.up {
                    self.ip_packets += 1;
                    self.nat.input(info);
                }
            }
            _ => {
                // Protocol-Reject
                if self.log {
                    eprintln!("ppp: rejecting protocol {proto:#06x}");
                }
                if self.lcp_open {
                    let mut d = vec![8, self.next_id(), 0, 0];
                    d.extend_from_slice(&proto.to_be_bytes());
                    d.extend_from_slice(&info[..info.len().min(64)]);
                    let n = d.len() as u16;
                    d[2..4].copy_from_slice(&n.to_be_bytes());
                    self.send(LCP, &d);
                }
            }
        }
    }

    fn next_id(&mut self) -> u8 {
        self.id = self.id.wrapping_add(1);
        self.id
    }

    /// Send a frame; LCP always with every control byte escaped, the rest with ACCM 0 once LCP is up.
    fn send(&mut self, proto: u16, info: &[u8]) {
        let mut f = vec![0xff, 0x03];
        f.extend_from_slice(&proto.to_be_bytes());
        f.extend_from_slice(info);
        let fcs = !fcs16(FCS_INIT, &f);
        f.extend_from_slice(&fcs.to_le_bytes());
        let all = proto == LCP || !self.lcp_open;
        self.out.push_back(0x7e);
        for b in f {
            if b == 0x7e || b == 0x7d || (all && b < 0x20) {
                self.out.push_back(0x7d);
                self.out.push_back(b ^ 0x20);
            } else {
                self.out.push_back(b);
            }
        }
        self.out.push_back(0x7e);
    }

    fn packet(code: u8, id: u8, data: &[u8]) -> Vec<u8> {
        let mut d = vec![code, id, 0, 0];
        d.extend_from_slice(data);
        let n = d.len() as u16;
        d[2..4].copy_from_slice(&n.to_be_bytes());
        d
    }

    /// Our LCP Configure-Request: no options beyond the defaults (no authentication asked).
    fn lcp_request(&mut self) {
        let id = self.next_id();
        let p = Self::packet(1, id, &[2, 6, 0, 0, 0, 0]);
        self.send(LCP, &p);
    }

    fn lcp(&mut self, info: &[u8]) {
        if info.len() < 4 {
            return;
        }
        let (code, id) = (info[0], info[1]);
        let len = (u16::from_be_bytes([info[2], info[3]]) as usize).clamp(4, info.len());
        let data = &info[4..len];
        match code {
            1 => {
                // Configure-Request: accept everything but authentication protocols other than
                // PAP/CHAP (and those we accept too)
                let mut rej = Vec::new();
                let mut i = 0;
                while i + 1 < data.len() {
                    let (t, l) = (data[i], (data[i + 1] as usize).max(2));
                    if ![1, 2, 3, 5, 7, 8].contains(&t) {
                        rej.extend_from_slice(&data[i..(i + l).min(data.len())]);
                    }
                    i += l;
                }
                if !rej.is_empty() {
                    let p = Self::packet(4, id, &rej);
                    self.send(LCP, &p);
                } else {
                    let p = Self::packet(2, id, data);
                    self.send(LCP, &p);
                    self.lcp_acked = true;
                    if !self.lcp_open {
                        self.lcp_request();
                    }
                }
            }
            2 => {
                self.lcp_open = true;
                if self.log {
                    eprintln!("ppp: LCP open");
                }
            }
            3 | 4 => {
                // Nak or Reject of our request: send a bare one
                let id = self.next_id();
                let p = Self::packet(1, id, &[]);
                self.send(LCP, &p);
            }
            5 => {
                let p = Self::packet(6, id, &[]);
                self.send(LCP, &p);
                self.lcp_open = false;
                self.up = false;
                self.ended = true;
                self.nat.reset();
                if self.log {
                    eprintln!("ppp: terminated by the phone");
                }
            }
            9 => {
                // Echo-Request
                let mut d = vec![0, 0, 0, 0];
                d.extend_from_slice(data.get(4..).unwrap_or(&[]));
                let p = Self::packet(10, id, &d);
                self.send(LCP, &p);
            }
            _ => {}
        }
    }

    fn ipcp(&mut self, info: &[u8]) {
        if info.len() < 4 {
            return;
        }
        let (code, id) = (info[0], info[1]);
        let len = (u16::from_be_bytes([info[2], info[3]]) as usize).clamp(4, info.len());
        let data = &info[4..len];
        match code {
            1 => {
                let mut rej = Vec::new();
                let mut nak = Vec::new();
                let mut i = 0;
                while i + 1 < data.len() {
                    let (t, l) = (data[i], (data[i + 1] as usize).max(2));
                    let opt = &data[i..(i + l).min(data.len())];
                    let want = |a: std::net::Ipv4Addr| {
                        let mut o = vec![t, 6];
                        o.extend_from_slice(&a.octets());
                        o
                    };
                    match t {
                        3 if opt.len() == 6 && opt[2..6] != GUEST.octets() => nak.extend(want(GUEST)),
                        129 | 131 if opt.len() == 6 && opt[2..6] != DNS.octets() => nak.extend(want(DNS)),
                        3 | 129 | 131 => {}
                        _ => rej.extend_from_slice(opt),
                    }
                    i += l;
                }
                if !rej.is_empty() {
                    let p = Self::packet(4, id, &rej);
                    self.send(IPCP, &p);
                } else if !nak.is_empty() {
                    let p = Self::packet(3, id, &nak);
                    self.send(IPCP, &p);
                } else {
                    let p = Self::packet(2, id, data);
                    self.send(IPCP, &p);
                    if !self.ipcp_acked {
                        self.ipcp_acked = true;
                        let mut o = vec![3, 6];
                        o.extend_from_slice(&GATEWAY.octets());
                        let id = self.next_id();
                        let p = Self::packet(1, id, &o);
                        self.send(IPCP, &p);
                    }
                }
            }
            2 => {
                self.up = true;
                if self.log {
                    eprintln!("ppp: IPCP open, phone at {GUEST}");
                }
            }
            3 | 4 => {
                let id = self.next_id();
                let mut o = vec![3, 6];
                o.extend_from_slice(&GATEWAY.octets());
                let p = Self::packet(1, id, &o);
                self.send(IPCP, &p);
            }
            _ => {}
        }
    }

    /// Carry gateway traffic to the guest.
    pub fn poll(&mut self) {
        if !self.up {
            return;
        }
        self.nat.poll();
        // keep a little headroom: send only while the guest drains the link
        while self.out.len() < 16 * 1024 {
            let Some(p) = self.nat.out.pop_front() else { break };
            self.ip_packets += 1;
            self.send(IP, &p);
        }
    }

    /// Bring the link down from our side (the call was hung up).
    pub fn terminate(&mut self) {
        if self.lcp_open {
            let id = self.next_id();
            let p = Self::packet(5, id, &[]);
            self.send(LCP, &p);
        }
        self.lcp_open = false;
        self.up = false;
        self.nat.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(proto: u16, info: &[u8]) -> Vec<u8> {
        let mut f = vec![0xff, 0x03];
        f.extend_from_slice(&proto.to_be_bytes());
        f.extend_from_slice(info);
        let fcs = !fcs16(FCS_INIT, &f);
        f.extend_from_slice(&fcs.to_le_bytes());
        let mut o = vec![0x7e];
        for b in f {
            if b < 0x20 || b == 0x7e || b == 0x7d {
                o.push(0x7d);
                o.push(b ^ 0x20);
            } else {
                o.push(b);
            }
        }
        o.push(0x7e);
        o
    }

    fn frames(p: &mut Ppp) -> Vec<(u16, Vec<u8>)> {
        let mut r = Vec::new();
        let bytes: Vec<u8> = p.out.drain(..).collect();
        let mut cur = Vec::new();
        let mut esc = false;
        for b in bytes {
            match b {
                0x7e => {
                    if cur.len() >= 4 {
                        assert_eq!(fcs16(FCS_INIT, &cur), FCS_GOOD);
                        r.push((u16::from_be_bytes([cur[2], cur[3]]), cur[4..cur.len() - 2].to_vec()));
                    }
                    cur.clear();
                }
                0x7d => esc = true,
                _ => {
                    cur.push(if esc { b ^ 0x20 } else { b });
                    esc = false;
                }
            }
        }
        r
    }

    #[test]
    fn negotiates_to_ip() {
        let mut p = Ppp::new();
        // LCP request with ACCM and magic number
        p.input(&frame(LCP, &[1, 1, 0, 14, 2, 6, 0, 0, 0, 0, 5, 6, 1, 2, 3, 4]));
        let f = frames(&mut p);
        assert_eq!(f[0].0, LCP);
        assert_eq!(f[0].1[0], 2); // ack
        assert_eq!(f[1].1[0], 1); // our request
        let our = f[1].1.clone();
        let mut ack = our.clone();
        ack[0] = 2;
        p.input(&frame(LCP, &ack));
        // IPCP asks for 0.0.0.0 and DNS 0.0.0.0: Nak with the assignments
        p.input(&frame(IPCP, &[1, 2, 0, 16, 3, 6, 0, 0, 0, 0, 129, 6, 0, 0, 0, 0]));
        let f = frames(&mut p);
        assert_eq!(f[0].0, IPCP);
        assert_eq!(f[0].1[0], 3);
        assert_eq!(&f[0].1[6..10], &GUEST.octets());
        let mut req = vec![1, 3, 0, 16, 3, 6];
        req.extend_from_slice(&GUEST.octets());
        req.extend_from_slice(&[129, 6]);
        req.extend_from_slice(&DNS.octets());
        p.input(&frame(IPCP, &req));
        let f = frames(&mut p);
        assert_eq!(f[0].1[0], 2);
        let mut ack = f[1].1.clone();
        ack[0] = 2;
        p.input(&frame(IPCP, &ack));
        assert!(p.up);
    }
}
