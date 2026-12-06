//! The PXA AC97 controller and the Wolfson WM9712L codec behind it (touch screen, battery
//! monitor, audio). Ported from uARM's pxa_AC97.c and ac97dev_WM9712L.c.
//!
//! Two changes from uARM: a codec register write reports "command done" (GSR.CDONE), which
//! uARM never sets because its write handler returns false; and played samples are kept in
//! `audio_out` instead of discarded, for a front end to play.

use super::dma::{self, DmaReq};
use super::gpio::Gpio;
use super::ic::{self, Ic};

#[derive(Clone, Copy, PartialEq)]
enum Isr {
    Po,
    Pi,
    Mc,
    Mo,
    Mi,
}

struct Fifo {
    data: [u32; 16],
    read: usize,
    items: usize,
    dreq: usize,
    rx: bool,
    isr: Isr,
    last: u32,
}

impl Fifo {
    fn new(dreq: usize, rx: bool, isr: Isr) -> Fifo {
        Fifo { data: [0; 16], read: 0, items: 0, dreq, rx, isr, last: 0 }
    }
}

pub struct Ac97 {
    pocr: u32,
    picr: u32,
    mccr: u32,
    posr: u32,
    pisr: u32,
    mcsr: u32,
    car: u32,
    mocr: u32,
    mosr: u32,
    micr: u32,
    misr: u32,
    gcr: u32,
    gsr: u32,
    pcm_tx: Fifo,
    pcm_rx: Fifo,
    mic_rx: Fifo,
    modem_tx: Fifo,
    modem_rx: Fifo,
    prev_read: [u16; 4],
    pub codec: Wm9712l,
    /// samples the guest played (stereo 16-bit in one word), for a front end to drain
    pub audio_out: Vec<u32>,
}

impl Ac97 {
    pub fn new() -> Ac97 {
        Ac97 {
            pocr: 0,
            picr: 0,
            mccr: 0,
            posr: 0,
            pisr: 0,
            mcsr: 0,
            car: 0,
            mocr: 0,
            mosr: 0,
            micr: 0,
            misr: 0,
            gcr: 0,
            gsr: 0x100,
            pcm_tx: Fifo::new(dma::CMR_AC97_AUDIO_TX, false, Isr::Po),
            pcm_rx: Fifo::new(dma::CMR_AC97_AUDIO_RX, true, Isr::Pi),
            mic_rx: Fifo::new(dma::CMR_AC97_MIC, true, Isr::Mc),
            modem_tx: Fifo::new(dma::CMR_AC97_MODEM_TX, false, Isr::Mo),
            modem_rx: Fifo::new(dma::CMR_AC97_MODEM_RX, true, Isr::Mi),
            prev_read: [0; 4],
            codec: Wm9712l::new(),
            audio_out: Vec::new(),
        }
    }

    fn isr(&mut self, w: Isr) -> &mut u32 {
        match w {
            Isr::Po => &mut self.posr,
            Isr::Pi => &mut self.pisr,
            Isr::Mc => &mut self.mcsr,
            Isr::Mo => &mut self.mosr,
            Isr::Mi => &mut self.misr,
        }
    }

    fn irq_update(&self, ic: &mut Ic) {
        let irq = self.posr & (self.pocr << 1) & 0x14 != 0
            || self.pisr & (self.picr << 1) & 0x14 != 0
            || self.mccr & (self.mcsr << 1) & 0x14 != 0
            || self.mocr & (self.mosr << 1) & 0x14 != 0
            || self.micr & (self.misr << 1) & 0x14 != 0
            || self.gcr & self.gsr & 0x300 != 0
            || self.gsr & 0x000c_0000 != 0;
        ic.set(ic::I_AC97, irq);
    }

    fn fifo_mut(&mut self, which: u8) -> &mut Fifo {
        match which {
            0 => &mut self.pcm_tx,
            1 => &mut self.pcm_rx,
            2 => &mut self.mic_rx,
            3 => &mut self.modem_tx,
            _ => &mut self.modem_rx,
        }
    }

    fn fifo_dma_update(&mut self, which: u8, req: &mut DmaReq) {
        let f = self.fifo_mut(which);
        let ready = if f.rx { f.items >= 8 } else { f.items < 8 };
        let (isr, line) = (f.isr, f.dreq);
        let r = self.isr(isr);
        if ready {
            *r |= 4;
        } else {
            *r &= !4;
        }
        req.set(line, ready);
    }

