//! The Centro radio's USB side (Qualcomm MSM6500, 05C6:3197), on the host controller's port 1.
//! Palm's UsbRadioSerialBulverde driver opens two serial channels on it through the CDC class
//! driver: interface 0, the data port, and interface 1, diagnostics.
//!
//! The data port is a Hayes modem: AT commands until a dial (`ATD#777`, Sprint's packet data
//! number), then a PPP link served by `ppp`, whose IP goes out through the user-mode gateway.
//! The diag port takes what it is sent and answers nothing.

use crate::periph::ohci::{Setup, UsbDevice, Xfer};
use crate::ppp::Ppp;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const VID: u16 = 0x05c6;
const PID: u16 = 0x3197;

/// endpoints: per interface an interrupt IN (serial state), a bulk IN and a bulk OUT
const EP_DATA_IN: u8 = 2;
const EP_DATA_OUT: u8 = 2;
const EP_DIAG_IN: u8 = 4;
const EP_DIAG_OUT: u8 = 4;

fn device_descriptor() -> Vec<u8> {
    let mut d = vec![18, 1, 0x10, 0x01, 0, 0, 0, 64];
    d.extend_from_slice(&VID.to_le_bytes());
    d.extend_from_slice(&PID.to_le_bytes());
    d.extend_from_slice(&[0x00, 0x00, 1, 2, 0, 1]);
    d
}

fn config_descriptor() -> Vec<u8> {
    let mut d = vec![9, 2, 0, 0, 2, 1, 0, 0xc0, 0];
    for (i, base) in [(0u8, 1u8), (1, 3)] {
        d.extend_from_slice(&[9, 4, i, 0, 3, 0xff, 0xff, 0xff, 0]);
        d.extend_from_slice(&[7, 5, 0x80 | base, 3, 16, 0, 10]);
        d.extend_from_slice(&[7, 5, 0x80 | (base + 1), 2, 64, 0, 0]);
        d.extend_from_slice(&[7, 5, base + 1, 2, 64, 0, 0]);
    }
    let n = d.len() as u16;
    d[2..4].copy_from_slice(&n.to_le_bytes());
    d
}

fn string_descriptor(i: u8) -> Option<Vec<u8>> {
    let s = match i {
        0 => return Some(vec![4, 3, 0x09, 0x04]),
        1 => "Qualcomm, Incorporated",
        2 => "Qualcomm CDMA Technologies MSM",
        _ => return None,
    };
    let mut d = vec![0, 3];
    for c in s.encode_utf16() {
        d.extend_from_slice(&c.to_le_bytes());
    }
    d[0] = d.len() as u8;
    Some(d)
}

/// What the USB data port tells the radio's control side (HCI): whether a data call is up and
/// whether IP has moved since the last look.
#[derive(Default)]
pub struct DataLink {
    pub up: AtomicBool,
    pub traffic: AtomicBool,
}

pub struct RadioUsb {
    configured: bool,
    /// AT command line being typed
    line: Vec<u8>,
    echo: bool,
    /// modem output in command mode
    at_out: VecDeque<u8>,
    /// the PPP link while a data call is up
    ppp: Option<Ppp>,
    line_coding: [u8; 7],
    dtr: bool,
    /// whether the network allows a data call (registered, data service on)
    pub service: bool,
    /// the radio is powered: only then is it on the bus (a real MSM6500 connects its USB once
    /// it has booted, after the host turns it on, and the host's stack expects the connect then)
    pub power: Arc<AtomicBool>,
    pub link: Arc<DataLink>,
    /// IP packets seen so far in this call
    ip_seen: u64,
    log: bool,
}

impl Default for RadioUsb {
    fn default() -> Self {
        Self::new()
    }
}

impl RadioUsb {
    pub fn new() -> RadioUsb {
        RadioUsb {
            configured: false,
            line: Vec::new(),
            echo: true,
            at_out: VecDeque::new(),
            ppp: None,
            line_coding: [0x00, 0xc2, 0x01, 0x00, 0, 0, 8],
            dtr: false,
            service: true,
            power: Arc::new(AtomicBool::new(true)),
            link: Arc::new(DataLink::default()),
            ip_seen: 0,
            log: std::env::var("PALM_NET_LOG").is_ok(),
        }
    }

    pub fn online(&self) -> bool {
        self.ppp.is_some()
    }

    fn result(&mut self, s: &str) {
        self.at_out.extend(b"\r\n");
        self.at_out.extend(s.as_bytes());
        self.at_out.extend(b"\r\n");
    }

    fn command(&mut self, cmd: &str) {
        if self.log {
            // the command name only: a dial string is a number
            let name: String = cmd.chars().take_while(|c| c.is_ascii_alphabetic() || matches!(c, '+' | '$' | '&' | '=')).take(12).collect();
            eprintln!("radio: AT command {name}");
        }
        let u = cmd.to_ascii_uppercase();
        let Some(rest) = u.strip_prefix("AT") else {
            return;
        };
        if let Some(d) = rest.strip_prefix('D') {
            let _ = d;
            if self.service {
                self.result("CONNECT 3100000");
                self.ppp = Some(Ppp::new());
                self.ip_seen = 0;
                self.link.up.store(true, Ordering::Relaxed);
                if self.log {
                    eprintln!("radio: data call up");
                }
            } else {
                self.result("NO CARRIER");
            }
            return;
        }
        if rest.contains("E0") {
            self.echo = false;
        } else if rest.contains("E1") {
            self.echo = true;
        }
        if rest.starts_with('I') || rest.starts_with("+GMR") {
            self.result("MSM6500");
        }
        self.result("OK");
    }

