//! The cellular modem behind the guest's phone library: an AT command responder (call
//! control, registration and signal, SMS in PDU and text modes, USSD, DTMF), and a host side
//! that speaks the same lines as the radio control socket of a Windows Mobile emulator of ours,
//! so a bridge written for that can drive it unchanged.
//!
//! What the Treo 755p's phone library actually sends its CDMA radio is not known yet (see the
//! README): this is the standard 3GPP 27.007/27.005 command set with the common CDMA queries
//! (+CAD, +CSS), and every command it does not know is reported to the host as an `unknown`
//! event, so the first boot of a real ROM shows what to add. Identities (ESN/MEID, MIN, MDN)
//! are placeholders until the host sets them; never real ones by default.
//!
//! Host lines (`host_command`):
//!   SET key=value...    reg, rssi, ber, operator, number, imei, imsi, voice (0/1)
//!   CALL number=N       the far end rings the guest
//!   ANSWER              the far end picks up the guest's call
//!   HANGUP              the far end hangs up
//!   SMS pdu=HEX         a text received, as an SMS-DELIVER with the SMSC address first
//!   SMS sender=N&text=T a text received, in plain text (GSM 7-bit is made for PDU mode)
//!   USSD text=T         the network's answer to the waiting code
//!   GET                 the state, as one line
//! Events (`take_events`): call ..., sms-submit ref= pdu=, sms-submit-text ref= to= text=,
//! dtmf digit=, mute on=, ussd code=, unknown cmd=

use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq)]
struct Call {
    id: u32,
    out: bool,
    number: String,
    /// 27.007 +CLCC stat: 0 active, 2 dialing, 3 alerting, 4 incoming
    stat: u8,
}

pub struct Modem {
    line: Vec<u8>,
    out: Vec<u8>,
    events: VecDeque<String>,
    echo: bool,
    verbose: bool,
    quiet: bool,
    cmee: u8,
    clip: bool,
    crc: bool,
    creg_n: u8,
    cmgf: u8,
    cnmi: String,
    cscs: String,
    // host-set state
    pub reg: u8,
    pub rssi: u8,
    pub ber: u8,
    pub operator: String,
    pub number: String,
    pub imei: String,
    pub imsi: String,
    pub voice: bool,
    calls: Vec<Call>,
    next_id: u32,
    ring_ms: u32,
    /// SMS being composed after AT+CMGS: Some((pdu_len or 0, text-mode destination))
    composing: Option<(usize, Option<String>)>,
    sms_ref: u8,
    ussd_waiting: bool,
    pub muted: bool,
}

impl Default for Modem {
    fn default() -> Self {
        Self::new()
    }
}

