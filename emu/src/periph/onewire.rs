//! A 1-Wire bus master laid out like Maxim's DS1WM (command, data, interrupt, interrupt enable
//! and clock divisor registers, here two bytes apart in the Treo 755p's companion ASIC on chip
//! select 2) and the battery's DS2761 fuel gauge on its bus. The master works a byte at a time:
//! a write to the data register sends the byte (an 0xFF gives the slave eight read slots) and
//! leaves what came back on the wire in the receive register, all at once.

/// interrupt register bits
const PD: u8 = 0x01; // a reset finished
const PDR: u8 = 0x02; // ... and no slave answered it
const TBE: u8 = 0x04;
const TEMT: u8 = 0x08;
const RBF: u8 = 0x10;

pub struct Ds1wm {
    /// bytes between registers
    stride: u32,
    cmd: u8,
    status: u8,
    int_en: u8,
    clk_div: u8,
    rx: u8,
    pub slave: Option<Ds2761>,
}

impl Ds1wm {
    pub fn new(stride: u32, slave: Option<Ds2761>) -> Ds1wm {
        Ds1wm { stride, cmd: 0, status: TBE | TEMT, int_en: 0, clk_div: 0, rx: 0xff, slave }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        (match off / self.stride {
            0 => self.cmd,
            1 => {
                self.status &= !RBF;
                self.rx
            }
            2 => {
                let s = self.status;
                self.status &= !PD; // PD clears when read
                s
            }
            3 => self.int_en,
            4 => self.clk_div,
            _ => 0,
        }) as u32
    }

    pub fn write(&mut self, off: u32, val: u32) {
        let v = val as u8;
        match off / self.stride {
            0 => {
                if v & 1 != 0 {
                    // 1WR: reset the bus and look for a presence pulse
                    let present = self.slave.as_mut().map(|s| s.reset()).unwrap_or(false);
                    self.status = (self.status & !PDR) | PD | if present { 0 } else { PDR };
                }
                self.cmd = v & !1;
            }
            1 => {
                self.rx = match self.slave.as_mut() {
                    Some(s) => s.exchange(v),
                    None => v, // the line just follows the master
                };
                self.status |= TBE | TEMT | RBF;
            }
            3 => self.int_en = v,
            4 => self.clk_div = v,
            _ => {}
        }
    }
}

/// A 1-Wire bus bit-banged on a GPIO (the Centro's: HALOneWireSwIo.c, GPIO 23), with the same
/// gauge on it. The master drives the line low by making the pin an output (its latch held
/// low) and lets it go by making it an input; durations are timed on the OS timer (3.25 ticks a
/// microsecond). A low of 400 us or more is a reset, which the gauge answers with a presence
/// pulse; a shorter one is a slot, writing a 1 if under 15 us and a 0 otherwise. In a read slot
/// (the master writes a 1) the gauge holds the line low for 45 us to send a 0. The Centro
/// writes 1s of about 2 or 21 us and 0s of about 61 or 90 us (two routines), so 40 us splits
/// them.
pub struct SwOneWire {
    pub slave: Ds2761,
    low_since: Option<u32>,
    drive: (u32, u32),
    bits: u32,
    tx: u8,
    out: u8,
    /// after a break, the master is talking HDQ (TI's single wire: 1s of about 21 us, 0s of
    /// about 90 us, the gauge answering with its own pulses) rather than 1-Wire
    hdq: bool,
    /// HDQ: a write's register, waiting for its data byte
    hdq_write: Option<u8>,
    /// HDQ: the gauge's reply, as low intervals on the line
    reply: Vec<(u32, u32)>,
    /// a bq27000's registers, which the Centro reads over HDQ
    pub hdq_regs: [u8; 128],
}

fn us(x: u32) -> u32 {
    x * 13 / 4
}

