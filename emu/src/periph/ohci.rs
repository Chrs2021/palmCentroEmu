//! The PXA27x USB host controller: an OHCI (rev 1.0) at 0x4C000000 plus the PXA's own registers
//! (UHCSTAT, UHCHR, UHCHIE, UHCHIT), with a root hub of three ports, on interrupt 3 (USBH1). On the Centro the
//! Qualcomm radio (an MSM6500) hangs off port 1 and carries packet data and diagnostics.
//!
//! The controller walks the guest's endpoint descriptors and transfer descriptors in RAM once a
//! millisecond frame (on the OS timer). Each general TD moves in one go, not packet by packet;
//! isochronous TDs are not supported. `PALM_USB_LOG=1` logs the transfers.

use super::ic::Ic;
use crate::soc::RAM_BASE;

/// USB host 1, the OHCI interrupt (2 is USBH2, the PXA's own UHCHIT sources)
pub const I_USBH1: u8 = 3;
/// one millisecond of the 3.25 MHz OS timer
const FRAME_TICKS: u32 = 3250;

const NDP: u32 = 3;

// HcInterruptStatus bits
const WDH: u32 = 1 << 1;
const SF: u32 = 1 << 2;
const RD: u32 = 1 << 3;
const RHSC: u32 = 1 << 6;
const MIE: u32 = 1 << 31;

// TD condition codes
const CC_NOERROR: u32 = 0;
const CC_STALL: u32 = 4;
const CC_DEVNOTRESP: u32 = 5;
const CC_DATAUNDERRUN: u32 = 9;

/// A control request's setup packet.
#[derive(Clone, Copy, Debug)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

/// What the attached device does with a transfer.
pub enum Xfer {
    /// done; for IN, the bytes sent
    Ok(Vec<u8>),
    /// not ready (an IN with nothing to send); the TD stays on the ED for a later frame
    Nak,
    Stall,
}

/// A device on a root hub port, past the standard requests the port handles itself
/// (the address and the control stages).
pub trait UsbDevice {
    /// A control request on endpoint 0: the IN data (cut to wLength by the caller), or a stall.
    /// `data` holds an OUT stage's bytes.
    fn control(&mut self, setup: Setup, data: &[u8]) -> Option<Vec<u8>>;
    /// IN on a bulk or interrupt endpoint, at most `max` bytes.
    fn input(&mut self, ep: u8, max: usize) -> Xfer;
    /// OUT on a bulk or interrupt endpoint.
    fn output(&mut self, ep: u8, data: &[u8]) -> Xfer;
    /// The device was reset by its port.
    fn reset(&mut self) {}
    /// Whether it has something to send and would signal remote wakeup on a suspended bus.
    fn wants_wakeup(&mut self) -> bool {
        false
    }
    /// Whether it is attached (connected to the bus) now.
    fn attached(&self) -> bool {
        true
    }
}

/// A device's endpoint 0 state: the address, and a control transfer in progress.
struct Port {
    status: u32,
    dev: Option<Box<dyn UsbDevice>>,
    address: u8,
    pending_address: Option<u8>,
    setup: Option<Setup>,
    /// IN data still to send in the data stage
    ctl_in: Vec<u8>,
    ctl_in_pos: usize,
    /// OUT data gathered in the data stage
    ctl_out: Vec<u8>,
    ctl_stalled: bool,
    was_attached: bool,
}

impl Port {
    fn new() -> Port {
        Port { status: 0, dev: None, address: 0, pending_address: None, setup: None, ctl_in: Vec::new(), ctl_in_pos: 0, ctl_out: Vec::new(), ctl_stalled: false, was_attached: false }
    }
}

// port status bits
const CCS: u32 = 1 << 0;
const PES: u32 = 1 << 1;
const PSS: u32 = 1 << 2;
const PRS: u32 = 1 << 4;
const PPS: u32 = 1 << 8;
const CSC: u32 = 1 << 16;
const PESC: u32 = 1 << 17;
const PSSC: u32 = 1 << 18;
const PRSC: u32 = 1 << 20;

