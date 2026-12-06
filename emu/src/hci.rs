//! The Sprint Centro's radio: a Qualcomm MSM6500 as Palm's TelephonyInterfaceLayer sees it,
//! over the FFUART. Frames are async HDLC (0x7D escapes, CRC-16/X.25 low byte first, 0x7E
//! flag); a packet starts FA 00 00, then a subsystem byte, a 16-bit command and its data
//! ("HCI": CM calls, WMS SMS, PDSM position, MISC, SYS).
//!
//! Bring-up stage: every packet is logged (`PALM_HCI_LOG=1`), the ones we know are answered.

pub struct Msm6500 {
    rx: Vec<u8>,
    out: Vec<u8>,
    events: Vec<String>,
    log: bool,
    /// signal bars shown (0-5)
    pub bars: u8,
    /// the operator name (PALM_CARRIER, default Sprint)
    pub carrier: String,
    /// where the GPS says the phone is (PALM_GPS)
    pub position: crate::position::PositionSource,
    /// a location session (07/00) open, and how long it has waited for a fix (ms)
    session: Option<u32>,
    /// the session ID of the packet being answered
    session_id: u16,
    /// guest milliseconds, for the log
    ms: u64,
    /// operating mode online (after the first network state)
    online: bool,
    /// when the radio registers (guest ms), after a power-on
    register_at: Option<u64>,
    /// TTY mode (0 full, 1 talk, 2 hear, 3 off), as the misc information carries it
    pub tty: u8,
    /// the packet data session as the radio reports it: None (no data call), or the packet
    /// state (1 connected, 2 dormant)
    pkt: Option<u8>,
    /// the last SMS message ID used
    sms_id: u16,
    /// the voice parties on the traffic channel (hold, call waiting, three-way)
    calls: crate::voice::Voice,
    /// the reference of the next text the phone sends, for the host's events
    sms_ref: u32,
    /// ms since IP last moved, and how long until the session goes dormant (`PALM_DORMANT_S`,
    /// default 15; 0 never)
    idle_ms: u64,
    dormant_after_ms: u64,
    /// Palm's carrier ID, which NV item 0x2328 encodes (`PALM_CARRIER_ID`, default 2, Sprint)
    pub carrier_id: u16,
    /// location privacy, as the phone last set it (PDSM parameter 3)
    loc_priv: u32,
    /// the data service offered, and roaming
    pub data: DataMode,
    pub roam: bool,
    /// PALM_RADIO_SCRIPT: host lines at guest times (ms after the radio's first tick)
    script: Vec<(u64, String)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DataMode {
    None,
    OneX,
    Evdo,
}

impl DataMode {
    fn parse(v: &str) -> Option<DataMode> {
        Some(match v.to_ascii_lowercase().as_str() {
            "none" | "off" => DataMode::None,
            "1x" | "1xrtt" => DataMode::OneX,
            "evdo" | "ev" | "do" | "hdr" => DataMode::Evdo,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            DataMode::None => "none",
            DataMode::OneX => "1x",
            DataMode::Evdo => "evdo",
        }
    }
}

/// Seconds between the Unix and GPS epochs (1980-01-06), and GPS's lead over UTC (leap seconds).
const GPS_EPOCH: u64 = 315_964_800;
const GPS_LEAP: u64 = 18;
/// a session with no fix gives up after this long
const SESSION_MS: u32 = 60_000;

/// IS-801 position uncertainty: the smallest code whose radius covers `m` metres
/// (0.5 m doubling every two codes: 0.5, 0.75, 1, 1.5, 2, 3, ...).
fn unc_code(m: f64) -> u8 {
    let mut r = 0.5;
    for k in 0..31u8 {
        if r >= m {
            return k;
        }
        r *= if k % 2 == 0 { 1.5 } else { 4.0 / 3.0 };
    }
    31
}

pub fn crc16(b: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &x in b {
        crc ^= x as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0x8408 } else { crc >> 1 };
        }
    }
    !crc
}

/// HDLC-frame a packet: escape 0x7D/0x7E, CRC, flag.
pub fn frame(p: &[u8]) -> Vec<u8> {
    let mut body = p.to_vec();
    body.extend_from_slice(&crc16(p).to_le_bytes());
    let mut out = Vec::with_capacity(body.len() + 4);
    for b in body {
        if b == 0x7d || b == 0x7e {
            out.push(0x7d);
            out.push(b ^ 0x20);
        } else {
            out.push(b);
        }
    }
    out.push(0x7e);
    out
}

/// The arguments after a host line's command word.
fn rest_of(line: &str) -> &str {
    line.trim().split_once(char::is_whitespace).map(|(_, r)| r.trim()).unwrap_or("")
}

/// key=value arguments, joined with '&' or spaces; a word without '=' continues the value
/// before it (so text may hold spaces), as the Windows Mobile modem reads them.
fn kv(args: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for part in args.split('&') {
        for (i, tok) in part.split(' ').enumerate() {
            match tok.split_once('=') {
                Some((k, v)) if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => out.push((k.to_ascii_lowercase(), unescape(v))),
                _ => {
                    if let Some(last) = out.last_mut() {
                        if i > 0 {
                            last.1.push(' ');
                        }
                        last.1.push_str(&unescape(tok));
                    }
                }
            }
        }
    }
    out
}