impl SwOneWire {
    pub fn new(slave: Ds2761) -> SwOneWire {
        let mut r = [0u8; 128];
        let mut put = |a: usize, v: u16| {
            r[a] = v as u8;
            r[a + 1] = (v >> 8) as u8;
        };
        put(0x06, 1192); // TEMP: 0.25 K steps, 25 C
        put(0x08, 3900); // VOLT: mV
        // charges in the gauge's units (3.57 uVh over the sense resistor); PALM_HDQ_CHARGE
        // overrides them for tests
        let q: u16 = std::env::var("PALM_HDQ_CHARGE").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);
        put(0x0c, q); // NAC: nominal available charge
        put(0x0e, q); // CACD: discharge-compensated available charge
        put(0x10, q); // CACT: temperature-compensated available charge
        put(0x12, q.saturating_add(q / 4)); // LMD: last measured discharge
        put(0x14, 0); // AI: average current
        put(0x18, 0xffff); // TTE
        put(0x1a, 0xffff); // TTF
        r[0x0a] = 0x00; // FLAGS
        r[0x0b] = 80; // RSOC: %
        // 0x76 stays 0: the Centro waits for it to read 0 (it reads it until it does)
        SwOneWire { slave, low_since: None, drive: (0, 0), bits: 0, tx: 0, out: 0xff, hdq: false, hdq_write: None, reply: Vec::new(), hdq_regs: r }
    }

    /// The master's drive changed at OS-timer tick `now`.
    pub fn master(&mut self, low: bool, now: u32) {
        match (low, self.low_since) {
            (true, None) => {
                self.low_since = Some(now);
                if (self.out >> self.bits) & 1 == 0 {
                    self.drive = (now, now.wrapping_add(us(45)));
                }
            }
            (false, Some(t)) => {
                self.low_since = None;
                let d = now.wrapping_sub(t);
                if d >= us(190) && d < us(400) || (d >= us(400) && false) {
                    // an HDQ break
                    self.bits = 0;
                    self.tx = 0;
                    self.hdq = true;
                    self.hdq_write = None;
                } else if d >= us(400) {
                    self.hdq = false;
                    self.hdq_write = None;
                    let present = self.slave.reset();
                    if std::env::var_os("PALM_1W_LOG").is_some() {
                        eprintln!("1w: reset ({} us)", d * 4 / 13);
                    }
                    self.bits = 0;
                    self.tx = 0;
                    self.out = 0xff;
                    self.drive = if present { (now.wrapping_add(us(20)), now.wrapping_add(us(140))) } else { (0, 0) };
                } else {
                    if std::env::var_os("PALM_1W_SLOTS").is_some() {
                        eprintln!("1w slot {} us", d * 4 / 13);
                    }
                    // a 1 under 40 us: the Centro's two bit-bang routines write 1s of about 2 and
                    // 21 us and 0s of about 61 and 90 us
                    // the first slot after a break tells the protocols apart: HDQ's are 21 or
                    // 90 us, 1-Wire's 2 or 61
                    if self.bits == 0 && self.tx == 0 && (us(15)..us(40)).contains(&d) || d >= us(75) {
                        self.hdq = true;
                    }
                    if d < us(40) {
                        self.tx |= 1 << self.bits;
                    }
                    self.bits += 1;
                    if self.bits == 8 && self.hdq {
                        self.hdq_byte(self.tx, now);
                        self.bits = 0;
                        self.tx = 0;
                    } else if self.bits == 8 {
                        let rx = self.slave.exchange(self.tx);
                        if std::env::var_os("PALM_1W_LOG").is_some() {
                            eprintln!("1w: {:02x} -> {:02x} ({:?})", self.tx, rx, self.slave.state);
                        }
                        self.bits = 0;
                        self.tx = 0;
                        self.out = self.slave.out_byte();
                    }
                }
            }
            _ => {}
        }
    }

    /// An HDQ byte from the master: a command (register, bit 7 set for a write) or a write's
    /// data. A read is answered 250 us later with eight bits, LSB first, in 210 us cells, each
    /// pulled low for 40 us (a 1) or 110 us (a 0), as a bq27000 does.
    fn hdq_byte(&mut self, b: u8, now: u32) {
        let log = std::env::var_os("PALM_1W_LOG").is_some();
        if let Some(reg) = self.hdq_write.take() {
            self.hdq_regs[reg as usize & 0x7f] = b;
            if log {
                eprintln!("hdq: write {reg:02x} <- {b:02x}");
            }
            return;
        }
        let reg = b & 0x7f;
        if b & 0x80 != 0 {
            self.hdq_write = Some(reg);
            return;
        }
        let v = self.hdq_regs[reg as usize];
        if log {
            eprintln!("hdq: read {reg:02x} -> {v:02x}");
        }
        self.reply.clear();
        // bq27000 timing: the reply starts 190-320 us after the command, bits in 190-250 us
        // cells, low 32-50 us for a 1 and 80-145 us for a 0
        let mut t = now.wrapping_add(us(250));
        for i in 0..8 {
            let low = if (v >> i) & 1 != 0 { us(40) } else { us(110) };
            self.reply.push((t, t.wrapping_add(low)));
            t = t.wrapping_add(us(210));
        }
    }

    /// Whether the gauge holds the line low at tick `now`.
    pub fn slave_low(&self, now: u32) -> bool {
        let (a, b) = self.drive;
        if now.wrapping_sub(a) < b.wrapping_sub(a) {
            return true;
        }
        self.reply.iter().any(|&(a, b)| now.wrapping_sub(a) < b.wrapping_sub(a))
    }
}