pub struct Ohci {
    control: u32,
    command: u32,
    int_status: u32,
    int_enable: u32,
    hcca: u32,
    control_head: u32,
    control_current: u32,
    bulk_head: u32,
    bulk_current: u32,
    done_head: u32,
    fm_interval: u32,
    fm_number: u32,
    periodic_start: u32,
    ls_threshold: u32,
    rh_a: u32,
    rh_b: u32,
    rh_status: u32,
    ports: [Port; NDP as usize],
    /// the PXA registers
    uhcstat: u32,
    uhchr: u32,
    uhchie: u32,
    uhchit: u32,
    next_frame: u32,
    /// frames left before the done queue may be written back (the TDs' DI)
    done_delay: u32,
    log: bool,
}

impl Ohci {
    pub fn new() -> Ohci {
        let mut o = Ohci {
            control: 0,
            command: 0,
            int_status: 0,
            int_enable: 0,
            hcca: 0,
            control_head: 0,
            control_current: 0,
            bulk_head: 0,
            bulk_current: 0,
            done_head: 0,
            fm_interval: 0x2edf,
            fm_number: 0,
            periodic_start: 0,
            ls_threshold: 0x628,
            rh_a: 0x0200_0000 | NDP,
            rh_b: 0,
            rh_status: 0,
            ports: [Port::new(), Port::new(), Port::new()],
            uhcstat: 0,
            uhchr: 0,
            uhchie: 0,
            uhchit: 0,
            next_frame: 0,
            done_delay: 7,
            log: std::env::var("PALM_USB_LOG").is_ok(),
        };
        o.hc_reset();
        o
    }

    /// Plug a device into a root hub port (1-based).
    pub fn attach(&mut self, port: usize, dev: Box<dyn UsbDevice>) {
        self.ports[port - 1].dev = Some(dev);
    }

    pub fn device_mut(&mut self, port: usize) -> Option<&mut Box<dyn UsbDevice>> {
        self.ports[port - 1].dev.as_mut()
    }

    /// The whole core and its root hub back to reset: a full host reset, or the power lost in
    /// the PXA's sleep mode (the USB host is off; the driver sets it up again on resume).
    pub fn full_reset(&mut self) {
        self.hc_reset();
        self.rh_status = 0;
        self.uhchr = 0;
        self.uhchie = 0;
        self.uhcstat = 0;
        for p in self.ports.iter_mut() {
            p.status = 0;
            p.was_attached = false;
            p.address = 0;
            p.pending_address = None;
            p.setup = None;
            if let Some(d) = p.dev.as_mut() {
                d.reset();
            }
        }
    }