    fn data_out(&mut self, data: &[u8]) {
        if let Some(p) = self.ppp.as_mut() {
            p.input(data);
            let ended = p.ended;
            self.note_traffic();
            if ended {
                if self.log {
                    eprintln!("radio: the phone ended PPP (LCP terminate)");
                }
                self.hang_up();
            }
            return;
        }
        for &b in data {
            if self.echo {
                self.at_out.push_back(b);
            }
            match b {
                b'\r' => {
                    let l = String::from_utf8_lossy(&std::mem::take(&mut self.line)).trim().to_string();
                    if !l.is_empty() {
                        self.command(&l);
                    }
                }
                b'\n' => {}
                8 => {
                    self.line.pop();
                }
                _ => {
                    if self.line.len() < 256 {
                        self.line.push(b);
                    }
                }
            }
        }
    }

    fn hang_up(&mut self) {
        if let Some(mut p) = self.ppp.take() {
            p.terminate();
            self.link.up.store(false, Ordering::Relaxed);
            if self.log {
                eprintln!("radio: data call down");
            }
            self.result("NO CARRIER");
        }
    }

    fn data_in(&mut self, max: usize) -> Xfer {
        // modem text first (the CONNECT before PPP starts, NO CARRIER after it ends)
        if !self.at_out.is_empty() {
            let n = max.min(self.at_out.len());
            return Xfer::Ok(self.at_out.drain(..n).collect());
        }
        if let Some(p) = self.ppp.as_mut() {
            p.poll();
            if p.out.is_empty() {
                self.note_traffic();
                return Xfer::Nak;
            }
            let n = max.min(p.out.len());
            let d: Vec<u8> = p.out.drain(..n).collect();
            self.note_traffic();
            return Xfer::Ok(d);
        }
        Xfer::Nak
    }

    /// Tell the control side when IP moved (not PPP's own LCP/IPCP chatter).
    fn note_traffic(&mut self) {
        if let Some(p) = self.ppp.as_ref() {
            if p.ip_packets != self.ip_seen {
                self.ip_seen = p.ip_packets;
                self.link.traffic.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl UsbDevice for RadioUsb {
    fn control(&mut self, s: Setup, data: &[u8]) -> Option<Vec<u8>> {
        match (s.request_type, s.request) {
            (0x80, 6) => match (s.value >> 8) as u8 {
                1 => Some(device_descriptor()),
                2 => Some(config_descriptor()),
                3 => string_descriptor(s.value as u8),
                _ => None,
            },
            (0x80, 0) | (0x81, 0) | (0x82, 0) => Some(vec![if s.request_type == 0x80 { 1 } else { 0 }, 0]),
            (0x80, 8) => Some(vec![self.configured as u8]),
            (0x00, 9) => {
                self.configured = s.value != 0;
                Some(Vec::new())
            }
            (0x81, 10) => Some(vec![0]),
            (0x01, 11) | (0x00, 1) | (0x02, 1) | (0x00, 3) | (0x02, 3) => Some(Vec::new()),
            // CDC class requests to an interface
            (0x21, 0x20) => {
                if data.len() >= 7 {
                    self.line_coding.copy_from_slice(&data[..7]);
                }
                Some(Vec::new())
            }
            (0xa1, 0x21) => Some(self.line_coding.to_vec()),
            (0x21, 0x22) => {
                if s.index == 0 {
                    let dtr = s.value & 1 != 0;
                    if self.dtr && !dtr {
                        if self.log && self.ppp.is_some() {
                            eprintln!("radio: the phone dropped DTR");
                        }
                        self.hang_up();
                    }
                    self.dtr = dtr;
                }
                Some(Vec::new())
            }
            (t, _) if t & 0x60 != 0 => Some(Vec::new()),
            _ => None,
        }
    }

    fn input(&mut self, ep: u8, max: usize) -> Xfer {
        match ep {
            EP_DATA_IN => self.data_in(max),
            EP_DIAG_IN => Xfer::Nak,
            _ => Xfer::Nak, // serial state: nothing to report
        }
    }

    fn output(&mut self, ep: u8, data: &[u8]) -> Xfer {
        match ep {
            EP_DATA_OUT => self.data_out(data),
            EP_DIAG_OUT => {}
            _ => return Xfer::Stall,
        }
        Xfer::Ok(Vec::new())
    }

    fn attached(&self) -> bool {
        self.power.load(Ordering::Relaxed)
    }

    fn wants_wakeup(&mut self) -> bool {
        if !self.at_out.is_empty() {
            return true;
        }
        match self.ppp.as_mut() {
            Some(p) => {
                p.poll();
                !p.out.is_empty()
            }
            None => false,
        }
    }

    fn reset(&mut self) {
        // a USB reset (the host waking from sleep re-enumerates the radio) leaves the radio's
        // call alone: only a DTR drop or PPP's own terminate ends it
        self.configured = false;
        self.line.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors() {
        let c = config_descriptor();
        assert_eq!(u16::from_le_bytes([c[2], c[3]]) as usize, c.len());
        assert_eq!(c.len(), 9 + 2 * (9 + 3 * 7));
        assert_eq!(&device_descriptor()[8..12], &[0xc6, 0x05, 0x97, 0x31]);
    }

    #[test]
    fn dials_into_ppp() {
        let mut r = RadioUsb::new();
        r.output(EP_DATA_OUT, b"ATE0\r");
        r.output(EP_DATA_OUT, b"ATD#777\r");
        let Xfer::Ok(o) = r.input(EP_DATA_IN, 512) else { panic!() };
        let s = String::from_utf8_lossy(&o);
        assert!(s.contains("OK") && s.contains("CONNECT"));
        assert!(r.online());
    }
}