/// %XX escapes (the bridge escapes '+', '&', '%' and spaces in values).
fn unescape(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(&v[i + 1..i + 3], 16) {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The call ID the radio gives voice calls (the data call is 1).
const VOICE_ID: u8 = 2;

/// The number in an originate request: the longest run of dial characters (ASCII digits, * #
/// +) in the message, a guess until its layout is decoded.
fn dialed_number(m: &[u8]) -> String {
    let mut best = String::new();
    let mut cur = String::new();
    for &b in m.iter().take(0x200) {
        if b.is_ascii_digit() || matches!(b, b'*' | b'#' | b'+') {
            cur.push(b as char);
        } else {
            if cur.len() > best.len() {
                best = std::mem::take(&mut cur);
            }
            cur.clear();
        }
    }
    if cur.len() > best.len() {
        best = cur;
    }
    best
}

/// Unix seconds to (year, month, day, hour, minute, second).
fn civil(t: i64) -> (u32, u32, u32, u32, u32, u32) {
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    (y as u32, m as u32, d as u32, (secs / 3600) as u32, (secs % 3600 / 60) as u32, (secs % 60) as u32)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

impl Msm6500 {
    pub fn new() -> Msm6500 {
        Msm6500 { rx: Vec::new(), out: Vec::new(), events: Vec::new(), log: std::env::var_os("PALM_HCI_LOG").is_some(), bars: 4, carrier: std::env::var("PALM_CARRIER").unwrap_or_else(|_| "Sprint".into()), position: crate::position::PositionSource::from_env(), session: None, session_id: 0, ms: 0, online: false, register_at: None,
            data: std::env::var("PALM_DATA").ok().and_then(|v| DataMode::parse(&v)).unwrap_or(DataMode::Evdo),
            tty: 3,
            pkt: None,
            sms_id: 0,
            // the far end of a dialled call answers by itself after PALM_CALL_ANSWER_MS (3000);
            // `never` leaves it to the control socket's ANSWER (a bridge to a real network)
            calls: crate::voice::Voice::new(match std::env::var("PALM_CALL_ANSWER_MS").as_deref() {
                Ok("never") => u64::MAX,
                Ok(v) => v.parse().unwrap_or(3000),
                Err(_) => 3000,
            }),
            sms_ref: 0,
            idle_ms: 0,
            dormant_after_ms: std::env::var("PALM_DORMANT_S").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(15) * 1000,
            carrier_id: std::env::var("PALM_CARRIER_ID").ok().and_then(|v| v.parse().ok()).unwrap_or(2),
            loc_priv: 0,
            roam: std::env::var("PALM_ROAM").map(|v| v == "1").unwrap_or(false),
            script: std::env::var("PALM_RADIO_SCRIPT").map(|v| {
                v.split(';').filter_map(|i| { let (t, c) = i.split_once(':')?; Some((t.trim().parse().ok()?, c.trim().to_string())) }).collect()
            }).unwrap_or_default() }
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    pub fn take_events(&mut self) -> Vec<String> {
        std::mem::take(&mut self.events)
    }

    pub fn input(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b != 0x7e {
                self.rx.push(b);
                continue;
            }
            let raw = std::mem::take(&mut self.rx);
            if raw.is_empty() {
                continue;
            }
            let mut p = Vec::with_capacity(raw.len());
            let mut esc = false;
            for c in raw {
                if esc {
                    p.push(c ^ 0x20);
                    esc = false;
                } else if c == 0x7d {
                    esc = true;
                } else {
                    p.push(c);
                }
            }
            if p.len() < 3 {
                continue;
            }
            let (body, crc) = p.split_at(p.len() - 2);
            if crc16(body).to_le_bytes() != [crc[0], crc[1]] {
                if self.log {
                    eprintln!("hci: bad CRC on {}", hex(&p));
                }
                continue;
            }
            self.packet(body.to_vec());
        }
    }

    fn send(&mut self, p: &[u8]) {
        if self.log {
            eprintln!("hci> {:6} {}", self.ms, hex(p));
        }
        let f = frame(p);
        self.out.extend_from_slice(&f);
    }

    /// A message to the host: FA 00 00, code, 16-bit sub-type, data.
    /// A call manager event (0x0D) for the packet data call: the event at the sub-type, the call
    /// ID at byte 7 of the message, the call type at 9 (2: packet data), the end status at
    /// 0xBF (u16). The TIL logs them as HCI_SUBSYS_CM_CALL_EVENT.
    fn call_event(&mut self, event: u16) {
        self.cm_event(event, 1, 2, None);
    }

    /// A call manager event (0x0D/event) for call `id` of `ctype` (0 voice, 2 packet data),
    /// with the other party's number when given: digits at byte 0x0A of the message, their
    /// count at 0x5B, presentation at 0x5F (0 allowed), as the TIL copies caller ID.
    fn cm_event(&mut self, event: u16, id: u8, ctype: u8, number: Option<&str>) {
        let mut d = vec![0u8; 0x100];
        d[7 - 3] = id;
        d[9 - 3] = ctype;
        if let Some(n) = number {
            // CDMA's caller ID is digits (with * and #): an international number's leading '+'
            // (titan-ims's numbers have one) makes the Phone app show "No Caller ID"
            let b: Vec<u8> = n.bytes().filter(|c| c.is_ascii_digit() || matches!(c, b'*' | b'#')).take(64).collect();
            d[0x0a - 3..0x0a - 3 + b.len()].copy_from_slice(&b);
            d[0x5b - 3] = b.len() as u8;
        }
        self.reply(0x0d, event, &d);
    }

    /// The packet data state (SYS event 0x0F/0x0D, the state at byte 0x18 of the message: 0
    /// null, 1 connected, 2 dormant). The TIL applies it to its data call and turns it into
    /// the data session state the phone library reports (1 idle, 2 connected, 0x20 dormant),
    /// which drives the status bar's data icon.
    fn packet_state(&mut self, state: u8) {
        let mut d = vec![0u8; 0x40];
        d[0x18 - 3] = state;
        self.reply(0x0f, 0x0d, &d);
        if self.log {
            eprintln!("hci: packet data {}", ["null", "connected", "dormant"][state.min(2) as usize]);
        }
    }

    /// Follow the USB data port's call, once a millisecond: `up` while a PPP data call is
    /// connected, `traffic` when IP moved since the last call. The call comes up with a call
    /// manager CONNECT for a packet data call and packet state connected; after
    /// `dormant_after_ms` without IP the session goes dormant (the traffic channel is released,
    /// PPP stays up), and traffic brings it back; the hang-up ends it.
    pub fn data_link(&mut self, up: bool, traffic: bool) {
        match (self.pkt, up) {
            (None, true) => {
                // as a real radio reports a host-dialed data call: ORIG (the TIL records it as
                // dialing and tells the phone library), then CONNECT (traffic channel up)
                self.call_event(0);
                self.call_event(6);
                self.packet_state(1);
                self.pkt = Some(1);
                self.idle_ms = 0;
            }
            (Some(_), false) => {
                self.packet_state(0);
                self.call_event(3);
                self.pkt = None;
            }
            (Some(st), true) => {
                if traffic {
                    self.idle_ms = 0;
                    if st == 2 {
                        self.packet_state(1);
                        self.pkt = Some(1);
                    }
                } else {
                    self.idle_ms += 1;
                    if st == 1 && self.dormant_after_ms > 0 && self.idle_ms >= self.dormant_after_ms {
                        self.packet_state(2);
                        self.pkt = Some(2);
                    }
                }
            }
            (None, false) => {}
        }
    }

    /// An incoming SMS: WMS event "message read" (0x12/0x0002) carrying a CDMA client message
    /// as Palm6500SmsTelephonyHandler::handleNewSMS reads it (offsets from the message start, the
    /// code byte): message mode 0x13 and format 0x15 (u16, 0 = CDMA), teleservice 0x20 (u32,
    /// 4098 = CMT-95 text), originating address digit mode 0x24 (u32, 1 = ASCII), digit count
    /// 0x34, digits from 0x35; bearer data from 0x8D8: mask (u32; 1 message ID, 2 user data,
    /// 8 timestamp), message type +4 (1 deliver), message ID +8, UDH flag +0xC, user data
    /// encoding +0x67B (u32, 8 Latin: copied as is), text +0x685, character count +0x76A,
    /// timestamp +0x76C (BCD yy mm dd hh mm ss).
    pub fn sms_deliver(&mut self, from: &str, text: &str) {
        let mut m = vec![0u8; 0x1050];
        m[0x20..0x24].copy_from_slice(&4098u32.to_le_bytes());
        m[0x24..0x28].copy_from_slice(&1u32.to_le_bytes());
        let digits: Vec<u8> = from.bytes().filter(|b| b.is_ascii_graphic()).take(32).collect();
        m[0x34] = digits.len() as u8;
        m[0x35..0x35 + digits.len()].copy_from_slice(&digits);
        let bd = 0x8d8;
        m[bd..bd + 4].copy_from_slice(&(1u32 | 2 | 8).to_le_bytes());
        m[bd + 4..bd + 8].copy_from_slice(&1u32.to_le_bytes());
        self.sms_id = self.sms_id.wrapping_add(1);
        m[bd + 8..bd + 12].copy_from_slice(&(self.sms_id as u32).to_le_bytes());
        m[bd + 0x67b..bd + 0x67f].copy_from_slice(&8u32.to_le_bytes());
        // Latin-1 (the Palm's own character set is close to it)
        let body: Vec<u8> = text.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).take(160).collect();
        m[bd + 0x685..bd + 0x685 + body.len()].copy_from_slice(&body);
        m[bd + 0x76a] = body.len() as u8;
        let t = crate::periph::rtc::local_offset() + std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let (y, mo, d, h, mi, se) = civil(t);
        let bcd = |v: u32| (((v / 10) << 4) | (v % 10)) as u8;
        for (i, v) in [y % 100, mo, d, h, mi, se].iter().enumerate() {
            m[bd + 0x76c + i] = bcd(*v);
        }
        if self.log {
            eprintln!("hci: delivering an SMS ({} chars)", body.len());
        }
        self.reply(0x12, 2, &m[3..]);
    }

    /// Send what the call model decided: call manager events to the phone (voice, call ID
    /// VOICE_ID), and lines to the host's watchers.
    fn flush_calls(&mut self) {
        for a in self.calls.take() {
            match a {
                crate::voice::Act::Cm { event, number } => self.cm_event(event, VOICE_ID, 0, number.as_deref()),
                crate::voice::Act::Host(l) => self.events.push(l),
            }
        }
    }

    /// A voicemail notification: an SMS with teleservice 4099 (voice mail notification), its
    /// bearer data carrying the message count (mask 0x800, the count at +0x79A, 0-99; 0 clears
    /// the indicator) and a message ID (mask 1). Handled by the TIL's VMN path (0x214e6b04),
    /// which compares the count with the one it has.
    pub fn voicemail(&mut self, count: u8) {
        // the count sits past the text fields: 0x8D8 + 0x79A = 0x1072
        let mut m = vec![0u8; 0x1100];
        m[0x20..0x24].copy_from_slice(&4099u32.to_le_bytes());
        let bd = 0x8d8;
        m[bd..bd + 4].copy_from_slice(&(1u32 | 0x800).to_le_bytes());
        m[bd + 4..bd + 8].copy_from_slice(&1u32.to_le_bytes());
        self.sms_id = self.sms_id.wrapping_add(1);
        m[bd + 8..bd + 12].copy_from_slice(&(self.sms_id as u32).to_le_bytes());
        m[bd + 0x79a] = count;
        if self.log {
            eprintln!("hci: voicemail notification, {count} messages");
        }
        self.reply(0x12, 2, &m[3..]);
    }

    /// Whether the radio is powered and online (operating mode 5).
    pub fn powered(&self) -> bool {
        self.online
    }

    fn reply(&mut self, code: u8, sub: u16, data: &[u8]) {
        let s = self.session_id;
        self.reply_in(s, code, sub, data);
    }

    /// The same in a session (bytes 1-2 of the packet, echoed from the request).
    fn reply_in(&mut self, session: u16, code: u8, sub: u16, data: &[u8]) {
        let mut p = vec![0xfa, session as u8, (session >> 8) as u8, code];
        p.extend_from_slice(&sub.to_le_bytes());
        p.extend_from_slice(data);
        self.send(&p);
    }

    /// The network state (0x18/2, unsolicited too). The TIL reads it from the data (after code
    /// and sub-type), at these offsets: service status 4 (2 = full service), system mode 7 (2
    /// = CDMA 1X), roaming 8-9, HDR (EV-DO) service 0x28 (2 = full) and its roaming 0x29-0x2a,
    /// packet data capability 0x3d (6). It shows EV-DO when the mode preference is automatic
    /// (phone state) and HDR is in service, 1X when only 0x3d says packet data. In service, the
    /// signal and the operator name follow.
    fn network_state(&mut self, in_service: bool) {
        let mut st = vec![0u8; 0x100];
        if in_service {
            st[4] = 2;
            st[7] = 2;
            // CDMA roam indicator: 0/1 home (off), 2 roaming, 3+ enhanced (ERI)
            if self.roam {
                st[8] = 2;
            }
            if self.data != DataMode::None {
                st[0x3d] = 6;
            }
            if self.data == DataMode::Evdo {
                st[0x28] = 2;
                if self.roam {
                    st[0x29] = 2;
                }
            }
        }
        self.reply(0x18, 2, &st);
        if in_service {
            self.signal();
            self.eri();
        }
    }

    /// The host's lines (radio control socket, PALM_RADIO_SCRIPT): `SET data=none|1x|evdo
    /// roam=0|1 bars=0-5 carrier=NAME` (changes reach the phone at once), `GET`.
    pub fn host_command(&mut self, line: &str) -> String {
        let mut words = line.split_whitespace();
        match words.next().map(|w| w.to_ascii_uppercase()).as_deref() {
            // SET key=value ... (or &-joined, values %XX-escaped): this radio's own keys (data,
            // roam, bars, carrier) and the radio line protocol's (titan-radio-bridge's SET:
            // registration, rssi 0-31, operator; the GSM ones it sends, sim, voice, attached,
            // bearer, imei, imsi, numeric, battery, charging, are taken and not used by a CDMA
            // phone)
            Some("SET") => {
                for (k, v) in kv(rest_of(line)) {
                    let v = v.as_str();
                    match k.as_str() {
                        "data" => match DataMode::parse(v) {
                            Some(m) => self.data = m,
                            None => return format!("ERROR data={v}"),
                        },
                        "roam" => self.roam = v == "1" || v == "on",
                        "bars" => self.bars = v.parse::<u8>().unwrap_or(self.bars).min(5),
                        "carrier" => self.carrier = v.replace('_', " "),
                        "registration" => match v {
                            "registered" => self.roam = false,
                            "roaming" => self.roam = true,
                            _ => self.bars = 0,
                        },
                        // GSM's RSSI scale (0-31) as the Centro's bars (0-5)
                        "rssi" => self.bars = v.parse::<u32>().map(|r| if r == 0 || r == 99 { 0 } else { (r * 5 / 31).clamp(1, 5) as u8 }).unwrap_or(self.bars),
                        "operator" if !v.is_empty() => self.carrier = v.to_string(),
                        "operator" | "sim" | "voice" | "attached" | "bearer" | "imei" | "imsi" | "numeric" | "battery" | "charging" => {}
                        _ => return format!("ERROR {k}"),
                    }
                }
                if self.online && self.register_at.is_none() {
                    self.session_id = 0;
                    self.network_state(true);
                }
                "OK".into()
            }
            // the network's side of calls, in the Windows Mobile modem's control lines (so
            // titan-ims's bridge drives both): CALL number=N (also from=N) rings the phone, or
            // shows a call waiting when one is up; ANSWER: the far end of the dialled party
            // picks up; HANGUP [number=N]: the far end hangs up (one party, or all)
            Some("CALL") => {
                let a = kv(rest_of(line));
                let number = a.iter().find(|(k, _)| k == "number" || k == "from").map(|(_, v)| v.clone()).unwrap_or_default();
                if !self.online {
                    return "ERR radio off".into();
                }
                let r = self.calls.incoming(&number);
                self.flush_calls();
                match r {
                    Ok(()) => "OK".into(),
                    Err(e) => format!("ERR {e}"),
                }
            }
            Some("ANSWER") => {
                let r = self.calls.far_answer();
                self.flush_calls();
                match r {
                    Ok(()) => "OK".into(),
                    Err(e) => format!("ERR {e}"),
                }
            }
            Some("HANGUP") => {
                let a = kv(rest_of(line));
                let number = a.iter().find(|(k, _)| k == "number").map(|(_, v)| v.clone());
                let r = self.calls.far_hangup(number.as_deref());
                self.flush_calls();
                match r {
                    Ok(()) => "OK".into(),
                    Err(e) => format!("ERR {e}"),
                }
            }
            // a voicemail notification: MWI count=N (also new=N from titan-ims's voicemail
            // event; 0 clears)
            Some("MWI") => {
                let a = kv(rest_of(line));
                let get = |k: &str| a.iter().find(|(x, _)| x == k).and_then(|(_, v)| v.parse::<u32>().ok());
                let n = get("count").or_else(|| get("new")).unwrap_or(0);
                if !self.online {
                    return "ERR radio off".into();
                }
                self.voicemail(n.min(99) as u8);
                "OK".into()
            }
            // a text received: SMS sender=N&text=T (the Windows Mobile line), SMS pdu=HEX (an
            // SMS-DELIVER with the SMSC's address first, as the bridge sends), or SMS from=N
            // text=T
            Some("SMS") => {
                let rest = rest_of(line);
                let a = kv(rest);
                let get = |k: &str| a.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
                let (from, text) = if let Some(pdu) = get("pdu") {
                    match crate::smspdu::read_deliver(&pdu) {
                        Some(d) => d,
                        None => return "ERR bad pdu".into(),
                    }
                } else if let (Some(f), Some(t)) = (get("sender").or_else(|| get("from")), get("text")) {
                    (f, t)
                } else {
                    return "ERR need pdu= or sender=&text=".into();
                };
                if !self.online {
                    return "ERR radio off".into();
                }
                self.sms_deliver(&from, &text);
                "OK".into()
            }
            Some("GET") => format!(
                "OK online={} registered={} data={} roam={} bars={} carrier={}",
                self.online as u8,
                (self.online && self.register_at.is_none()) as u8,
                self.data.name(),
                self.roam as u8,
                self.bars,
                self.carrier.replace(' ', "_")
            ),
            _ => "ERROR".into(),
        }
    }

    /// MISC event 0x15/5, Sprint's ERI (enhanced roaming indicator): the operator name the
    /// Phone app shows. Byte 3 the technology (0 = 1X), 5 home (1) or roaming (0), 6-8 roam
    /// guard flags, 9 the text's length (up to 40), the text from 10.
    fn eri(&mut self) {
        let name = self.carrier.as_bytes();
        let n = name.len().min(40);
        let mut d = vec![0u8; 7 + n];
        d[0] = 0; // 1X
        d[2] = if self.roam { 0 } else { 1 }; // home or roaming
        d[6] = n as u8;
        d[7..].copy_from_slice(&name[..n]);
        self.reply(0x15, 5, &d);
    }

    /// MISC event 0x15/0: signal strength (bars 0-5).
    fn signal(&mut self) {
        let bars = self.bars;
        let rssi: u16 = 60 + 10 * (5 - bars.min(5)) as u16; // -dBm
        let mut d = [0u8; 6];
        d[0] = 6; // ecio, -dB/2
        d[1..3].copy_from_slice(&rssi.to_le_bytes());
        d[5] = bars;
        self.reply(0x15, 0, &d);
    }

    fn packet(&mut self, p: Vec<u8>) {
        if self.log {
            eprintln!("hci< {:6} {}", self.ms, hex(&p));
        }
        if p.len() < 6 || p[0] != 0xfa {
            self.events.push(format!("unknown hci={}", hex(&p)));
            return;
        }
        self.session_id = u16::from_le_bytes([p[1], p[2]]);
        let code = p[3];
        let sub = u16::from_le_bytes([p[4], p[5]]);
        let data = p[6..].to_vec();
        match (code, sub) {
            // test alive (cookie 1234): response 0x22/1 with the cookie
            (0x08, 0x0014) => self.reply(0x22, 1, &data),
            // changeOperationMode (5 online, 0 off): the SYS event "operating mode changed"
            // (0x0F/0), the mode at byte 4 of the message
            (0x02, 0x0000) => {
                let mode = data.first().copied().unwrap_or(0);
                if mode != 5 {
                    self.online = false;
                    self.register_at = None;
                }
                self.reply(0x0f, 0, &[0, mode]);
            }
            // getMiscPrefInfo / enableAutonomousMessaging (08/1): the misc information
            // (0x22/2): HCI interface version 22 at offset 3 of the message, the rest empty
            (0x08, 0x0001) => {
                // the TIL reads up to byte 0x147 of this one: all defined
                let mut info = vec![0u8; 0x150];
                info[0] = 22;
                // byte 0x46: the TTY mode (0 full, 1 talk, 2 hear, else off; TIL notifications
                // 13, 14, 15), which the Phone app shows as a red "T" when on
                info[0x46 - 3] = self.tty;
                // the home operator's name, 20 bytes at 0x60: the TIL's operator name (shown
                // in the Phone app's title when registered at home)
                let name = self.carrier.as_bytes();
                let n = name.len().min(19);
                info[0x60 - 3..0x60 - 3 + n].copy_from_slice(&name[..n]);
                // byte 0x146: the network confirms flashes (the TIL's flag 0xE3E): a call
                // dialled while one is up waits for the SUPS event, which names its call ID,
                // and then for its CONNECT. Without it the TIL gives the third party the first
                // call's ID and the Phone app shows it "Dialing" for good.
                info[0x146 - 3] = 1;
                self.reply(0x22, 2, &info);
            }
            // getPhoneStateInfo: SYS event 0x0F/12 (updatePhoneStateInfo), zeros for now
            // byte 8 of the message is the mode preference: 2 automatic (hybrid 1X/EV-DO)
            (0x02, 0x0005) => {
                // the TIL reads up to byte 0x23a of this one (a flag at 0x23a): all defined
                let mut d = vec![0u8; 0x240];
                d[8 - 3] = 2;
                self.reply(0x0f, 12, &d);
            }
            // getNetworkStateInfo: 0x18/2 (updateNetworkStateInfo): service status at byte 4
            // of the message (2 = full service), system mode at 7 (2 = CDMA 1x), roaming at 8
            // and 9 (0); then the signal (MISC event 0x15/0: ecio at byte 3, rssi u16 at 4,
            // bars at 8)
            (0x0b, 0x0000) => {
                // just powered on: searching; registered PALM_REG_DELAY ms later (default
                // 15 s), as a real radio does, so the change reaches the phone library (the
                // TIL notifies only changes, and the library listens only once it is up)
                let first = !self.online;
                self.online = true;
                if first {
                    self.network_state(false);
                    let delay = std::env::var("PALM_REG_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(15_000);
                    self.register_at = Some(self.ms + delay);
                } else {
                    let reg = self.register_at.is_none();
                    self.network_state(reg);
                }
            }
            // startLocationInformationSession (07/00, the client's accuracy and timeout): listen
            // for a fix; tick_ms sends it as a PDSM position event
            (0x07, 0x0000) => {
                self.position.start();
                self.session = Some(0);
            }
            // NV item read (08/10, item u16): READ NV ITEM ACK (0x22/9), the item at bytes 3-4,
            // its 128 data bytes from 5 (matched to the one pending read); empty for now
            (0x08, 0x0010) => {
                let item = u16::from_le_bytes([data.first().copied().unwrap_or(0), data.get(1).copied().unwrap_or(0)]);
                let mut d = item.to_le_bytes().to_vec();
                d.extend_from_slice(&self.nv_item(item));
                self.reply(0x22, 9, &d);
            }
            // getNetworkTime (08/02): ACK 0x22/8, CDMA system time: seconds since the GPS epoch
            // at byte 3 of the message, leap seconds at 7, the local offset in 30-minute steps
            // at 8 (bit 5 = west of UTC), daylight saving at 9; the host's clock and zone
            (0x08, 0x0002) => {
                let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let mut d = ((unix.saturating_sub(GPS_EPOCH) + GPS_LEAP) as u32).to_le_bytes().to_vec();
                d.push(GPS_LEAP as u8);
                let half_hours = (crate::periph::rtc::local_offset() / 1800) as i8;
                d.push((half_hours as u8) & 0x3f);
                d.push(0);
                self.reply(0x22, 8, &d);
            }
            // sendTTYCmd (09/03, mode: 0 full, 1 talk, 2 hear, 3 off): EN_DISABLE_TTY ACK
            // (0x23/1), status 0 at byte 3
            (0x09, 0x0003) => {
                self.tty = data.first().copied().unwrap_or(3).min(3);
                self.reply(0x23, 1, &[0]);
            }
            // getLocationPrivPref (07/03) and setLocationPrivPref (07/02): a PDSM parameter
            // event (0x14/1): parameter type u32 at byte 11 of the message (3 = privacy), the
            // value u32 at 15 (as set; 0 at first)
            (0x07, 0x0002) | (0x07, 0x0003) => {
                if sub == 2 {
                    if let Some(v) = data.get(8..12) {
                        self.loc_priv = u32::from_le_bytes(v.try_into().unwrap());
                    }
                }
                let mut d = vec![0u8; 0x40];
                d[11 - 3..15 - 3].copy_from_slice(&3u32.to_le_bytes());
                d[15 - 3..19 - 3].copy_from_slice(&self.loc_priv.to_le_bytes());
                self.reply(0x14, 1, &d);
            }
            // getPDPList (03/03): handlePDPListAck (0x1D/3): six status bytes from byte 3 of the
            // message (0 = the profile exists), six 4-byte entries from byte 9; one profile
            (0x03, 0x0003) => {
                let mut d = vec![1u8; 6];
                d[0] = 0;
                d.extend_from_slice(&[0u8; 24]);
                self.reply(0x1d, 3, &d);
            }
            // IOTA NV item read (04/03, item u16): handleNVItemReadCmdResponse (0x1E/2): status at
            // byte 3, the item at 4, 128 bytes of data from 6, the item's status at 0x86 (5: not
            // set, so the IOTA client falls back to its defaults)
            (0x04, 0x0003) => {
                let mut d = vec![0u8; 0x88];
                d[1..3].copy_from_slice(data.get(0..2).unwrap_or(&[0, 0]));
                d[0x86 - 3] = 5;
                self.reply(0x1e, 2, &d);
            }
            // in-band commands (01/xxxx: DTMF tones, the ring-back and error beeps): CM_CALL_RSP
            // 0x1A, which the TIL only logs
            (0x01, _) => {
                // a DTMF burst (01/0000): the call ID at byte 3 of the message (0 outside a call:
                // key clicks), the digit count at 6, the digits in ASCII from 7
                if sub == 0 && p.get(6).copied().unwrap_or(0) != 0 && self.calls.talking() {
                    let n = p.get(9).copied().unwrap_or(0) as usize;
                    for &d in p.get(10..10 + n).unwrap_or(&[]) {
                        if d.is_ascii_digit() || d == b'*' || d == b'#' {
                            self.events.push(format!("dtmf digit={}", d as char));
                        }
                    }
                }
                self.reply(0x1a, sub, &[0u8; 8]);
            }
            // NV item write (08/11, the item at byte 3): WRITE NV ITEM ACK 0x22/0x0A, status 0 at
            // byte 3, the item at 5
            (0x08, 0x0011) => {
                let mut d = vec![0u8; 0x88];
                d[2..4].copy_from_slice(data.get(0..2).unwrap_or(&[0, 0]));
                self.reply(0x22, 0x0a, &d);
            }
            // call manager call commands (00/command; Palm6500CallTelephonyHandler): 0
            // originate, 1 answer (call ID at byte 3 of the message), 2 end (count at 3, call ID at 4).
            // Answered with CM_CALL_RSP 0x1A/command, then the call's events.
            (0x00, cmd) => {
                if self.log {
                    eprintln!("hci: CM call command {cmd} {}", hex(&p[3..p.len().min(3 + 24)]));
                }
                self.reply(0x1a, cmd, &[0u8; 8]);
                let now = self.ms;
                match cmd {
                    0 => {
                        let number = dialed_number(&p[3..]);
                        self.calls.dial(&number, now);
                    }
                    1 => self.calls.answer(),
                    // end: the count at byte 3 of the message, the call ID at 4 (1 is the data
                    // call, which the data port ends)
                    2 => {
                        if p.get(6 + 1).copied() != Some(1) {
                            self.calls.end();
                        }
                    }
                    // flash (SUPS): flash type at byte 3 (12), the call ID at 5, a number from 6
                    // for a third party
                    3 => {
                        let n = dialed_number(p.get(9..).unwrap_or(&[]));
                        if self.log {
                            eprintln!("hci: flash type {} {}", p.get(6).copied().unwrap_or(0), if n.is_empty() { "without a number" } else { "with a number" });
                        }
                        self.calls.flash((!n.is_empty()).then_some(n.as_str()), now);
                    }
                    _ => {}
                }
                self.flush_calls();
            }
            // WMS submit (05/0000), an outgoing SMS. Its client message (offsets from the message
            // start): teleservice 0x03 (u32), destination digit count 0x17 and 4-bit DTMF digits
            // from 0x18; bearer data from 0x70: mask, type +4 (2 submit), message ID +8, user
            // data encoding +0x67B (u32), text +0x686, character count +0x76A. Answered with
            // WMS_RSP 0x1F/0 (the tag at byte 7) and a submit report (0x12/0x10, status 0 at
            // byte 0xB: delivered); the message goes to the radio control's watchers.
            (0x05, 0x0000) => {
                let m = &p[3..];
                let n = m.get(0x17).copied().unwrap_or(0) as usize;
                let to: String = m.get(0x18..0x18 + n).unwrap_or(&[]).iter().map(|&d| match d {
                    1..=9 => (b'0' + d) as char,
                    10 => '0',
                    11 => '*',
                    12 => '#',
                    _ => '?',
                }).collect();
                let bd = 0x70;
                let c = m.get(bd + 0x76a).copied().unwrap_or(0) as usize;
                let text: String = m.get(bd + 0x686..bd + 0x686 + c).unwrap_or(&[]).iter().map(|&b| b as char).collect();
                if self.log {
                    eprintln!("hci: SMS sent to {} digits, {} chars", to.len(), text.chars().count());
                }
                self.sms_ref += 1;
                self.events.push(format!("sms-submit-text ref={} to={to} text={text}", self.sms_ref));
                let mut r = vec![0u8; 0x10];
                r[7 - 3..11 - 3].copy_from_slice(m.get(7..11).unwrap_or(&[0; 4]));
                self.reply(0x1f, 0, &r);
                self.reply(0x12, 0x10, &[0u8; 0x40]);
            }
            // other WMS requests (05/0001 the ack of a delivered SMS, 05/0002 start deliveries,
            // ...): WMS_RSP 0x1F with the same sub-type, status 0
            (0x05, _) => self.reply(0x1f, sub, &[0u8; 0x10]),
            // the Phone app's Hold (09/0002: 1 hold, 0 off hold, at byte 3 of the message): a
            // local mute on CDMA, reported to the host as the party held
            (0x09, 0x0002) => {
                self.reply(0x23, 0, &[0u8; 8]);
                self.calls.local_hold(data.first().copied() == Some(1));
                self.flush_calls();
            }
            // other audio commands (09/0001 setAudioProfile, 09/0005 DTMF, ...): the audio
            // handler takes 0x23/0 as their acknowledgement, status 0
            (0x09, _) => self.reply(0x23, 0, &[0u8; 8]),
            // readPDP (03/02, index): handlePDPReadAck (0x1D/2), a Mobile IP data profile: status
            // at byte 3 of the message (0), the index at 8, the user NAI (length at 9, text at
            // 10), then addresses and keys left empty
            (0x03, 0x0002) => {
                let idx = data.first().copied().unwrap_or(0);
                let mut d = vec![0u8; 0x200];
                d[8 - 3] = idx;
                let nai = b"user@posidian";
                d[9 - 3] = nai.len() as u8;
                d[10 - 3..10 - 3 + nai.len()].copy_from_slice(nai);
                self.reply(0x1d, 2, &d);
            }
            // endLocationInformationSession
            (0x07, 0x0001) => self.end_session(),
            _ => self.events.push(format!("unknown hci={}", hex(&p))),
        }
    }

    /// An NV item's 128 bytes. 0x2328 is the carrier, 0x2357 the operator name; 0x2332 holds three 16-byte
    /// length-prefixed strings (copied to the TIL's state at +0x31/+0x41/+0x51); the rest are
    /// empty.
    fn nv_item(&self, item: u16) -> [u8; 128] {
        let mut d = [0u8; 128];
        if item == 0x2328 {
            // the carrier: the TIL maps the value 0 -> 4, 1 -> 2, 2 -> 1, else 0 and stores that
            // as Palm's carrier ID (preference 'TIL!' 1), which the phone library checks before
            // Sprint-only services (data calls, WAP push); 2 is Sprint
            d[0] = match self.carrier_id {
                4 => 0,
                2 => 1,
                1 => 2,
                _ => 3,
            };
        }
        if item == 0x2357 {
            // the operator name (20 bytes), as the misc information carries it too
            let name = self.carrier.as_bytes();
            let n = name.len().min(19);
            d[..n].copy_from_slice(&name[..n]);
        }
        d
    }

    fn end_session(&mut self) {
        self.session = None;
        self.position.stop();
    }

    /// A millisecond: an open location session gets the fix as soon as there is one.
    pub fn tick_ms(&mut self, ms: u32) {
        self.ms += ms as u64;
        self.calls.tick(self.ms);
        self.flush_calls();
        while self.script.first().is_some_and(|(t, _)| *t <= self.ms) {
            let (_, line) = self.script.remove(0);
            let r = self.host_command(&line);
            if self.log {
                eprintln!("hci: script {line}: {r}");
            }
        }
        if let Some(t) = self.register_at {
            if self.ms >= t && self.online {
                self.register_at = None;
                self.session_id = 0;
                if self.log {
                    eprintln!("hci: registered");
                }
                self.network_state(true);
            }
        } else if self.online && self.ms % 15_000 < ms as u64 {
            // registered, the radio repeats its signal and operator name now and then
            self.session_id = 0;
            self.signal();
            self.eri();
        }
        let Some(waited) = self.session else { return };
        if let Some(f) = self.position.fix() {
            self.position_event(&f);
            self.end_session();
        } else if waited + ms >= SESSION_MS {
            self.end_session();
        } else {
            self.session = Some(waited + ms);
        }
    }

    /// PDSM position data event (0x14/0) in the layout PalmLocationTelephonyHandler reads
    /// (offsets in the message): event type u32 at 4 (0), latitude i32 at 12 and longitude at
    /// 16 (IS-801 units, 180/2^25 and 360/2^26 degrees), GPS time at 20, uncertainty codes at
    /// 0x18-0x1a, a field mask at 0x1b, altitude i16 at 0x1c, heading u16 at 0x22 (360/2^10
    /// degrees), horizontal speed u16 at 0x24 (0.25 m/s), fix type at 0x26 (1 = 3D), vertical
    /// speed at 0x27, vertical uncertainty at 0x28; the IS-801 measurement part (from 0x29)
    /// is left empty. The units are IS-801's; not yet checked against a Palm app.
    fn position_event(&mut self, f: &crate::position::Fix) {
        let mut m = vec![0u8; 0x2a0];
        let put32 = |m: &mut Vec<u8>, at: usize, v: u32| m[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put16 = |m: &mut Vec<u8>, at: usize, v: u16| m[at..at + 2].copy_from_slice(&v.to_le_bytes());
        m[0] = 0x14;
        put32(&mut m, 4, 0);
        put32(&mut m, 12, (f.lat * (1u64 << 25) as f64 / 180.0).round() as i32 as u32);
        put32(&mut m, 16, (f.lon * (1u64 << 26) as f64 / 360.0).round() as i32 as u32);
        put32(&mut m, 20, f.time.saturating_sub(GPS_EPOCH).wrapping_add(GPS_LEAP) as u32);
        let unc = unc_code(f.eph.unwrap_or(30.0));
        m[0x18] = 0;
        m[0x19] = unc;
        m[0x1a] = unc;
        let mut mask = 0u8;
        if let Some(a) = f.alt {
            mask |= 0x02;
            put16(&mut m, 0x1c, a.round().clamp(-32768.0, 32767.0) as i16 as u16);
            m[0x26] = 1;
            m[0x28] = unc;
        }
        if let (Some(v), Some(t)) = (f.speed, f.track) {
            mask |= 0x01;
            put16(&mut m, 0x22, (t.rem_euclid(360.0) * 1024.0 / 360.0) as u16);
            put16(&mut m, 0x24, (v * 4.0).min(65535.0) as u16);
        }
        m[0x1b] = mask;
        let mut p = vec![0xfa, 0, 0];
        p.extend_from_slice(&m);
        // never log the position itself
        let log = self.log;
        self.log = false;
        self.send(&p);
        self.log = log;
        if log {
            eprintln!("hci> PDSM position event (0x14/0)");
        }
    }
}

impl Default for Msm6500 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_centros_first_frame() {
        let p = [0xfa, 0, 0, 0x08, 0x14, 0, 0xd2, 0x04];
        assert_eq!(frame(&p), [0xfa, 0, 0, 0x08, 0x14, 0, 0xd2, 0x04, 0xf9, 0x27, 0x7e]);
        let mut m = Msm6500::new();
        m.input(&frame(&p));
        assert_eq!(m.take_output(), frame(&[0xfa, 0, 0, 0x22, 1, 0, 0xd2, 0x04]));
    }

    fn deframe(out: &[u8]) -> Vec<Vec<u8>> {
        out.split(|&b| b == 0x7e).filter(|f| !f.is_empty()).map(|f| {
            let mut p = Vec::new();
            let mut esc = false;
            for &c in f {
                if esc {
                    p.push(c ^ 0x20);
                    esc = false;
                } else if c == 0x7d {
                    esc = true;
                } else {
                    p.push(c);
                }
            }
            p.truncate(p.len() - 2);
            p
        }).collect()
    }

    #[test]
    fn data_modes_and_roaming() {
        let mut m = Msm6500::new();
        m.online = true;
        assert_eq!(m.host_command("SET data=1x roam=1 bars=3 carrier=Test_Net"), "OK");
        let net = deframe(&m.take_output()).into_iter().find(|p| p[3] == 0x18).unwrap();
        let d = &net[6..];
        assert_eq!((d[4], d[7], d[8], d[0x28], d[0x3d]), (2, 2, 2, 0, 6));
        m.host_command("SET data=evdo roam=0");
        let net = deframe(&m.take_output()).into_iter().find(|p| p[3] == 0x18).unwrap();
        let d = &net[6..];
        assert_eq!((d[8], d[0x28], d[0x29], d[0x3d]), (0, 2, 0, 6));
        m.host_command("SET data=none");
        let net = deframe(&m.take_output()).into_iter().find(|p| p[3] == 0x18).unwrap();
        assert_eq!((net[6 + 0x28], net[6 + 0x3d]), (0, 0));
        assert!(m.host_command("GET").contains("data=none roam=0 bars=3 carrier=Test_Net"));
        assert!(m.host_command("SET data=5g").starts_with("ERROR"));
    }

    #[test]
    fn a_location_session_gets_the_fix() {
        let mut m = Msm6500::new();
        m.position = crate::position::PositionSource::parse("12.5,-45.25,100");
        m.input(&frame(&[0xfa, 0, 0, 0x07, 0, 0]));
        assert!(m.take_output().is_empty());
        m.tick_ms(1);
        let out = m.take_output();
        let mut fresh = Msm6500::new();
        // deframe what was sent and read the fields back
        let body = {
            let mut p = Vec::new();
            let mut esc = false;
            for &c in &out[..out.len() - 1] {
                if esc {
                    p.push(c ^ 0x20);
                    esc = false;
                } else if c == 0x7d {
                    esc = true;
                } else {
                    p.push(c);
                }
            }
            p.truncate(p.len() - 2);
            p
        };
        let msg = &body[3..];
        assert_eq!((msg[0], msg[1], msg[2]), (0x14, 0, 0));
        let i32at = |o: usize| i32::from_le_bytes(msg[o..o + 4].try_into().unwrap());
        let lat = i32at(12) as f64 * 180.0 / (1u64 << 25) as f64;
        let lon = i32at(16) as f64 * 360.0 / (1u64 << 26) as f64;
        assert!((lat - 12.5).abs() < 1e-5 && (lon + 45.25).abs() < 1e-5);
        assert_eq!(i16::from_le_bytes([msg[0x1c], msg[0x1d]]), 100);
        assert!(m.session.is_none());
        fresh.tick_ms(1);
        assert!(fresh.take_output().is_empty());
    }

    #[test]
    fn data_call_goes_dormant_and_back() {
        let mut m = Msm6500::new();
        m.dormant_after_ms = 100;
        // (code, sub, packet state if a packet event)
        let ev = |m: &mut Msm6500| -> Vec<(u8, u16, u8)> {
            deframe(&m.take_output()).iter().map(|p| (p[3], u16::from_le_bytes([p[4], p[5]]), p.get(3 + 0x18).copied().unwrap_or(0xff))).collect()
        };
        m.data_link(true, false);
        let e = ev(&mut m);
        assert_eq!((e[0].0, e[0].1), (0x0d, 0));
        assert_eq!((e[1].0, e[1].1), (0x0d, 6));
        assert_eq!(e[2], (0x0f, 0x0d, 1));
        for _ in 0..99 {
            m.data_link(true, false);
        }
        assert!(ev(&mut m).is_empty());
        m.data_link(true, false);
        assert_eq!(ev(&mut m), vec![(0x0f, 0x0d, 2)]);
        m.data_link(true, true);
        assert_eq!(ev(&mut m), vec![(0x0f, 0x0d, 1)]);
        m.data_link(false, false);
        let e = ev(&mut m);
        assert_eq!(e[0], (0x0f, 0x0d, 0));
        assert_eq!((e[1].0, e[1].1), (0x0d, 3));
    }


    #[test]
    fn calls_and_sms() {
        let mut m = Msm6500::new();
        m.online = true;
        let codes = |m: &mut Msm6500| -> Vec<(u8, u16)> { deframe(&m.take_output()).iter().map(|p| (p[3], u16::from_le_bytes([p[4], p[5]]))).collect() };
        // incoming call: INCOM and caller ID, the number at 0x0A of the message
        assert_eq!(m.host_command("CALL from=5559876"), "OK");
        let out = deframe(&m.take_output());
        assert_eq!((out[0][3], out[0][4]), (0x0d, 5));
        assert_eq!(&out[0][3 + 0x0a..3 + 0x0a + 7], b"5559876");
        // the phone answers (00/0001, call 2) and hangs up (00/0002, one call, call 2)
        m.input(&frame(&[0xfa, 0, 0, 0x00, 1, 0, 2, 1]));
        assert_eq!(codes(&mut m), vec![(0x1a, 1), (0x0d, 6)]);
        m.input(&frame(&[0xfa, 0, 0, 0x00, 2, 0, 1, 2]));
        assert_eq!(codes(&mut m), vec![(0x1a, 2), (0x0d, 3)]);
        // an incoming SMS is one WMS read event with the text at 0x8D8 + 0x685
        assert_eq!(m.host_command("SMS from=5551234 text=Hello"), "OK");
        let out = deframe(&m.take_output());
        assert_eq!((out[0][3], out[0][4]), (0x12, 2));
        assert_eq!(&out[0][3 + 0x8d8 + 0x685..3 + 0x8d8 + 0x685 + 5], b"Hello");
    }


    #[test]
    fn voicemail_notification() {
        let mut m = Msm6500::new();
        m.online = true;
        assert_eq!(m.host_command("MWI count=3"), "OK");
        let out = deframe(&m.take_output());
        assert_eq!((out[0][3], out[0][4]), (0x12, 2));
        assert_eq!(u32::from_le_bytes(out[0][3 + 0x20..3 + 0x24].try_into().unwrap()), 4099);
        assert_eq!(out[0][3 + 0x8d8 + 0x79a], 3);
    }


    #[test]
    fn bridge_set_line() {
        let mut m = Msm6500::new();
        let r = m.host_command("SET registration=registered&sim=ready&voice=1&attached=1&bearer=hsdpa&rssi=23&imei=350000000000008&battery=80&charging=0&numeric=00101&imsi=001010123456789&operator=Test%20Net");
        assert_eq!(r, "OK");
        assert_eq!(m.carrier, "Test Net");
        assert_eq!(m.bars, 3);
        assert!(!m.roam);
        assert_eq!(m.host_command("SET bars=5 carrier=Sprint"), "OK");
        assert_eq!((m.bars, m.carrier.as_str()), (5, "Sprint"));
        assert!(m.host_command("SET bogus=1").starts_with("ERROR"));
    }

}
