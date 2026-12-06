//! The smaller PXA27x blocks, ported from uARM: I2C (pxa_I2C.c), SSP (pxa_SSP.c), I2S
//! (pxa_I2S.c), the USB device controller's registers (pxa270_UDC.c), the memory controller
//! (pxa_MemCtrl.c), the clock and power managers (pxa_PwrClk.c), PWM (pxa_PWM.c) and the
//! internal memory controller (pxa270_IMC.c).

use super::dma::DmaReq;
use super::ic::Ic;

// ---------------------------------------------------------------- I2C

/// Something on an I2C bus. Answers are ORed across devices, as on the wire.
pub trait I2cDevice {
    fn start(&mut self, _restart: bool) {}
    fn stop(&mut self) {}
    /// a byte from the master; true = ACK
    fn tx(&mut self, _byte: u8) -> bool {
        false
    }
    /// a byte to the master
    fn rx(&mut self, _will_ack: bool) -> u8 {
        0
    }
}

pub struct I2c {
    irq_line: u8,
    icr: u32,
    isr: u32,
    db: u32,
    isa: u32,
    wait_for_addr: bool,
    latent_busy: bool,
    pub devices: Vec<Box<dyn I2cDevice>>,
}

impl I2c {
    pub fn new(irq_line: u8) -> I2c {
        I2c { irq_line, icr: 0, isr: 0x40, db: 0, isa: 0, wait_for_addr: false, latent_busy: false, devices: Vec::new() }
    }

    fn irq(&self, ic: &mut Ic) {
        let mut e = self.isr & 0x6f0;
        for (ie, bit) in [(0x2000, 9), (0x1000, 5), (0x0800, 4), (0x0400, 10), (0x0200, 7), (0x0100, 6)] {
            if self.icr & ie == 0 {
                e &= !(1 << bit);
            }
        }
        ic.set(self.irq_line, e != 0);
    }

    fn act_tx(&mut self, b: u8) -> bool {
        let mut ack = false;
        for d in self.devices.iter_mut() {
            ack |= d.tx(b);
        }
        ack
    }

    fn act_stop(&mut self) {
        for d in self.devices.iter_mut() {
            d.stop();
        }
    }

    fn cr_write(&mut self, val: u32) {
        let diff = self.icr ^ val;
        self.icr = val;
        if val & 0x40 == 0 {
            return;
        }
        if val & diff & 0x01 != 0 {
            let restart = self.isr & 4 != 0;
            for d in self.devices.iter_mut() {
                d.start(restart);
            }
            self.wait_for_addr = true;
            self.isr |= 0x4;
        }
        if val & 0x08 != 0 {
            if self.wait_for_addr {
                self.isr = (self.isr & !1) | (self.db & 1);
                let ack = self.act_tx(self.db as u8);
                self.isr = (self.isr & !2) | if ack { 0 } else { 2 };
                self.wait_for_addr = false;
                self.isr |= 0x40;
            } else if self.isr & 1 == 0 {
                let ack = self.act_tx(self.db as u8);
                self.isr = (self.isr & !2) | if ack { 0 } else { 2 };
                self.isr |= 0x40;
            } else {
                let will_ack = self.icr & 4 == 0;
                let mut b = 0u8;
                for d in self.devices.iter_mut() {
                    b |= d.rx(will_ack);
                }
                self.db = b as u32;
                self.isr |= 0x80;
                self.isr &= !2;
                if self.icr & 4 != 0 {
                    self.isr |= 2;
                }
            }
            if val & 2 != 0 {
                self.act_stop();
                self.isr &= !1;
                self.latent_busy = true;
            }
            self.icr &= !8;
        }
        if val & 0x10 != 0 {
            self.act_stop();
            self.isr &= !1;
            self.latent_busy = true;
        }
    }

    pub fn read(&mut self, ic: &mut Ic, off: u32) -> Option<u32> {
        if (off >> 2) & 1 != 0 {
            return None;
        }
        let v = match off >> 3 {
            0 => 0x03,
            1 => {
                self.irq(ic);
                self.db
            }
            2 => self.icr,
            3 => self.isr,
            4 => self.isa,
            _ => return None,
        };
        Some(v)
    }

    pub fn write(&mut self, ic: &mut Ic, off: u32, val: u32) -> bool {
        if (off >> 2) & 1 != 0 {
            return false;
        }
        if self.latent_busy {
            self.isr &= !4;
            self.latent_busy = false;
        }
        match off >> 3 {
            0 => return false,
            1 => {
                self.isr &= !0x40;
                self.db = val;
            }
            2 => self.cr_write(val),
            3 => self.isr &= !(val & 0x6f0),
            4 => self.isa = val & 0x7f,
            _ => return false,
        }
        self.irq(ic);
        true
    }
}