    fn hc_reset(&mut self) {
        self.control = 0;
        self.int_status = 0;
        self.int_enable = 0;
        self.hcca = 0;
        self.control_head = 0;
        self.bulk_head = 0;
        self.done_head = 0;
        self.fm_interval = 0x2edf;
        self.fm_number = 0;
        self.periodic_start = 0;
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            0x00 => 0x10,
            0x04 => self.control,
            0x08 => self.command,
            0x0c => self.int_status,
            0x10 | 0x14 => self.int_enable,
            0x18 => self.hcca,
            0x1c => 0,
            0x20 => self.control_head,
            0x24 => self.control_current,
            0x28 => self.bulk_head,
            0x2c => self.bulk_current,
            0x30 => self.done_head,
            0x34 => self.fm_interval,
            0x38 => (self.fm_interval & 0x3fff) / 2 | (self.fm_interval & 0x8000_0000),
            0x3c => self.fm_number & 0xffff,
            0x40 => self.periodic_start,
            0x44 => self.ls_threshold,
            0x48 => self.rh_a,
            0x4c => self.rh_b,
            0x50 => self.rh_status,
            0x54 | 0x58 | 0x5c => {
                let i = ((off - 0x54) / 4) as usize;
                self.ports[i].status
            }
            0x60 => self.uhcstat,
            0x64 => self.uhchr,
            0x68 => self.uhchie,
            0x6c => self.uhchit,
            _ => 0,
        }
    }

    pub fn write(&mut self, ic: &mut Ic, off: u32, val: u32) {
        if self.log && !matches!(off, 0x08 | 0x0c) {
            eprintln!("usb: reg {off:02x} <- {val:08x}");
        }
        match off {
            0x04 => {
                self.control = val & 0x7ff;
            }
            0x08 => {
                if val & 1 != 0 {
                    self.hc_reset();
                }
                self.command |= val & 0x6;
            }
            0x0c => self.int_status &= !val,
            0x10 => self.int_enable |= val,
            0x14 => self.int_enable &= !val,
            0x18 => self.hcca = val & !0xff,
            0x20 => self.control_head = val & !0xf,
            0x24 => self.control_current = val & !0xf,
            0x28 => self.bulk_head = val & !0xf,
            0x2c => self.bulk_current = val & !0xf,
            0x34 => self.fm_interval = val,
            0x3c => self.fm_number = val & 0xffff,
            0x40 => self.periodic_start = val & 0x3fff,
            0x44 => self.ls_threshold = val & 0xfff,
            0x48 => self.rh_a = (val & 0xff00_1f00) | NDP,
            0x4c => self.rh_b = val,
            0x50 => {
                if val & (1 << 16) != 0 {
                    // SetGlobalPower
                    for p in self.ports.iter_mut() {
                        p.status |= PPS;
                    }
                }
                if val & 1 != 0 {
                    for p in self.ports.iter_mut() {
                        p.status &= !(PPS | PES | CCS);
                    }
                }
                self.rh_status &= !(val & (1 << 17));
            }
            0x54 | 0x58 | 0x5c => {
                let i = ((off - 0x54) / 4) as usize;
                self.port_write(i, val);
            }
            0x60 => self.uhcstat &= !val,
            0x64 => {
                // FHR (full host reset) and FSBIR (system bus reset) reset the whole core, the
                // root hub included: attached devices disconnect and are found again once their
                // port has power, and the driver enumerates them anew
                if val & 0x3 != 0 {
                    self.full_reset();
                }
                self.uhchr = val & !0x3; // the resets finish at once
            }
            0x68 => self.uhchie = val,
            0x6c => self.uhchit = val,
            _ => {}
        }
        self.update_irq(ic);
    }

    fn port_write(&mut self, i: usize, val: u32) {
        let p = &mut self.ports[i];
        p.status &= !(val & 0x001f_0000);
        if val & (1 << 0) != 0 {
            p.status &= !PES;
        }
        if val & (1 << 1) != 0 && p.status & CCS != 0 {
            p.status |= PES;
        }
        if val & (1 << 2) != 0 && p.status & CCS != 0 {
            p.status |= PSS;
        }
        if val & (1 << 3) != 0 && p.status & PSS != 0 {
            p.status = (p.status & !PSS) | PSSC;
        }
        if val & (1 << 4) != 0 && p.status & CCS != 0 {
            // SetPortReset: done by the next frame
            p.status |= PRS;
        }
        if val & (1 << 8) != 0 {
            p.status |= PPS;
        }
        if val & (1 << 9) != 0 {
            p.status &= !(PPS | PES | CCS);
            p.was_attached = false;
        }
    }

    fn update_irq(&mut self, ic: &mut Ic) {
        let pend = self.int_status & self.int_enable & 0x7fff_ffff;
        ic.set(I_USBH1, self.int_enable & MIE != 0 && pend != 0);
    }

    /// Frame timing, from the OS timer.
    pub fn periodic(&mut self, ram: &mut [u8], ic: &mut Ic, oscr: u32) {
        if (oscr.wrapping_sub(self.next_frame) as i32) < 0 {
            return;
        }
        self.next_frame = oscr.wrapping_add(FRAME_TICKS);
        let connect_change = self.root_hub();
        if (self.control >> 6) & 3 == 3 {
            let data = self.ports.iter_mut().any(|p| p.status & PES != 0 && p.dev.as_mut().is_some_and(|d| d.wants_wakeup()));
            if connect_change || data {
                self.remote_wakeup();
            }
        }
        // frames run while operational, and also while the guest has the bus suspended: Palm's
        // USB core suspends the idle bus and leaves the radio to wake it, which a real radio does
        // with remote wakeup when it has something to say; here the bus simply keeps running
        // only an operational controller touches memory: suspended, the driver may free the
        // TDs it had queued (the radio driver does, and an access then corrupts the heap)
        if (self.control >> 6) & 3 == 2 {
            self.frame(ram);
        }
        self.update_irq(ic);
    }

    /// Resume signalling from the bus (a device connected, or one with data, on a suspended
    /// bus): Resume Detected. The controller leaves USBSUSPEND; Palm's driver answers RD by
    /// ORing USBOPERATIONAL (0x80) into HcControl after the resume time, which only works if the
    /// state then reads 0, so it reads 0 (no frames run meanwhile, as in USBRESUME).
    fn remote_wakeup(&mut self) {
        if self.log {
            eprintln!("usb: remote wakeup");
        }
        self.control &= !0xc0;
        self.int_status |= RD;
    }

    /// Port power, connects, resets; returns whether a connect or disconnect happened.
    fn root_hub(&mut self) -> bool {
        let no_switching = self.rh_a & (1 << 9) != 0;
        let mut change = false;
        let mut connect_change = false;
        for p in self.ports.iter_mut() {
            if no_switching {
                p.status |= PPS;
            }
            let att = p.status & PPS != 0 && p.dev.as_ref().is_some_and(|d| d.attached());
            if att != p.was_attached {
                p.was_attached = att;
                connect_change = true;
                if att {
                    p.status |= CCS | CSC;
                } else {
                    if p.status & PES != 0 {
                        p.status |= PESC;
                    }
                    p.status = (p.status & !(CCS | PES | PSS)) | CSC;
                }
            }
            if p.status & PRS != 0 {
                p.status = (p.status & !PRS) | PRSC | PES;
                p.address = 0;
                p.pending_address = None;
                p.setup = None;
                if let Some(d) = p.dev.as_mut() {
                    d.reset();
                }
            }
            if p.status & 0x001f_0000 != 0 {
                change = true;
            }
        }
        if change {
            if self.log && self.int_status & RHSC == 0 {
                let st: Vec<String> = self.ports.iter().map(|p| format!("{:08x}", p.status)).collect();
                eprintln!("usb: root hub change, ports {}", st.join(" "));
            }
            self.int_status |= RHSC;
        }
        connect_change
    }

    fn frame(&mut self, ram: &mut [u8]) {
        self.fm_number = (self.fm_number + 1) & 0xffff;
        if self.hcca != 0 {
            w16(ram, self.hcca + 0x80, self.fm_number as u16);
            w16(ram, self.hcca + 0x82, 0);
        }
        self.int_status |= SF;
        // periodic (interrupt) list for this frame
        if self.control & (1 << 2) != 0 && self.hcca != 0 {
            let ed = r32(ram, self.hcca + (self.fm_number & 31) * 4);
            self.walk(ram, ed, true);
        }
        if self.control & (1 << 4) != 0 && self.command & 2 != 0 {
            let busy = self.walk(ram, self.control_head, false);
            if !busy {
                self.command &= !2;
            }
        }
        if self.control & (1 << 5) != 0 && self.command & 4 != 0 {
            let busy = self.walk(ram, self.bulk_head, false);
            if !busy {
                self.command &= !4;
            }
        }
        // the done queue
        if self.done_delay > 0 && self.done_delay != 7 {
            self.done_delay -= 1;
        }
        if self.done_head != 0 && self.int_status & WDH == 0 && (self.done_delay == 0 || self.done_delay == 7) && self.hcca != 0 {
            let other = self.int_status & self.int_enable & !WDH & 0x7fff_ffff != 0;
            w32(ram, self.hcca + 0x84, self.done_head | other as u32);
            self.done_head = 0;
            self.done_delay = 7;
            self.int_status |= WDH;
        }
    }

    /// Process a list of EDs; returns whether any still holds TDs.
    fn walk(&mut self, ram: &mut [u8], mut ed: u32, periodic: bool) -> bool {
        let mut busy = false;
        let mut guard = 0;
        while ed != 0 && guard < 256 {
            guard += 1;
            let flags = r32(ram, ed);
            let skip = flags & (1 << 14) != 0;
            let iso = flags & (1 << 15) != 0;
            if !skip && !iso {
                if self.service_ed(ram, ed, periodic) {
                    busy = true;
                }
            }
            ed = r32(ram, ed + 12) & !0xf;
        }
        busy
    }

    /// Run the TDs on one ED until it empties, halts or NAKs. Returns whether TDs remain.
    fn service_ed(&mut self, ram: &mut [u8], ed: u32, periodic: bool) -> bool {
        let mut n = 0;
        loop {
            let flags = r32(ram, ed);
            let tail = r32(ram, ed + 4) & !0xf;
            let headw = r32(ram, ed + 8);
            let head = headw & !0xf;
            if headw & 1 != 0 || head == tail {
                return false;
            }
            if n >= 16 || (periodic && n >= 1) {
                return true;
            }
            n += 1;
            let fa = (flags & 0x7f) as u8;
            let en = ((flags >> 7) & 0xf) as u8;
            let mps = ((flags >> 16) & 0x7ff).max(1) as usize;
            let td0 = r32(ram, head);
            let cbp = r32(ram, head + 4);
            let next = r32(ram, head + 8) & !0xf;
            let be = r32(ram, head + 12);
            let dp = (flags >> 11) & 3;
            let pid = if dp == 1 || dp == 2 { dp } else { (td0 >> 19) & 3 };
            let len = buf_len(cbp, be);
            let rounding = td0 & (1 << 18) != 0;
            let carry = headw & 2 != 0;
            let mut toggle = if td0 & (1 << 25) != 0 { td0 & (1 << 24) != 0 } else { carry };
            // find the device by address
            let port = self.ports.iter().position(|p| p.status & PES != 0 && p.address == fa && p.dev.is_some());
            let (cc, done_bytes) = match port {
                None => (CC_DEVNOTRESP, 0),
                Some(pi) => {
                    let out = if pid != 2 { read_buf(ram, cbp, be, len) } else { Vec::new() };
                    let r = self.transfer(pi, en, pid, &out, len);
                    match r {
                        Xfer::Nak => return true,
                        Xfer::Stall => (CC_STALL, 0),
                        Xfer::Ok(data) => {
                            if pid == 2 {
                                let k = data.len().min(len);
                                write_buf(ram, cbp, be, &data[..k]);
                                if k < len && !rounding {
                                    (CC_DATAUNDERRUN, k)
                                } else {
                                    (CC_NOERROR, k)
                                }
                            } else {
                                (CC_NOERROR, len)
                            }
                        }
                    }
                }
            };
            if self.log {
                let dir = ["SETUP", "OUT", "IN", "?"][pid as usize];
                eprintln!("usb: ed {ed:08x} dev {fa} ep {en} {dir} len {len} -> cc {cc} n {done_bytes}");
            }
            let packets = if done_bytes == 0 { 1 } else { done_bytes.div_ceil(mps) };
            if cc == CC_NOERROR || cc == CC_DATAUNDERRUN {
                if packets % 2 == 1 {
                    toggle = !toggle;
                }
            }
            // the TD retires: condition code, current buffer pointer, new toggle
            let new_cbp = if cc == CC_NOERROR && done_bytes >= len { 0 } else { advance(cbp, be, done_bytes) };
            let td0n = (td0 & 0x00ff_ffff & !(3 << 24)) | (cc << 28) | (0b10 << 24) | ((toggle as u32) << 24);
            w32(ram, head, td0n);
            w32(ram, head + 4, if len == 0 { 0 } else { new_cbp });
            w32(ram, head + 8, self.done_head);
            self.done_head = head;
            let di = (td0 >> 21) & 7;
            if di != 7 && (self.done_delay == 7 || di < self.done_delay) {
                self.done_delay = di;
            }
            let halt = cc != CC_NOERROR;
            w32(ram, ed + 8, next | ((toggle as u32) << 1) | halt as u32);
            if halt {
                return false;
            }
        }
    }

    /// One TD's worth to a device: control stages on endpoint 0, else the device's own.
    fn transfer(&mut self, pi: usize, ep: u8, pid: u32, out: &[u8], len: usize) -> Xfer {
        let p = &mut self.ports[pi];
        let dev = p.dev.as_mut().unwrap();
        if ep != 0 {
            return match pid {
                2 => dev.input(ep, len),
                _ => dev.output(ep, out),
            };
        }
        match pid {
            0 => {
                if out.len() < 8 {
                    return Xfer::Stall;
                }
                let s = Setup {
                    request_type: out[0],
                    request: out[1],
                    value: u16::from_le_bytes([out[2], out[3]]),
                    index: u16::from_le_bytes([out[4], out[5]]),
                    length: u16::from_le_bytes([out[6], out[7]]),
                };
                p.setup = Some(s);
                p.ctl_out.clear();
                p.ctl_in.clear();
                p.ctl_in_pos = 0;
                p.ctl_stalled = false;
                if self.log {
                    eprintln!("usb: setup {:02x} {:02x} {:04x} {:04x} {:04x}", s.request_type, s.request, s.value, s.index, s.length);
                }
                if s.request_type & 0x80 != 0 || s.length == 0 {
                    // run it now: IN data to hand out, or a no-data request
                    match Self::run_control(p, s, &[]) {
                        Some(mut d) => {
                            d.truncate(s.length as usize);
                            p.ctl_in = d;
                        }
                        None => p.ctl_stalled = true,
                    }
                }
                Xfer::Ok(Vec::new())
            }
            2 => {
                let Some(s) = p.setup else { return Xfer::Stall };
                if p.ctl_stalled {
                    return Xfer::Stall;
                }
                if s.request_type & 0x80 != 0 && len > 0 {
                    // data stage
                    let end = (p.ctl_in_pos + len).min(p.ctl_in.len());
                    let d = p.ctl_in[p.ctl_in_pos..end].to_vec();
                    p.ctl_in_pos = end;
                    Xfer::Ok(d)
                } else {
                    // status stage of an OUT or no-data request
                    if s.request_type & 0x80 == 0 && s.length > 0 {
                        let data = std::mem::take(&mut p.ctl_out);
                        if Self::run_control(p, s, &data).is_none() {
                            return Xfer::Stall;
                        }
                    }
                    if let Some(a) = p.pending_address.take() {
                        p.address = a;
                    }
                    p.setup = None;
                    Xfer::Ok(Vec::new())
                }
            }
            _ => {
                let Some(s) = p.setup else { return Xfer::Stall };
                if p.ctl_stalled {
                    return Xfer::Stall;
                }
                if s.request_type & 0x80 == 0 {
                    p.ctl_out.extend_from_slice(out);
                } else {
                    // status stage of an IN request
                    p.setup = None;
                }
                Xfer::Ok(Vec::new())
            }
        }
    }

    /// The requests the port answers itself (the address), the rest go to the device.
    fn run_control(p: &mut Port, s: Setup, data: &[u8]) -> Option<Vec<u8>> {
        if s.request_type == 0x00 && s.request == 5 {
            p.pending_address = Some((s.value & 0x7f) as u8);
            return Some(Vec::new());
        }
        p.dev.as_mut()?.control(s, data)
    }
}