/// A DS2761 battery monitor: ROM commands, then Read Data, Write Data, Copy Data and Recall
/// Data over its 256-byte map. The measurement registers hold a resting battery.
pub struct Ds2761 {
    pub mem: [u8; 256],
    rom: [u8; 8],
    state: State,
    log: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Idle,
    RomCmd,
    /// sending ROM byte n (Read ROM)
    SendRom(usize),
    /// taking ROM byte n (Match ROM)
    MatchRom(usize),
    FuncCmd,
    /// a function command waits for its address
    Addr(u8),
    Reading(u8),
    Writing(u8),
}

impl Ds2761 {
    pub fn new() -> Ds2761 {
        Self::with_family(0x30)
    }

    /// The same gauge answering with another family code: the Centro's DAL wants 0x32 (a
    /// DS2780) and shuts a phone with any other battery down.
    pub fn with_family(family: u8) -> Ds2761 {
        let mut rom = [family, 0x55, 0x17, 0x27, 0x61, 0x00, 0x00, 0];
        rom[7] = crc8(&rom[..7]);
        let mut d = Ds2761 { mem: [0xff; 256], rom, state: State::Idle, log: std::env::var_os("PALM_1W_LOG").is_some() };
        for a in 0x00..0x20 {
            d.mem[a] = 0;
        }
        for a in 0x80..0x90 {
            d.mem[a] = 0;
        }
        d.mem[0x00] = 0x03; // protection: charge and discharge enabled
        // PALM_BATT=mV,ACR overrides the resting cell (for tests)
        let (mv, acr) = std::env::var("PALM_BATT")
            .ok()
            .and_then(|v| {
                let (a, b) = v.split_once(',')?;
                Some((a.parse().ok()?, u16::from_str_radix(b.trim_start_matches("0x"), 16).ok()?))
            })
            .unwrap_or((3900, 0x0080));
        d.set_volts_mv(mv);
        d.set_current_ua(0);
        d.set_acr_raw(acr);
        d.set_temp_c10(250);
        d
    }

    /// cell voltage: 4.88 mV a step, the top 11 bits of 0x0C-0x0D
    pub fn set_volts_mv(&mut self, mv: u32) {
        let v = ((mv * 100 / 488) as u16) << 5;
        self.mem[0x0c..0x0e].copy_from_slice(&v.to_be_bytes());
    }

    /// current through the sense resistor (positive = charging), 0x0E-0x0F; taken at 25 mOhm:
    /// 0.625 uV / 25 mOhm = 25 uA a step, the top 13 bits
    pub fn set_current_ua(&mut self, ua: i32) {
        let v = ((ua / 25) as i16) << 3;
        self.mem[0x0e..0x10].copy_from_slice(&v.to_be_bytes());
    }

    /// accumulated current, 0x10-0x11
    pub fn set_acr_raw(&mut self, v: u16) {
        self.mem[0x10..0x12].copy_from_slice(&v.to_be_bytes());
    }

    /// temperature in tenths of a degree: 0.125 C a step, the top 11 bits of 0x18-0x19
    pub fn set_temp_c10(&mut self, c10: i32) {
        let v = ((c10 * 8 / 10) as i16) << 5;
        self.mem[0x18..0x1a].copy_from_slice(&v.to_be_bytes());
    }