// ---------------------------------------------------------------- SSP

/// Something on an SSP port: gets each word sent, answers one (ORed across clients).
pub trait SspClient {
    fn xfer(&mut self, bits: u32, sent: u16) -> u16;
}

pub struct Ssp {
    irq_line: u8,
    dreq_base: usize,
    cr0: u32,
    cr1: u32,
    sr: u32,
    rx: Vec<u16>,
    tx: Vec<u16>,
    pub clients: Vec<Box<dyn SspClient>>,
}

impl Ssp {
    pub fn new(irq_line: u8, dreq_base: usize, req: &mut DmaReq, ic: &mut Ic) -> Ssp {
        let mut s = Ssp { irq_line, dreq_base, cr0: 0, cr1: 0, sr: 0, rx: Vec::new(), tx: Vec::new(), clients: Vec::new() };
        s.tx_sta(req, ic);
        s
    }

    fn irq(&self, ic: &mut Ic) {
        let irq = (self.sr & 0x40 != 0 && self.cr1 & 1 != 0) || (self.sr & 0x20 != 0 && self.cr1 & 2 != 0);
        ic.set(self.irq_line, irq);
    }

    fn rx_sta(&mut self, req: &mut DmaReq, ic: &mut Ic) {
        self.sr &= !0xf048;
        if !self.rx.is_empty() {
            self.sr |= 0x08;
        }
        self.sr |= ((self.rx.len() as u32).wrapping_sub(1) & 0x0f) << 12;
        if self.rx.len() as u32 > ((self.cr1 >> 10) & 0x0f) {
            self.sr |= 0x40;
        }
        req.set(self.dreq_base, self.sr & 0x40 != 0);
        self.irq(ic);
    }

    fn tx_sta(&mut self, req: &mut DmaReq, ic: &mut Ic) {
        self.sr &= !0x0f24;
        if self.tx.len() != 16 {
            self.sr |= 0x04;
        }
        self.sr |= (self.tx.len() as u32 & 0x0f) << 8;
        if self.tx.len() as u32 <= ((self.cr1 >> 6) & 0x0f) {
            self.sr |= 0x20;
        }
        req.set(self.dreq_base + if crate::compat() { 0 } else { 1 }, self.sr & 0x20 != 0);
        self.irq(ic);
    }

    pub fn read(&mut self, ic: &mut Ic, req: &mut DmaReq, off: u32) -> Option<u32> {
        Some(match off >> 2 {
            0 => self.cr0,
            1 => self.cr1,
            2 => self.sr,
            4 => {
                let v = if self.rx.is_empty() { 0 } else { self.rx.remove(0) };
                self.rx_sta(req, ic);
                v as u32
            }
            _ => return None,
        })
    }

    pub fn write(&mut self, ic: &mut Ic, req: &mut DmaReq, off: u32, val: u32) -> bool {
        match off >> 2 {
            0 => self.cr0 = val,
            1 => self.cr1 = val,
            2 => self.sr = (self.sr & !0x80) | (val & 0x80),
            4 => {
                if self.tx.len() < 16 {
                    self.sr |= 0x10;
                    self.tx.push(val as u16);
                    self.tx_sta(req, ic);
                }
            }
            _ => return false,
        }
        true
    }

    pub fn periodic(&mut self, ic: &mut Ic, req: &mut DmaReq) {
        if self.tx.is_empty() {
            self.sr &= !0x10;
            return;
        }
        let v = self.tx.remove(0);
        self.tx_sta(req, ic);
        let ret = if self.cr1 & 4 != 0 {
            v
        } else {
            let bits = 1 + (self.cr0 & 15);
            self.clients.iter_mut().fold(0, |a, c| a | c.xfer(bits, v))
        };
        if self.rx.len() == 16 {
            self.sr |= 0x80;
        } else {
            self.rx.push(ret);
            self.rx_sta(req, ic);
        }
    }
}

// ---------------------------------------------------------------- I2S

pub struct I2s {
    sacr0: u32,
    sasr0: u32,
    sacr1: u32,
    sadiv: u32,
    saimr: u32,
    tx: Vec<u32>,
    rx: Vec<u32>,
}

impl I2s {
    pub fn new() -> I2s {
        I2s { sacr0: 0x7700, sasr0: 1, sacr1: 0, sadiv: 0x1a, saimr: 0, tx: Vec::new(), rx: Vec::new() }
    }