impl Default for Ohci {
    fn default() -> Self {
        Self::new()
    }
}

fn buf_len(cbp: u32, be: u32) -> usize {
    if cbp == 0 {
        return 0;
    }
    if (cbp ^ be) & !0xfff == 0 {
        (be.wrapping_sub(cbp) as usize) + 1
    } else {
        // crosses into the page of BE
        (0x1000 - (cbp & 0xfff) as usize) + (be & 0xfff) as usize + 1
    }
}

/// The physical address of byte `i` of a TD buffer.
fn buf_addr(cbp: u32, be: u32, i: usize) -> u32 {
    let first = 0x1000 - (cbp & 0xfff) as usize;
    if (cbp ^ be) & !0xfff == 0 || i < first {
        cbp + i as u32
    } else {
        (be & !0xfff) + (i - first) as u32
    }
}

fn advance(cbp: u32, be: u32, n: usize) -> u32 {
    buf_addr(cbp, be, n)
}

fn ram_index(ram: &[u8], pa: u32) -> Option<usize> {
    let off = pa.wrapping_sub(RAM_BASE) as usize;
    (off < 2 * ram.len()).then(|| off % ram.len())
}

fn r32(ram: &[u8], pa: u32) -> u32 {
    match ram_index(ram, pa) {
        Some(i) if i + 4 <= ram.len() => u32::from_le_bytes(ram[i..i + 4].try_into().unwrap()),
        _ => 0,
    }
}