    fn fifo_add(&mut self, which: u8, val: u32, req: &mut DmaReq) {
        let f = self.fifo_mut(which);
        if f.items == 16 {
            let isr = f.isr;
            *self.isr(isr) |= 0x10;
        } else {
            let p = (f.read + f.items) % 16;
            f.data[p] = val;
            f.items += 1;
        }
        self.fifo_dma_update(which, req);
    }

    fn fifo_get(&mut self, which: u8, req: &mut DmaReq) -> (bool, u32) {
        let f = self.fifo_mut(which);
        let r = if f.items == 0 {
            let (isr, last) = (f.isr, f.last);
            *self.isr(isr) |= 0x10;
            (false, last)
        } else {
            f.last = f.data[f.read];
            f.read = (f.read + 1) % 16;
            f.items -= 1;
            (true, f.last)
        };
        self.fifo_dma_update(which, req);
        r
    }

    pub fn read(&mut self, ic: &mut Ic, gpio: &mut Gpio, req: &mut DmaReq, off: u32) -> Option<u32> {
        let w = off >> 2;
        let v = match w {
            0 => self.pocr,
            1 => self.picr,
            2 => self.mccr,
            3 => self.gcr,
            4 => self.posr,
            5 => self.pisr,
            6 => self.mcsr,
            7 => self.gsr,
            8 => {
                if self.car != 0 {
                    1
                } else {
                    self.car = 1;
                    0
                }
            }
            16 => return Some(self.fifo_get(1, req).1),
            24 => return Some(self.fifo_get(2, req).1),
            64 => self.mocr,
            66 => self.micr,
            68 => self.mosr,
            70 => self.misr,
            80 => return Some(self.fifo_get(4, req).1),
            0x80..=0x17f => {
                let codec = ((w - 0x80) / 0x40) as usize;
                let reg = (w & 0x3f) * 2;
                let prev = self.prev_read[codec];
                if codec == 0 {
                    if let Some(v) = self.codec.reg_read(reg) {
                        self.prev_read[0] = v;
                        self.gsr |= 0x0004_0000;
                    }
                }
                self.car = 0;
                self.irq_update(ic);
                let _ = gpio;
                prev as u32
            }
            _ => 0,
        };
        Some(v)
    }

    pub fn write(&mut self, ic: &mut Ic, gpio: &mut Gpio, req: &mut DmaReq, off: u32, val: u32) -> bool {
        let w = off >> 2;
        match w {
            0 => self.pocr = val & 0x0e,
            1 => self.picr = val & 0x0a,
            2 => self.mccr = val & 0x0a,
            3 => {
                self.gcr = val & 0x000c_033f;
                self.gsr = (self.gsr & !8) | (val & 8);
            }
            4 => self.posr &= !(val & 0x10),
            5 => self.pisr &= !(val & 0x18),
            6 => self.mcsr &= !(val & 0x18),
            7 => self.gsr &= !(val & 0x000c_8c01),
            8 => self.car &= 0xffff_fffe | (val & 1),
            16 => {
                self.fifo_add(0, val, req);
                return true;
            }
            24 => return false,
            64 => self.mocr = val & 0x0a,
            66 => self.micr = val & 0x0a,
            68 => self.mosr &= !(val & 0x10),
            70 => self.misr &= !(val & 0x18),
            80 => {
                self.fifo_add(3, val, req);
                return true;
            }
            0x80..=0x17f => {
                let codec = (w - 0x80) / 0x40;
                let reg = (w & 0x3f) * 2;
                if codec == 0 && self.codec.reg_write(reg, val as u16, gpio, ic) && !crate::compat() {
                    self.gsr |= 0x0008_0000;
                }
                self.car = 0;
            }
            _ => {}
        }
        self.irq_update(ic);
        true
    }

    /// The codec's DAC rate: the front DAC rate register with variable rate audio on, else
    /// the link's 48 kHz.
    pub fn dac_rate(&self) -> u32 {
        let vra = self.codec.regs.get(&0x2a).copied().unwrap_or(0) & 1 != 0;
        let r = self.codec.regs.get(&0x2c).copied().unwrap_or(48000) as u32;
        if vra && (4000..=48000).contains(&r) {
            r
        } else {
            48000
        }
    }