    fn irq(&self, ic: &mut Ic) {
        ic.set(super::ic::I_I2S, self.sasr0 & self.saimr & 0x78 != 0);
    }

    fn tx_recalc(&mut self, ic: &mut Ic, req: &mut DmaReq) {
        self.sasr0 &= !0x0f09;
        self.sasr0 |= (self.tx.len() as u32 & 0x0f) << 8;
        if self.tx.len() != 16 {
            self.sasr0 |= 1;
        }
        if (self.tx.len() as u32) < ((self.sacr0 >> 8) & 0x0f) {
            self.sasr0 |= 8;
        }
        self.irq(ic);
        req.set(super::dma::CMR_I2S_TX, self.sasr0 & 8 != 0);
    }

    fn rx_recalc(&mut self, ic: &mut Ic, req: &mut DmaReq) {
        self.sasr0 &= !0xf012;
        self.sasr0 |= (self.rx.len() as u32 & 0x0f) << 12;
        if self.rx.is_empty() {
            self.sasr0 |= 2;
        }
        if self.rx.len() as u32 > ((self.sacr0 >> 12) & 0x0f) {
            self.sasr0 |= 0x10;
        }
        self.irq(ic);
        req.set(super::dma::CMR_I2S_RX, self.sasr0 & 0x10 != 0);
    }

    pub fn read(&mut self, ic: &mut Ic, req: &mut DmaReq, off: u32) -> Option<u32> {
        Some(match off >> 2 {
            0 => self.sacr0,
            1 => self.sacr1,
            3 => self.sasr0,
            5 => self.saimr,
            24 => self.sadiv,
            32 => {
                if self.rx.is_empty() {
                    return None;
                }
                let v = self.rx.remove(0);
                self.rx_recalc(ic, req);
                v
            }
            _ => return None,
        })
    }

    pub fn write(&mut self, ic: &mut Ic, req: &mut DmaReq, off: u32, val: u32) -> bool {
        match off >> 2 {
            0 => self.sacr0 = val & 0xff3d,
            1 => self.sacr1 = val & 0x39,
            5 => self.saimr = val & 0x78,
            6 => self.sasr0 &= !(val & 0x60),
            24 => self.sadiv = val & 0x7f,
            32 => {
                if self.tx.len() < 16 {
                    self.tx.push(val);
                    self.tx_recalc(ic, req);
                }
            }
            _ => return false,
        }
        true
    }

    pub fn periodic(&mut self, ic: &mut Ic, req: &mut DmaReq) {
        let mut v = 0;
        if self.sacr1 & 0x10 == 0 {
            if self.tx.is_empty() {
                self.sasr0 |= 0x20;
            } else {
                v = self.tx.remove(0);
            }
        }
        if self.sacr1 & 0x08 == 0 {
            if self.rx.len() < 16 {
                self.rx.push(v);
            } else {
                self.sasr0 |= 0x40;
            }
        }
        self.tx_recalc(ic, req);
        self.rx_recalc(ic, req);
    }
}

impl Default for I2s {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- USB device (registers only)

pub struct Udc {
    ccra: [u32; 24],
    csr: [u32; 24],
    bcr: [u32; 24],
    udccr: u32,
    udcicr: [u32; 2],
    udcisr: [u32; 2],
    otgicr: u32,
    otgisr: u32,
    up2ocr: u32,
    up3ocr: u32,
}

impl Udc {
    pub fn new() -> Udc {
        Udc { ccra: [0; 24], csr: [0; 24], bcr: [0; 24], udccr: 0, udcicr: [0; 2], udcisr: [0; 2], otgicr: 0, otgisr: 0, up2ocr: 0x0003_0000, up3ocr: 0 }
    }

    pub fn read(&self, off: u32) -> Option<u32> {
        let w = (off >> 2) as usize;
        Some(match off {
            0x100..=0x15f => self.csr[w - 0x40],
            0x200..=0x25f => self.bcr[w - 0x80],
            0x300..=0x35f => 0,
            0x404..=0x45f => self.ccra[w - 0x100],
            0x00 => self.udccr,
            0x04 => self.udcicr[0],
            0x08 => self.udcicr[1],
            0x0c => self.udcisr[0],
            0x10 => self.udcisr[1],
            0x14 => 0,
            0x18 => self.otgicr,
            0x1c => self.otgisr,
            0x20 => self.up2ocr,
            0x24 => self.up3ocr,
            _ => return None,
        })
    }