    fn reset(&mut self) -> bool {
        self.state = State::RomCmd;
        true
    }

    /// What the gauge drives in the next byte's read slots (0xFF: nothing).
    fn out_byte(&self) -> u8 {
        match self.state {
            State::SendRom(n) => self.rom[n],
            State::Reading(a) => self.mem[a as usize],
            _ => 0xff,
        }
    }

    /// One byte time: the master sends `tx`, and the wire carries what it sent ANDed with
    /// whatever the slave drives (it only ever pulls a 1 down in a read slot).
    fn exchange(&mut self, tx: u8) -> u8 {
        match self.state {
            State::Idle => tx,
            State::RomCmd => {
                self.state = match tx {
                    0x33 | 0x39 => State::SendRom(0), // Read Net Address (the DS276x take both)
                    0xcc | 0xa5 => State::FuncCmd, // Skip Net Address, Resume
                    0x55 => State::MatchRom(0),
                    _ => State::Idle, // Search ROM and the rest: not modelled
                };
                tx
            }
            State::SendRom(n) => {
                self.state = if n == 7 { State::FuncCmd } else { State::SendRom(n + 1) };
                tx & self.rom[n]
            }
            State::MatchRom(n) => {
                self.state = if tx != self.rom[n] {
                    State::Idle
                } else if n == 7 {
                    State::FuncCmd
                } else {
                    State::MatchRom(n + 1)
                };
                tx
            }
            State::FuncCmd => {
                self.state = match tx {
                    0x69 | 0x6c | 0x48 | 0xb8 | 0x6a => State::Addr(tx),
                    _ => State::Idle,
                };
                tx
            }
            State::Addr(cmd) => {
                if self.log {
                    eprintln!("1w: function {cmd:02x} at {tx:02x}");
                }
                self.state = match cmd {
                    0x69 => State::Reading(tx),
                    0x6c => State::Writing(tx),
                    _ => State::Idle, // copy, recall and lock: the EEPROM is the shadow here
                };
                tx
            }
            State::Reading(a) => {
                self.state = State::Reading(a.wrapping_add(1));
                tx & self.mem[a as usize]
            }
            State::Writing(a) => {
                if writable(a) {
                    self.mem[a as usize] = tx;
                }
                self.state = State::Writing(a.wrapping_add(1));
                tx
            }
        }
    }
}

impl Default for Ds2761 {
    fn default() -> Self {
        Self::new()
    }
}

/// what Write Data may change: protection, status, the special feature register, the
/// accumulated current, the EEPROM blocks (through their shadow) and the SRAM
fn writable(a: u8) -> bool {
    matches!(a, 0x00 | 0x01 | 0x08 | 0x10 | 0x11 | 0x20..=0x3f | 0x80..=0x8f)
}

/// Dallas/Maxim CRC-8 (x^8 + x^5 + x^4 + 1), as on a ROM ID.
pub fn crc8(b: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &x in b {
        let mut v = x;
        for _ in 0..8 {
            let mix = (crc ^ v) & 1;
            crc >>= 1;
            if mix != 0 {
                crc ^= 0x8c;
            }
            v >>= 1;
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_rom_and_voltage() {
        let mut m = Ds1wm::new(2, Some(Ds2761::new()));
        m.write(0, 1);
        assert_eq!(m.read(4) & 3, PD as u32); // presence: PD without PDR
        m.write(2, 0x33);
        let rom: Vec<u8> = (0..8)
            .map(|_| {
                m.write(2, 0xff);
                m.read(2) as u8
            })
            .collect();
        assert_eq!(rom[0], 0x30);
        assert_eq!(crc8(&rom), 0);
        m.write(0, 1);
        for b in [0xcc, 0x69, 0x0c] {
            m.write(2, b);
        }
        m.write(2, 0xff);
        let hi = m.read(2);
        m.write(2, 0xff);
        let lo = m.read(2);
        let mv = (((hi << 8) | lo) >> 5) * 488 / 100;
        assert!((3890..=3900).contains(&mv), "{mv}");
    }
}