    /// The codec takes one sample from the PCM out FIFO (at the DAC rate) and returns one to
    /// the PCM in FIFO.
    pub fn pcm_tick(&mut self, ic: &mut Ic, req: &mut DmaReq) {
        let (got, s) = self.fifo_get(0, req);
        // a front end drains this; keep at most 2 s if none does
        if got && self.audio_out.len() < 96000 {
            self.audio_out.push(s);
        }
        self.fifo_add(1, 0, req);
        self.irq_update(ic);
    }

    /// The codec's side of the link: touch and aux data (and, in uARM's timing, a played
    /// sample each call).
    pub fn periodic(&mut self, ic: &mut Ic, gpio: &mut Gpio, req: &mut DmaReq) {
        if crate::compat() {
            let (got, s) = self.fifo_get(0, req);
            if got && self.audio_out.len() < 48000 * 2 {
                self.audio_out.push(s);
            }
            self.fifo_add(1, 0, req);
        }
        // the digitiser streams in slot 5 (modem in) or, with SLT = 1, slot 6, which the PXA
        // takes as mic in (the 755p); slot 6 then carries only its samples
        let slot6 = self.codec.digi_slot() == Some(6) && !crate::compat();
        if !slot6 {
            self.fifo_add(2, 0, req);
        }
        if let Some(v) = self.codec.modem_out_sample() {
            self.fifo_add(if slot6 { 2 } else { 4 }, v, req);
        }
        self.codec.gpio_recalc(gpio, ic);
        self.irq_update(ic);
    }
}

impl Default for Ac97 {
    fn default() -> Self {
        Self::new()
    }
}

/// Aux inputs of the WM9712L's ADC.
#[derive(Clone, Copy)]
pub enum AuxPin {
    Aux1 = 0,
    Aux2 = 1,
    Bmon = 2,
    Aux4 = 3,
}

pub struct Wm9712l {
    pub pen_down_pin: Option<u32>,
    /// the board inverts the pen-down line (low while the pen is down)
    pub pen_down_low: bool,
    digi: [u16; 3],
    pub(crate) regs: std::collections::HashMap<u32, u16>,
    v_aux: [u16; 4],
    pen_x: u16,
    pen_y: u16,
    pen_z: u16,
    pen_down: bool,
    have_unread: bool,
    num_unread: usize,
    other_two: [u16; 2],
}

const REG_DIGI1: u32 = 0x76;
const REG_DIGI2: u32 = 0x78;
const REG_DIGI_RES: u32 = 0x7a;
const REG_GPIOSHARE: u32 = 0x56;

impl Wm9712l {
    pub fn new() -> Wm9712l {
        let regs = [
            (0x02, 0x8000),
            (0x04, 0x8000),
            (0x06, 0x8000),
            (0x0a, 0xc008),
            (0x0e, 0x6808),
            (0x10, 0xe808),
            (0x12, 0),
            (0x14, 0xad00),
            (0x16, 0x8000),
            (0x18, 0xe808),
            (0x1a, 0x3000),
            (0x1c, 0x8000),
            (0x24, 0),
            (0x26, 0),
            (0x2a, 0x0410),
            (0x2c, 0xbb80),
            (0x2e, 0xbb80),
            (0x32, 0xbb80),
            (0x4c, 0xf83e),
            (0x4e, 0xffff),
            (0x50, 0),
            (0x52, 0),
            (0x54, 0),
            (0x56, 0xf83e),
            (0x58, 0x0008),
            (0x5a, 0),
            (0x5c, 0),
        ]
        .into_iter()
        .collect::<std::collections::HashMap<u32, u16>>();
        let mut regs = regs;
        if !crate::compat() {
            regs.insert(0x0c, 0xc008); // phone-in volume, missing from uARM's table (the 755p sets it)
        }
        Wm9712l {
            pen_down_pin: None,
            pen_down_low: false,
            digi: [0; 3],
            regs,
            v_aux: [0; 4],
            pen_x: 0xfff,
            pen_y: 0xfff,
            pen_z: 0,
            pen_down: false,
            have_unread: false,
            num_unread: 0,
            other_two: [0; 2],
        }
    }

    fn gpio_recalc(&self, gpio: &mut Gpio, ic: &mut Ic) {
        if let Some(p) = self.pen_down_pin {
            let share = self.regs.get(&REG_GPIOSHARE).copied().unwrap_or(0);
            let lvl = if share & 8 != 0 { false } else { self.pen_down } != self.pen_down_low;
            if gpio.level(p) != lvl {
                gpio.set_input(ic, p, lvl);
            }
        }
    }