/// `k=v` pairs separated by '&' or spaces; a space-separated piece without '=' belongs to the
/// value before it, so `text=Balance 0` keeps its space.
fn kv(args: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for part in args.split('&') {
        for (i, tok) in part.split(' ').enumerate() {
            match tok.split_once('=') {
                Some((k, v)) if !k.is_empty() && !k.contains(' ') => out.push((k.trim().to_ascii_lowercase(), v.to_string())),
                _ => {
                    if let Some(last) = out.last_mut() {
                        if i > 0 {
                            last.1.push(' ');
                        }
                        last.1.push_str(tok);
                    }
                }
            }
        }
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// A GSM 7-bit SMS-DELIVER PDU (with an empty SMSC) for `text` from `sender`; characters
/// outside the basic alphabet's ASCII overlap become '?'.
pub fn sms_deliver_pdu(sender: &str, text: &str, ts: [u8; 7]) -> String {
    let mut p = vec![0x00u8, 0x04];
    let intl = sender.starts_with('+');
    let digits: Vec<u8> = sender.bytes().filter(|c| c.is_ascii_digit()).map(|c| c - b'0').collect();
    p.push(digits.len() as u8);
    p.push(if intl { 0x91 } else { 0x81 });
    for pair in digits.chunks(2) {
        p.push(pair[0] | (pair.get(1).copied().unwrap_or(0xF) << 4));
    }
    p.push(0x00); // PID
    p.push(0x00); // DCS: GSM 7-bit
    for t in ts {
        p.push((t % 10) << 4 | (t / 10));
    }
    let septets: Vec<u8> = text.chars().map(|c| if c.is_ascii() && c != '@' && c != '$' && c != '_' { c as u8 } else { b'?' }).collect();
    p.push(septets.len() as u8);
    let (mut acc, mut bits) = (0u32, 0);
    for s in septets {
        acc |= (s as u32 & 0x7f) << bits;
        bits += 7;
        while bits >= 8 {
            p.push(acc as u8);
            acc >>= 8;
            bits -= 8;
        }
    }
    if bits > 0 {
        p.push(acc as u8);
    }
    hex(&p)
}

impl Modem {
    pub fn new() -> Modem {
        Modem {
            line: Vec::new(),
            out: Vec::new(),
            events: VecDeque::new(),
            echo: true,
            verbose: true,
            quiet: false,
            cmee: 0,
            clip: false,
            crc: false,
            creg_n: 0,
            cmgf: 0,
            cnmi: "0,0,0,0,0".into(),
            cscs: "IRA".into(),
            reg: 1,
            rssi: 20,
            ber: 99,
            operator: "Network".into(),
            number: String::new(),
            imei: "00000000000000".into(),
            imsi: "000000000000000".into(),
            voice: true,
            calls: Vec::new(),
            next_id: 1,
            ring_ms: 0,
            composing: None,
            sms_ref: 0,
            ussd_waiting: false,
            muted: false,
        }
    }

    /// Bytes for the guest (drained).
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    /// What the guest did, for a bridge (drained).
    pub fn take_events(&mut self) -> Vec<String> {
        self.events.drain(..).collect()
    }

    fn send(&mut self, s: &str) {
        self.out.extend_from_slice(s.as_bytes());
    }

    fn urc(&mut self, s: &str) {
        self.send(&format!("\r\n{s}\r\n"));
    }

    fn result(&mut self, ok: bool) {
        if self.quiet {
            return;
        }
        if self.verbose {
            self.urc(if ok { "OK" } else { "ERROR" });
        } else {
            self.send(if ok { "0\r" } else { "4\r" });
        }
    }

    fn cme(&mut self, code: u32) {
        match self.cmee {
            0 => self.result(false),
            1 => self.urc(&format!("+CME ERROR: {code}")),
            _ => self.urc(&format!("+CME ERROR: {}", if code == 4 { "operation not supported" } else { "unknown" })),
        }
    }

    fn call_event(&mut self, c: &Call, status: u8, cause: &str) {
        self.events.push_back(format!("call id={} status={} cause={} dir={} number={}", c.id, status, cause, if c.out { "out" } else { "in" }, c.number));
    }

    /// Advance the modem's clock: an incoming call rings every three seconds.
    pub fn tick_ms(&mut self, ms: u32) {
        if let Some(c) = self.calls.iter().find(|c| c.stat == 4).cloned() {
            self.ring_ms += ms;
            if self.ring_ms >= 3000 {
                self.ring_ms = 0;
                self.ring(&c);
            }
        }
    }

    fn ring(&mut self, c: &Call) {
        if self.crc {
            self.urc("+CRING: VOICE");
        } else {
            self.urc("RING");
        }
        if self.clip {
            let t = if c.number.starts_with('+') { 145 } else { 129 };
            self.urc(&format!("+CLIP: \"{}\",{}", c.number, t));
        }
    }

    /// Bytes from the guest.
    pub fn input(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if let Some((len, dest)) = self.composing.clone() {
                match b {
                    0x1A => {
                        let body = String::from_utf8_lossy(&self.line).trim().to_string();
                        self.line.clear();
                        self.composing = None;
                        self.sms_ref = self.sms_ref.wrapping_add(1);
                        let r = self.sms_ref;
                        match dest {
                            None => {
                                let _ = len;
                                self.events.push_back(format!("sms-submit ref={r} pdu={body}"));
                            }
                            Some(to) => self.events.push_back(format!("sms-submit-text ref={r} to={to} text={body}")),
                        }
                        self.urc(&format!("+CMGS: {r}"));
                        self.result(true);
                    }
                    0x1B => {
                        self.line.clear();
                        self.composing = None;
                        self.result(true);
                    }
                    _ => {
                        if self.echo {
                            self.out.push(b);
                        }
                        self.line.push(b);
                    }
                }
                continue;
            }
            match b {
                b'\r' => {
                    if self.echo {
                        self.out.push(b'\r');
                    }
                    let l = String::from_utf8_lossy(&self.line).to_string();
                    self.line.clear();
                    self.command_line(l.trim());
                }
                b'\n' => {}
                0x08 | 0x7f => {
                    self.line.pop();
                }
                _ => {
                    if self.echo {
                        self.out.push(b);
                    }
                    if self.line.len() < 4096 {
                        self.line.push(b);
                    }
                }
            }
        }
    }

    fn command_line(&mut self, l: &str) {
        if l.is_empty() {
            return;
        }
        let up = l.to_ascii_uppercase();
        if !up.starts_with("AT") {
            return;
        }
        let rest = &l[2..];
        // ATD: the whole rest of the line is the dial string
        if rest.to_ascii_uppercase().starts_with('D') {
            self.dial(&rest[1..]);
            return;
        }
        let mut s = rest;
        let mut ok = true;
        while !s.is_empty() && ok {
            let c = s.as_bytes()[0];
            if c == b'+' || c == b'$' || c == b'^' || c == b'*' || c == b'%' {
                let end = s.find(';').unwrap_or(s.len());
                let (cmd, tail) = s.split_at(end);
                match self.extended(cmd) {
                    Some(true) => {}
                    Some(false) => return,
                    None => ok = false,
                }
                s = tail.trim_start_matches(';');
            } else {
                let (n, consumed) = self.basic(s);
                ok = n;
                s = &s[consumed..];
                s = s.trim_start_matches(';');
            }
        }
        self.result(ok);
    }

    /// One basic (V.250) command; returns (ok, bytes consumed).
    fn basic(&mut self, s: &str) -> (bool, usize) {
        let b = s.as_bytes();
        let c = b[0].to_ascii_uppercase();
        let mut i = 1;
        if c == b'&' {
            if b.len() < 2 {
                return (false, 1);
            }
            i = 2;
        }
        let num_start = i;
        if c == b'S' {
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'=' || b[i] == b'?') {
                i += 1;
            }
            if s[num_start..i].ends_with('?') {
                self.urc("000");
            }
            return (true, i);
        }
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let n: u32 = s[num_start..i].parse().unwrap_or(0);
        let ok = match c {
            b'E' => {
                self.echo = n != 0;
                true
            }
            b'V' => {
                self.verbose = n != 0;
                true
            }
            b'Q' => {
                self.quiet = n != 0;
                true
            }
            b'Z' => {
                self.echo = true;
                self.verbose = true;
                true
            }
            b'A' => {
                self.answer();
                true
            }
            b'H' => {
                self.hangup_all("local");
                true
            }
            b'I' => {
                self.urc("QUALCOMM INCORPORATED");
                true
            }
            b'X' | b'L' | b'M' | b'&' | b'O' => true,
            _ => {
                self.events.push_back(format!("unknown cmd=AT{}", &s[..i]));
                false
            }
        };
        (ok, i)
    }

    /// One extended command: Some(true) ok/handled, Some(false) a result was already sent,
    /// None not supported.
    fn extended(&mut self, cmd: &str) -> Option<bool> {
        let up = cmd.to_ascii_uppercase();
        let (name, arg) = match up.find(['=', '?']) {
            Some(p) => (&up[..p], &cmd[p..]),
            None => (up.as_str(), ""),
        };
        let query = arg == "?";
        let test = arg == "=?";
        let val = arg.strip_prefix('=').unwrap_or("");
        let num = |v: &str| v.split(',').next().and_then(|x| x.trim().parse::<u32>().ok());
        match name {
            "+CGMI" | "+GMI" => self.urc("QUALCOMM INCORPORATED"),
            "+CGMM" | "+GMM" => self.urc("palm-emu CDMA radio"),
            "+CGMR" | "+GMR" => self.urc("palm-emu 1"),
            "+CGSN" | "+GSN" => {
                let s = self.imei.clone();
                self.urc(&s)
            }
            "+CIMI" => {
                let s = self.imsi.clone();
                self.urc(&s)
            }
            "+CNUM" => {
                if !self.number.is_empty() {
                    let s = format!("+CNUM: ,\"{}\",{}", self.number, if self.number.starts_with('+') { 145 } else { 129 });
                    self.urc(&s);
                }
            }
            "+CMEE" => {
                if query {
                    let s = format!("+CMEE: {}", self.cmee);
                    self.urc(&s);
                } else if !test {
                    self.cmee = num(val).unwrap_or(0) as u8;
                }
            }
            "+CFUN" => {
                if query {
                    self.urc("+CFUN: 1");
                }
            }
            "+CPIN" => {
                if query {
                    self.urc("+CPIN: READY");
                }
            }
            "+CSQ" => {
                if !test {
                    let s = format!("+CSQ: {},{}", self.rssi, self.ber);
                    self.urc(&s);
                }
            }
            "+CREG" => {
                if query {
                    let s = format!("+CREG: {},{}", self.creg_n, self.reg);
                    self.urc(&s);
                } else if !test {
                    self.creg_n = num(val).unwrap_or(0) as u8;
                }
            }
            "+COPS" => {
                if query {
                    let s = if self.reg == 1 || self.reg == 5 { format!("+COPS: 0,0,\"{}\"", self.operator) } else { "+COPS: 0".into() };
                    self.urc(&s);
                }
            }
            "+CAD" => {
                if query {
                    let s = format!("+CAD: {}", if self.reg == 1 || self.reg == 5 { 1 } else { 0 });
                    self.urc(&s);
                }
            }
            "+CSS" => {
                if query {
                    self.urc("+CSS: 0,Z,0");
                }
            }
            "+CLIP" => {
                if query {
                    let s = format!("+CLIP: {},1", self.clip as u8);
                    self.urc(&s);
                } else if !test {
                    self.clip = num(val) == Some(1);
                }
            }
            "+CRC" => {
                if !query && !test {
                    self.crc = num(val) == Some(1);
                }
            }
            "+CHUP" => self.hangup_all("local"),
            "+CLCC" => {
                for c in self.calls.clone() {
                    let s = format!("+CLCC: {},{},{},0,0,\"{}\",{}", c.id, if c.out { 0 } else { 1 }, c.stat, c.number, if c.number.starts_with('+') { 145 } else { 129 });
                    self.urc(&s);
                }
            }
            "+VTS" => {
                let d = val.trim_matches('"').chars().next().unwrap_or('?');
                self.events.push_back(format!("dtmf digit={d}"));
            }
            "+CMUT" => {
                if query {
                    let s = format!("+CMUT: {}", self.muted as u8);
                    self.urc(&s);
                } else if !test {
                    self.muted = num(val) == Some(1);
                    let m = self.muted as u8;
                    self.events.push_back(format!("mute on={m}"));
                }
            }
            "+CUSD" => {
                if query {
                    self.urc("+CUSD: 1");
                } else if !test {
                    let code = val.split(',').nth(1).unwrap_or("").trim().trim_matches('"').to_string();
                    if !code.is_empty() {
                        self.ussd_waiting = true;
                        self.events.push_back(format!("ussd code={code}"));
                    }
                }
            }
            "+CMGF" => {
                if query {
                    let s = format!("+CMGF: {}", self.cmgf);
                    self.urc(&s);
                } else if !test {
                    self.cmgf = num(val).unwrap_or(0) as u8;
                }
            }
            "+CSCS" => {
                if query {
                    let s = format!("+CSCS: \"{}\"", self.cscs);
                    self.urc(&s);
                } else if !test {
                    self.cscs = val.trim_matches('"').to_string();
                }
            }
            "+CNMI" => {
                if query {
                    let s = format!("+CNMI: {}", self.cnmi);
                    self.urc(&s);
                } else if !test {
                    self.cnmi = val.to_string();
                }
            }
            "+CSMS" => {
                if query {
                    self.urc("+CSMS: 0,1,1,1");
                }
            }
            "+CPMS" => {
                if query {
                    self.urc("+CPMS: \"ME\",0,0,\"ME\",0,0,\"ME\",0,0");
                }
            }
            "+CSCA" => {
                if query {
                    self.urc("+CSCA: \"\",129");
                }
            }
            "+CMGS" => {
                if test {
                    return Some(true);
                }
                if self.cmgf == 1 {
                    let to = val.split(',').next().unwrap_or("").trim().trim_matches('"').to_string();
                    self.composing = Some((0, Some(to)));
                } else {
                    self.composing = Some((num(val).unwrap_or(0) as usize, None));
                }
                self.send("\r\n> ");
                return Some(false);
            }
            "+CMGL" | "+CMGD" => {}
            _ => {
                self.events.push_back(format!("unknown cmd=AT{cmd}"));
                self.cme(4);
                return Some(false);
            }
        }
        Some(true)
    }

    fn dial(&mut self, s: &str) {
        let s = s.trim();
        let voice = s.ends_with(';');
        let number: String = s.chars().filter(|c| c.is_ascii_digit() || matches!(c, '+' | '*' | '#')).collect();
        if !voice {
            // a data call: not emulated yet
            self.events.push_back(format!("unknown cmd=ATD{s}"));
            self.urc("NO CARRIER");
            return;
        }
        if !self.voice || !(self.reg == 1 || self.reg == 5) || number.is_empty() {
            self.urc("NO CARRIER");
            return;
        }
        let c = Call { id: self.next_id, out: true, number, stat: 2 };
        self.next_id += 1;
        self.call_event(&c, 1, "0");
        self.calls.push(c);
        self.result(true);
    }

    fn answer(&mut self) {
        if let Some(i) = self.calls.iter().position(|c| c.stat == 4) {
            self.calls[i].stat = 0;
            let c = self.calls[i].clone();
            self.call_event(&c, 3, "0");
        }
    }

    fn hangup_all(&mut self, cause: &str) {
        for c in std::mem::take(&mut self.calls) {
            self.call_event(&c, 0, cause);
        }
    }

    /// A line from the host (a bridge or a test); returns the reply line.
    pub fn host_command(&mut self, line: &str) -> String {
        let line = line.trim();
        let (cmd, args) = line.split_once(' ').unwrap_or((line, ""));
        match cmd.to_ascii_uppercase().as_str() {
            "SET" => {
                for (k, v) in kv(args) {
                    match k.as_str() {
                        "reg" => {
                            self.reg = v.parse().unwrap_or(self.reg);
                            if self.creg_n > 0 {
                                let s = format!("+CREG: {}", self.reg);
                                self.urc(&s);
                            }
                        }
                        "rssi" => self.rssi = v.parse().unwrap_or(self.rssi),
                        "ber" => self.ber = v.parse().unwrap_or(self.ber),
                        "operator" => self.operator = v,
                        "number" => self.number = v,
                        "imei" => self.imei = v,
                        "imsi" => self.imsi = v,
                        "voice" => self.voice = v == "1",
                        _ => return format!("ERR unknown key {k}"),
                    }
                }
                "OK".into()
            }
            "CALL" => {
                let number = kv(args).into_iter().find(|(k, _)| k == "number").map(|(_, v)| v).unwrap_or_default();
                let c = Call { id: self.next_id, out: false, number, stat: 4 };
                self.next_id += 1;
                self.call_event(&c, 6, "0");
                self.ring_ms = 0;
                self.ring(&c);
                self.calls.push(c);
                "OK".into()
            }
            "ANSWER" => {
                if let Some(i) = self.calls.iter().position(|c| c.out && c.stat != 0) {
                    self.calls[i].stat = 0;
                    let c = self.calls[i].clone();
                    self.call_event(&c, 3, "0");
                    "OK".into()
                } else {
                    "ERR no call".into()
                }
            }
            "HANGUP" => {
                if self.calls.is_empty() {
                    return "ERR no call".into();
                }
                self.hangup_all("remote");
                self.urc("NO CARRIER");
                "OK".into()
            }
            "SMS" => {
                let a = kv(args);
                let get = |k: &str| a.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
                if let Some(pdu) = get("pdu") {
                    self.deliver_pdu(&pdu);
                } else if let (Some(sender), Some(text)) = (get("sender"), get("text")) {
                    if self.cmgf == 1 {
                        self.urc(&format!("+CMT: \"{sender}\",,\"00/01/01,00:00:00+00\"\r\n{text}"));
                    } else {
                        let pdu = sms_deliver_pdu(&sender, &text, [0, 1, 1, 0, 0, 0, 0]);
                        self.deliver_pdu(&pdu);
                    }
                } else {
                    return "ERR need pdu= or sender=&text=".into();
                }
                "OK".into()
            }
            "USSD" => {
                if !self.ussd_waiting {
                    return "ERR no code waiting".into();
                }
                self.ussd_waiting = false;
                match kv(args).into_iter().find(|(k, _)| k == "text") {
                    Some((_, t)) => self.urc(&format!("+CUSD: 0,\"{t}\",15")),
                    None => self.urc("+CUSD: 4"),
                }
                "OK".into()
            }
            "GET" => format!(
                "reg={} rssi={} ber={} operator={} voice={} calls={}",
                self.reg,
                self.rssi,
                self.ber,
                self.operator,
                self.voice as u8,
                self.calls.iter().map(|c| format!("{}:{}:{}", c.id, c.stat, c.number)).collect::<Vec<_>>().join(",")
            ),
            _ => format!("ERR unknown command {cmd}"),
        }
    }

    fn deliver_pdu(&mut self, pdu: &str) {
        let smsc_len = u8::from_str_radix(pdu.get(0..2).unwrap_or("00"), 16).unwrap_or(0) as usize;
        let tpdu_len = (pdu.len() / 2).saturating_sub(smsc_len + 1);
        self.urc(&format!("+CMT: ,{tpdu_len}\r\n{pdu}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(m: &mut Modem, s: &str) -> String {
        m.input(s.as_bytes());
        String::from_utf8(m.take_output()).unwrap()
    }

    #[test]
    fn basic_and_queries() {
        let mut m = Modem::new();
        assert!(run(&mut m, "ATE0\r").ends_with("\r\nOK\r\n"));
        assert_eq!(run(&mut m, "AT+CSQ\r"), "\r\n+CSQ: 20,99\r\n\r\nOK\r\n");
        assert_eq!(run(&mut m, "AT+CREG?\r"), "\r\n+CREG: 0,1\r\n\r\nOK\r\n");
        assert_eq!(run(&mut m, "AT+CMEE=1;+CFUN?\r"), "\r\n+CFUN: 1\r\n\r\nOK\r\n");
        assert_eq!(run(&mut m, "AT+QXYZ\r"), "\r\n+CME ERROR: 4\r\n");
        assert_eq!(m.take_events(), vec!["unknown cmd=AT+QXYZ"]);
    }

    #[test]
    fn outgoing_call() {
        let mut m = Modem::new();
        run(&mut m, "ATE0\r");
        assert_eq!(run(&mut m, "ATD5551234;\r"), "\r\nOK\r\n");
        assert_eq!(m.take_events(), vec!["call id=1 status=1 cause=0 dir=out number=5551234"]);
        assert_eq!(m.host_command("ANSWER"), "OK");
        assert_eq!(m.take_events(), vec!["call id=1 status=3 cause=0 dir=out number=5551234"]);
        assert!(run(&mut m, "AT+CLCC\r").contains("+CLCC: 1,0,0,0,0,\"5551234\",129"));
        assert_eq!(m.host_command("HANGUP"), "OK");
        assert!(String::from_utf8(m.take_output()).unwrap().contains("NO CARRIER"));
        assert_eq!(m.take_events(), vec!["call id=1 status=0 cause=remote dir=out number=5551234"]);
    }

    #[test]
    fn incoming_call_rings_and_answers() {
        let mut m = Modem::new();
        run(&mut m, "ATE0;+CLIP=1\r");
        m.host_command("CALL number=+15550100");
        let o = String::from_utf8(m.take_output()).unwrap();
        assert!(o.contains("RING") && o.contains("+CLIP: \"+15550100\",145"));
        m.tick_ms(3000);
        assert!(String::from_utf8(m.take_output()).unwrap().contains("RING"));
        run(&mut m, "ATA\r");
        let ev = m.take_events();
        assert_eq!(ev.last().unwrap(), "call id=1 status=3 cause=0 dir=in number=+15550100");
        m.tick_ms(5000);
        assert!(m.take_output().is_empty(), "no ring once answered");
    }

    #[test]
    fn sms_both_ways() {
        let mut m = Modem::new();
        run(&mut m, "ATE0\r");
        assert_eq!(run(&mut m, "AT+CMGS=18\r"), "\r\n> ");
        let o = run(&mut m, "0001000B915155550100F00000056B3A0C1A03\x1a");
        assert!(o.contains("+CMGS: 1") && o.ends_with("OK\r\n"));
        assert_eq!(m.take_events(), vec!["sms-submit ref=1 pdu=0001000B915155550100F00000056B3A0C1A03"]);
        run(&mut m, "AT+CMGF=1\r");
        run(&mut m, "AT+CMGS=\"5550100\"\r");
        run(&mut m, "hello\x1a");
        assert_eq!(m.take_events(), vec!["sms-submit-text ref=2 to=5550100 text=hello"]);
        run(&mut m, "AT+CMGF=0\r");
        m.host_command("SMS sender=+15550100&text=hi");
        let o = String::from_utf8(m.take_output()).unwrap();
        // GSM 7-bit "hi" from +15550100
        // SMSC none, SMS-DELIVER, 8 digits international, "hi" in GSM 7-bit
        assert!(o.contains("+CMT: ,19\r\n00040891515510000000"), "{o}");
        assert!(o.ends_with("02E834\r\n"), "{o}");
    }

    #[test]
    fn ussd() {
        let mut m = Modem::new();
        run(&mut m, "ATE0\r");
        run(&mut m, "AT+CUSD=1,\"*225#\",15\r");
        assert_eq!(m.take_events(), vec!["ussd code=*225#"]);
        m.host_command("USSD text=Balance 0");
        assert!(String::from_utf8(m.take_output()).unwrap().contains("+CUSD: 0,\"Balance 0\",15"));
    }
}