    pub fn write(&mut self, off: u32, val: u32) -> bool {
        let w = (off >> 2) as usize;
        match off {
            0x100..=0x15f => {
                let n = w - 0x40;
                self.csr[n] = if n == 0 {
                    ((self.csr[n] & 0x1ff) | (val & 0x20e)) & !(val & 0x191)
                } else {
                    ((self.csr[n] & 0x3d7) | (val & 0x1a8)) & !(val & 0x016)
                };
            }
            0x200..=0x25f | 0x300..=0x35f | 0x14 => {}
            0x404..=0x45f => self.ccra[w - 0x100] = val & 0x07ff_ffff,
            0x00 => self.udccr = ((self.udccr & 0x7001_1ffe) | (val & 0x8000_0001)) & !(val & 0x1c),
            0x04 => self.udcicr[0] = val,
            0x08 => self.udcicr[1] = val & 0xf800_ffff,
            0x0c => self.udcisr[0] = val,
            0x10 => self.udcisr[1] = val & 0xf800_ffff,
            0x18 => self.otgicr = val & 0x0103_03ff,
            0x1c => self.otgisr &= !(val & 0x0103_03ff),
            0x20 => self.up2ocr = val & 0x0703_07ff,
            0x24 => self.up3ocr = val & 3,
            _ => return false,
        }
        true
    }
}

impl Default for Udc {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- memory controller

pub struct MemCtrl {
    regs: [u32; 26],
}

impl MemCtrl {
    pub fn new() -> MemCtrl {
        let mut regs = [0u32; 26];
        regs[0] = 0x0b00_0b00; // MDCNFG
        regs[1] = 0x23ca_4fff; // MDREFR
        regs[2] = 0x7ff0_7ff0;
        regs[3] = 0x7ff0_7ff0;
        regs[4] = 0x7ff0_7ff0;
        regs[7] = 0x4004_4004; // SXCNFG
        regs[16] = 0x0022_0022; // MDMRS
        regs[18] = 0x0080_0234; // ARB_CNTRL
        regs[19] = 0x5555_5555;
        regs[20] = 0x5555_5555;
        regs[21] = 0x05;
        regs[23] = 0x5555_5555;
        regs[24] = 0x5555_5555;
        MemCtrl { regs }
    }

    pub fn read(&self, off: u32) -> Option<u32> {
        let w = (off >> 2) as usize;
        match w {
            6 | 9 => None,
            17 => Some(9), // BOOT_DEF: 16-bit boot memory
            0..=25 => Some(self.regs[w]),
            _ => None,
        }
    }

    pub fn write(&mut self, off: u32, val: u32) -> bool {
        let w = (off >> 2) as usize;
        let v = match w {
            6 | 9 | 17 => return false,
            18 => val & 0xff80_0fff,
            21 => val & 0x0f,
            25 => val & 0x313f,
            0..=24 => val,
            _ => return false,
        };
        self.regs[w] = v;
        true
    }
}

impl Default for MemCtrl {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- clocks and power

pub struct PwrClk {
    cccr: u32,
    cken: u32,
    oscc: u32,
    pmcr: u32,
    pssr: u32,
    pub pspr: u32,
    pub pwer: u32,
    prer: u32,
    pfer: u32,
    pedr: u32,
    pcfr: u32,
    pgsr: [u32; 4],
    pub rcsr: u32,
    pslr: u32,
    pstr: u32,
    pvcr: u32,
    pucr: u32,
    pkwr: u32,
    pksr: u32,
    pcmd: [u32; 32],
    turbo: bool,
    /// the guest asked to idle (CP14 c7 = 1) since this was last cleared
    pub idle: bool,
    /// the guest asked to sleep (CP14 c7 = 3): the machine waits for a wake-up, then resets
    pub sleep: bool,
}

impl PwrClk {
    pub fn new() -> PwrClk {
        PwrClk {
            cccr: 0x122,
            cken: 0x0001_79EF,
            oscc: 3,
            pmcr: 0,
            pssr: 0x20,
            pspr: 0,
            pwer: 3,
            prer: 3,
            pfer: 3,
            pedr: 0,
            pcfr: 0,
            pgsr: [0; 4],
            rcsr: 1,
            pslr: 0xcc00_0000,
            pstr: 0,
            pvcr: 0,
            pucr: 0,
            pkwr: 0,
            pksr: 0,
            pcmd: [0; 32],
            turbo: false,
            idle: false,
            sleep: false,
        }
    }

    pub fn clk_read(&self, off: u32) -> u32 {
        match off >> 2 {
            0 => self.cccr,
            1 => self.cken,
            2 => self.oscc,
            _ => 0,
        }
    }