    fn reg_read(&mut self, reg: u32) -> Option<u16> {
        Some(match reg {
            0x00 => 0x6174,
            0x28 => 0x0405,
            REG_DIGI1 => self.digi[0],
            REG_DIGI2 => self.digi[1],
            REG_DIGI_RES => {
                self.have_unread = false;
                (self.digi[2] & 0x7fff) | if self.pen_down { 0x8000 } else { 0 }
            }
            0x7c => 0x574D,
            0x7e => 0x4C12,
            _ => match self.regs.get(&reg) {
                Some(v) => *v,
                None => {
                    eprintln!("WM9712L: read of unknown register 0x{reg:02x}");
                    return None;
                }
            },
        })
    }

    fn reg_write(&mut self, reg: u32, val: u16, gpio: &mut Gpio, ic: &mut Ic) -> bool {
        match reg {
            REG_DIGI1 => self.digi[0] = val,
            REG_DIGI2 => self.digi[1] = val,
            _ => {
                if let Some(r) = self.regs.get_mut(&reg) {
                    *r = val;
                    if matches!(reg, 0x4c | 0x4e | 0x56) {
                        self.gpio_recalc(gpio, ic);
                    }
                } else {
                    eprintln!("WM9712L: write of unknown register 0x{reg:02x} = 0x{val:04x}");
                    return false;
                }
            }
        }
        true
    }

    fn sample(&self, which: u16) -> u16 {
        let v = match which {
            1 => self.pen_x,
            2 => self.pen_y,
            3 => self.pen_z,
            4 => self.v_aux[0],
            5 => self.v_aux[1],
            6 => self.v_aux[2],
            7 => self.v_aux[3],
            _ => 0,
        };
        (v & 0x0fff) | (which << 12)
    }

    /// The AC97 slot the digitiser streams into (SLEN set), if any: 5 + SLT.
    pub fn digi_slot(&self) -> Option<u32> {
        (self.digi[0] & 0x08 != 0).then(|| 5 + (self.digi[0] & 7) as u32)
    }

    /// Touch/aux data for the digitiser's slot (5 or 6), as the codec produces it.
    fn modem_out_sample(&mut self) -> Option<u32> {
        let (d0, d1) = (self.digi[0], self.digi[1]);
        if d0 & 0x08 == 0 && self.have_unread && d1 & 0x0200 != 0 {
            return None;
        }
        if d0 & 0x08 != 0 && d0 & 0x07 != 0 && (crate::compat() || d0 & 0x07 != 1) {
            return None; // slots past 6 are not modelled
        }
        let ret;
        if self.num_unread > 0 {
            ret = self.other_two[2 - self.num_unread];
            self.num_unread -= 1;
        } else if d0 & 0x8000 != 0 || (d0 & 0x0400 != 0 && (self.pen_down || d1 & 0x0800 == 0)) {
            let addr = (d0 >> 12) & 7;
            self.digi[0] &= !0x8000;
            if d0 & 0x0800 != 0 {
                ret = self.sample(1);
                let y = self.sample(2);
                if addr != 0 {
                    self.other_two = [y, self.sample(addr)];
                    self.num_unread = 2;
                } else {
                    self.other_two[1] = y;
                    self.num_unread = 1;
                }
            } else {
                ret = self.sample(addr);
            }
        } else {
            return None;
        }
        if self.digi[0] & 0x08 != 0 {
            return Some(ret as u32 | if self.pen_down { 0x8000 } else { 0 });
        }
        self.digi[2] = ret;
        self.have_unread = !crate::compat();
        None
    }

    pub fn set_aux_mv(&mut self, pin: AuxPin, mv: u32) {
        self.v_aux[pin as usize] = if mv > 3300 { 0xfff } else { ((mv * 4095 + 1650) / 3300) as u16 };
    }

    /// Raw ADC values; None lifts the pen.
    pub fn set_pen(&mut self, pen: Option<(u16, u16, u16)>) {
        match pen {
            Some((x, y, z)) => {
                self.pen_x = x;
                self.pen_y = y;
                self.pen_z = z;
                self.pen_down = true;
            }
            None => {
                self.pen_x = 0xfff;
                self.pen_y = 0xfff;
                self.pen_z = 0;
                self.pen_down = false;
            }
        }
    }
}

impl Default for Wm9712l {
    fn default() -> Self {
        Self::new()
    }
}
