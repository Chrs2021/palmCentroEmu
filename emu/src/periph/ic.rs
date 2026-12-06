//! The PXA27x interrupt controller: 40 sources, IRQ/FIQ steering, priorities, and its
//! coprocessor 6 view. Ported from uARM's pxa_IC.c.

pub const I_SSP3: u8 = 0;
pub const I_KEYPAD: u8 = 4;
pub const I_PWR_I2C: u8 = 6;
pub const I_GPIO_0: u8 = 8;
pub const I_GPIO_1: u8 = 9;
pub const I_GPIO_ALL: u8 = 10;
pub const I_USB: u8 = 11;
pub const I_I2S: u8 = 13;
pub const I_AC97: u8 = 14;
pub const I_SSP2: u8 = 16;
pub const I_LCD: u8 = 17;
pub const I_I2C: u8 = 18;
pub const I_STUART: u8 = 20;
pub const I_BTUART: u8 = 21;
pub const I_FFUART: u8 = 22;
pub const I_MMC: u8 = 23;
pub const I_SSP: u8 = 24;
pub const I_DMA: u8 = 25;
pub const I_TIMR0: u8 = 26;
pub const I_RTC_HZ: u8 = 30;
pub const I_RTC_ALM: u8 = 31;

pub struct Ic {
    icmr: [u32; 2],
    iclr: [u32; 2],
    icpr: [u32; 2],
    iccr: u32,
    prio: [u8; 40],
    pub irq: bool,
    pub fiq: bool,
}

impl Default for Ic {
    fn default() -> Self {
        Ic { icmr: [0; 2], iclr: [0; 2], icpr: [0; 2], iccr: 0, prio: [0; 40], irq: false, fiq: false }
    }
}

impl Ic {
    pub fn new() -> Ic {
        Ic::default()
    }

    fn recalc(&mut self) {
        let (mut irq, mut fiq) = (false, false);
        for i in 0..2 {
            let unmasked = self.icpr[i] & self.icmr[i];
            fiq |= unmasked & self.iclr[i] != 0;
            irq |= unmasked & !self.iclr[i] != 0;
        }
        self.irq = irq;
        self.fiq = fiq;
    }

    /// An interrupt line from emulated hardware, as a level.
    #[inline]
    pub fn set(&mut self, line: u8, raise: bool) {
        let (w, b) = ((line / 32) as usize, 1u32 << (line % 32));
        let old = self.icpr[w];
        if raise {
            self.icpr[w] |= b;
        } else {
            self.icpr[w] &= !b;
        }
        if self.icpr[w] != old {
            self.recalc();
        }
    }

    /// An interrupt that ends the core's idle mode: any pending one, or with ICCR.DIM set only
    /// the unmasked ones (PXA27x developer's manual, the interrupt controller's ICCR)
    pub fn wakes_idle(&self) -> bool {
        if self.iccr & 1 == 0 {
            self.icpr[0] | self.icpr[1] != 0
        } else {
            self.irq || self.fiq
        }
    }

    /// (pending, mask, ICCR) for a look at what ends idle
    pub fn state(&self) -> ([u32; 2], [u32; 2], u32) {
        (self.icpr, self.icmr, self.iccr)
    }

    fn icip(&self, i: usize) -> u32 {
        self.icpr[i] & self.icmr[i] & !self.iclr[i]
    }

    fn icfp(&self, i: usize) -> u32 {
        self.icpr[i] & self.icmr[i] & self.iclr[i]
    }

    fn highest_prio(&self) -> u32 {
        let mut ret = 0x001f_001fu32;
        let irq = [self.icip(0), self.icip(1)];
        let fiq = [self.icfp(0), self.icfp(1)];
        for p in self.prio {
            if p & 0x80 == 0 {
                continue;
            }
            let periph = (p & 0x3f) as u32;
            let (w, b) = ((periph / 32) as usize, periph % 32);
            if w > 1 {
                continue;
            }
            if ret & 0x8000_0000 == 0 && (irq[w] >> b) & 1 != 0 {
                ret = (ret | 0x8000_0000) & !0x001f_0000 | (periph << 16);
            }
            if ret & 0x8000 == 0 && (fiq[w] >> b) & 1 != 0 {
                ret = (ret | 0x8000) & !0x001f | periph;
            }
        }
        ret
    }

    pub fn read(&mut self, off: u32) -> Option<u32> {
        Some(match off {
            0x00 => self.icip(0),
            0x9c => self.icip(1),
            0x04 => self.icmr[0],
            0xa0 => self.icmr[1],
            0x08 => self.iclr[0],
            0xa4 => self.iclr[1],
            0x0c => self.icfp(0),
            0xa8 => self.icfp(1),
            0x10 => self.icpr[0],
            0xac => self.icpr[1],
            0x14 => self.iccr,
            0x18 => self.highest_prio(),
            0x1c..=0x98 => self.prio_read(((off - 0x1c) / 4) as usize),
            0xb0..=0xcc => self.prio_read(((off - 0xb0) / 4) as usize + 32),
            _ => return None,
        })
    }

    fn prio_read(&self, i: usize) -> u32 {
        (self.prio[i] & 0x3f) as u32 | if self.prio[i] & 0x80 != 0 { 0x8000_0000 } else { 0 }
    }

    pub fn write(&mut self, off: u32, val: u32) -> bool {
        match off {
            0x00 | 0x9c | 0x0c | 0xa8 | 0x10 | 0xac | 0x18 => {}
            0x04 => self.icmr[0] = val,
            0xa0 => self.icmr[1] = val,
            0x08 => self.iclr[0] = val,
            0xa4 => self.iclr[1] = val,
            0x14 => self.iccr = val & 1,
            0x1c..=0x98 => self.prio[((off - 0x1c) / 4) as usize] = ((val & 0x3f) | ((val >> 24) & 0x80)) as u8,
            0xb0..=0xcc => self.prio[((off - 0xb0) / 4) as usize + 32] = ((val & 0x3f) | ((val >> 24) & 0x80)) as u8,
            _ => return false,
        }
        self.recalc();
        true
    }

    /// MRC p6 (the controller's coprocessor view)
    pub fn mrc(&self, crn: u8) -> Option<u32> {
        Some(match crn {
            0 => self.icip(0),
            6 => self.icip(1),
            1 => self.icmr[0],
            7 => self.icmr[1],
            2 => self.iclr[0],
            8 => self.iclr[1],
            3 => self.icfp(0),
            9 => self.icfp(1),
            4 => self.icpr[0],
            10 => self.icpr[1],
            5 => self.highest_prio(),
            _ => return None,
        })
    }

    /// MCR p6
    pub fn mcr(&mut self, crn: u8, val: u32) -> bool {
        match crn {
            1 => self.icmr[0] = val,
            7 => self.icmr[1] = val,
            2 => self.iclr[0] = val,
            8 => self.iclr[1] = val,
            _ => return false,
        }
        self.recalc();
        true
    }
}