    pub fn clk_write(&mut self, off: u32, val: u32) {
        match off >> 2 {
            0 => self.cccr = val,
            1 => self.cken = val,
            _ => {}
        }
    }

    pub fn pwr_read(&self, off: u32) -> Option<u32> {
        Some(match off {
            0x00 => self.pmcr,
            0x04 => self.pssr,
            0x08 => self.pspr,
            0x0c => self.pwer,
            0x10 => self.prer,
            0x14 => self.pfer,
            0x18 => self.pedr,
            0x1c => self.pcfr,
            0x20..=0x2c => self.pgsr[((off - 0x20) >> 2) as usize],
            0x30 => self.rcsr,
            0x34 => self.pslr,
            0x38 => self.pstr,
            0x40 => self.pvcr,
            0x4c => self.pucr,
            0x50 => self.pkwr,
            0x54 => self.pksr,
            0x80..=0xfc => self.pcmd[((off - 0x80) >> 2) as usize],
            _ => return None,
        })
    }

    pub fn pwr_write(&mut self, off: u32, val: u32) -> bool {
        match off {
            0x00 => self.pmcr = val & 0x3f,
            0x04 => self.pssr &= !val,
            0x08 => self.pspr = val,
            0x0c => self.pwer = val & 0xdf9f_fe1b,
            0x10 => self.prer = val & 0x0100_fe1b,
            0x14 => self.pfer = val & 0x0100_fe1b,
            0x18 => self.pedr &= !val,
            0x1c => self.pcfr = val & 0xdcd7,
            0x20..=0x28 => self.pgsr[((off - 0x20) >> 2) as usize] = val,
            0x2c => self.pgsr[3] = val & 0x01ff_ffff,
            0x30 => self.rcsr &= !val,
            0x34 => self.pslr = val & 0xffd0_0f0c,
            0x38 => self.pstr = val & 0x0f0c,
            0x40 => self.pvcr = val & 0x01f0_4fff,
            0x4c => self.pucr = val & 0x2d,
            0x50 => self.pkwr = val & 0x000f_ffff,
            0x54 => self.pksr &= !val,
            0x80..=0xfc => self.pcmd[((off - 0x80) >> 2) as usize] = val & 0x1fff,
            _ => return false,
        }
        true
    }

    /// MRC/MCR to CP14 (clock and power modes)
    pub fn cp14(&mut self, read: bool, crn: u8, crm: u8, op1: u8, op2: u8, val: u32) -> Option<u32> {
        if crm != 0 || op1 != 0 {
            return None;
        }
        match crn {
            6 if op2 == 0 => {
                if !read {
                    self.turbo = val & 1 != 0;
                }
                Some(0)
            }
            7 => {
                if !read && op2 == 0 {
                    match val {
                        1 => self.idle = true,
                        3 => self.sleep = true,
                        _ => {}
                    }
                }
                Some(0)
            }
            10 if op2 == 0 => Some(0),
            _ => None,
        }
    }
}

impl PwrClk {
    /// A GPIO edge while asleep: if PWER and PRER/PFER enable it for this pin (GPIO 0-31 here),
    /// it is recorded in PEDR and wakes the chip.
    pub fn gpio_wake(&mut self, pin: u32, rising: bool) -> bool {
        if pin >= 32 {
            return false;
        }
        let bit = 1u32 << pin;
        let edge = if rising { self.prer } else { self.pfer };
        if self.pwer & bit != 0 && edge & bit != 0 {
            self.pedr |= bit;
            true
        } else {
            false
        }
    }
}

impl Default for PwrClk {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- PWM and IMC

#[derive(Default)]
pub struct Pwm {
    pub ctrl: u32,
    pub duty: u32,
    pub per: u32,
}

impl Pwm {
    pub fn read(&self, off: u32) -> u32 {
        match (off % 0x10) >> 2 {
            0 => self.ctrl,
            1 => self.duty,
            2 => self.per,
            _ => 0,
        }
    }

    pub fn write(&mut self, off: u32, val: u32) {
        match (off % 0x10) >> 2 {
            0 => self.ctrl = val & 0x7f,
            1 => self.duty = val & 0x7ff,
            2 => self.per = val & 0x3ff,
            _ => {}
        }
    }
}

#[derive(Default)]
pub struct Imc {
    mcr: u32,
}

impl Imc {
    pub fn read(&self, off: u32) -> u32 {
        match off {
            0 => self.mcr,
            _ => 0,
        }
    }

    pub fn write(&mut self, off: u32, val: u32) -> bool {
        match off {
            0 => {
                self.mcr = val & 0x00ff_0fff;
                true
            }
            8 => false,
            _ => true,
        }
    }
}