fn w32(ram: &mut [u8], pa: u32, v: u32) {
    if let Some(i) = ram_index(ram, pa) {
        if i + 4 <= ram.len() {
            ram[i..i + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn w16(ram: &mut [u8], pa: u32, v: u16) {
    if let Some(i) = ram_index(ram, pa) {
        if i + 2 <= ram.len() {
            ram[i..i + 2].copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn read_buf(ram: &[u8], cbp: u32, be: u32, len: usize) -> Vec<u8> {
    (0..len).map(|i| ram_index(ram, buf_addr(cbp, be, i)).map(|j| ram[j]).unwrap_or(0)).collect()
}

fn write_buf(ram: &mut [u8], cbp: u32, be: u32, data: &[u8]) {
    for (i, &b) in data.iter().enumerate() {
        if let Some(j) = ram_index(ram, buf_addr(cbp, be, i)) {
            ram[j] = b;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo(Vec<u8>);
    impl UsbDevice for Echo {
        fn control(&mut self, s: Setup, _: &[u8]) -> Option<Vec<u8>> {
            (s.request == 6).then(|| vec![18, 1, 0, 2, 0, 0, 0, 64, 0xc6, 5, 0x97, 0x31, 0, 0, 0, 0, 0, 1])
        }
        fn input(&mut self, _: u8, max: usize) -> Xfer {
            if self.0.is_empty() {
                Xfer::Nak
            } else {
                let n = max.min(self.0.len());
                Xfer::Ok(self.0.drain(..n).collect())
            }
        }
        fn output(&mut self, _: u8, d: &[u8]) -> Xfer {
            self.0.extend_from_slice(d);
            Xfer::Ok(Vec::new())
        }
    }

    #[test]
    fn page_crossing_buffers() {
        assert_eq!(buf_len(0xa000_0ff0, 0xa000_100f), 0x20);
        assert_eq!(buf_addr(0xa000_0ff0, 0xa000_300f, 0x10), 0xa000_3000);
        assert_eq!(buf_len(0, 0), 0);
    }

    #[test]
    fn get_descriptor_and_bulk_echo() {
        let mut ram = vec![0u8; 0x10000];
        let mut ic = Ic::default();
        let mut o = Ohci::new();
        o.attach(1, Box::new(Echo(Vec::new())));
        let b = RAM_BASE;
        o.write(&mut ic, 0x18, b + 0x1000); // HCCA
        o.write(&mut ic, 0x54, 1 << 8); // port power
        o.periodic(&mut ram, &mut ic, 0);
        o.write(&mut ic, 0x54, 1 << 4); // port reset
        o.periodic(&mut ram, &mut ic, FRAME_TICKS);
        assert_eq!(o.read(0x54) & (CCS | PES), CCS | PES);
        // control ED, dev 0 ep 0, mps 64: SETUP, IN 18, OUT status
        let ed = b + 0x2000;
        let (t1, t2, t3, t4) = (b + 0x2100, b + 0x2110, b + 0x2120, b + 0x2130);
        let setup = b + 0x3000;
        ram[0x3000..0x3008].copy_from_slice(&[0x80, 6, 0, 1, 0, 0, 18, 0]);
        let w = |ram: &mut Vec<u8>, a: u32, v: u32| w32(ram, a, v);
        w(&mut ram, ed, 64 << 16);
        w(&mut ram, ed + 4, t4);
        w(&mut ram, ed + 8, t1);
        w(&mut ram, t1, (0b10 << 24) | (7 << 21));
        w(&mut ram, t1 + 4, setup);
        w(&mut ram, t1 + 8, t2);
        w(&mut ram, t1 + 12, setup + 7);
        w(&mut ram, t2, (0b11 << 24) | (2 << 19) | (1 << 18) | (7 << 21));
        w(&mut ram, t2 + 4, b + 0x3100);
        w(&mut ram, t2 + 8, t3);
        w(&mut ram, t2 + 12, b + 0x3100 + 63);
        w(&mut ram, t3, (0b11 << 24) | (1 << 19));
        w(&mut ram, t3 + 8, t4);
        o.write(&mut ic, 0x20, ed);
        o.write(&mut ic, 0x04, (2 << 6) | (1 << 4));
        o.write(&mut ic, 0x08, 2);
        o.periodic(&mut ram, &mut ic, 2 * FRAME_TICKS);
        assert_eq!(&ram[0x3108..0x310c], &[0xc6, 5, 0x97, 0x31]);
        assert_eq!(r32(&ram, ed + 8) & !0xf, t4);
        assert_eq!(r32(&ram, b + 0x1084) & !0xf, t3);
        assert_eq!(r32(&ram, t2) >> 28, 0);
    }
}
