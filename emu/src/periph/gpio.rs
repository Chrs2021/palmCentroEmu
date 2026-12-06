//! PXA27x GPIO: 121 pins in four banks (the fourth bank's registers sit at +0x100), levels,
//! directions, edge detection and alternate functions. Ported from uARM's pxa_GPIO.c.

use super::ic::{self, Ic};

pub const NUM_GPIOS: u32 = 121;

#[derive(Default)]
pub struct Gpio {
    latches: [u32; 4],
    inputs: [u32; 4],
    levels: [u32; 4],
    dirs: [u32; 4],
    rise: [u32; 4],
    fall: [u32; 4],
    det: [u32; 4],
    afr: [u32; 8],
}

/// Which register a GPIO offset names, and its bank.
fn decode(off: u32) -> Option<(u32, usize)> {
    let w = off >> 2;
    let (reg, bank) = match w {
        0..=20 => (w / 3, (w % 3) as usize),
        64 | 67 | 70 | 73 | 76 | 79 | 82 => ((w - 64) / 3, 3),
        21..=28 => (100 + w - 21, 0),
        _ => return None,
    };
    Some((reg, bank))
}

impl Gpio {
    pub fn new() -> Gpio {
        Gpio::default()
    }

    fn recalc_values(&mut self, bank: usize) {
        let old = self.levels[bank];
        let d = self.dirs[bank];
        let new = (self.latches[bank] & d) | (self.inputs[bank] & !d);
        self.levels[bank] = new;
        if new != old {
            let hi = new & !old;
            let lo = old & !new;
            self.det[bank] |= (hi & self.rise[bank]) | (lo & self.fall[bank]);
        }
    }

    fn recalc_irqs(&self, ic: &mut Ic) {
        ic.set(ic::I_GPIO_ALL, self.det[3] != 0 || self.det[2] != 0 || self.det[1] != 0 || self.det[0] & !3 != 0);
        ic.set(ic::I_GPIO_1, self.det[0] & 2 != 0);
        ic.set(ic::I_GPIO_0, self.det[0] & 1 != 0);
    }

    /// Drive an input pin from outside the SoC.
    pub fn set_input(&mut self, ic: &mut Ic, n: u32, on: bool) {
        if n >= NUM_GPIOS {
            return;
        }
        let (bank, bit) = ((n >> 5) as usize, 1u32 << (n & 31));
        if on {
            self.inputs[bank] |= bit;
        } else {
            self.inputs[bank] &= !bit;
        }
        self.recalc_values(bank);
        self.recalc_irqs(ic);
    }

    /// The level a pin shows (output latch or input).
    pub fn level(&self, n: u32) -> bool {
        n < NUM_GPIOS && self.levels[(n >> 5) as usize] & (1 << (n & 31)) != 0
    }

    pub fn is_output(&self, n: u32) -> bool {
        n < NUM_GPIOS && self.dirs[(n >> 5) as usize] & (1 << (n & 31)) != 0
    }

    pub fn read(&self, off: u32, size: u32) -> Option<u32> {
        let (reg, bank) = decode(off & !3)?;
        let v = match reg {
            0 => self.levels[bank],
            1 => self.dirs[bank],
            2 | 3 => 0,
            4 => self.rise[bank],
            5 => self.fall[bank],
            6 => self.det[bank],
            100..=107 => self.afr[(reg - 100) as usize],
            _ => 0,
        };
        let v = v >> (8 * (off & 3));
        Some(match size {
            1 => v & 0xff,
            2 => v & 0xffff,
            _ => v,
        })
    }

    pub fn write(&mut self, ic: &mut Ic, off: u32, size: u32, val: u32) -> bool {
        if size != 4 {
            return false;
        }
        let Some((reg, bank)) = decode(off) else { return true };
        match reg {
            0 => return true,
            1 => self.dirs[bank] = val,
            2 => self.latches[bank] |= val,
            3 => self.latches[bank] &= !val,
            4 => {
                self.rise[bank] = val;
                return true;
            }
            5 => {
                self.fall[bank] = val;
                return true;
            }
            6 => {
                self.det[bank] &= !val;
                self.recalc_irqs(ic);
                return true;
            }
            107 if crate::compat() => return true, // uARM ignores GAFR3_U
            100..=107 => {
                let i = (reg - 100) as usize;
                self.afr[i] = val;
                self.recalc_values(i / 2);
                self.recalc_irqs(ic);
                return true;
            }
            _ => return true,
        }
        self.recalc_values(bank);
        self.recalc_irqs(ic);
        true
    }

    /// Every pin the guest has configured, for bring-up: (pin, output, level, afr, rise, fall).
    pub fn describe(&self) -> Vec<(u32, bool, bool, u32, bool, bool)> {
        (0..NUM_GPIOS)
            .map(|n| {
                let (b, bit) = ((n >> 5) as usize, 1u32 << (n & 31));
                let afr = (self.afr[(n >> 4) as usize] >> ((n & 15) * 2)) & 3;
                (n, self.dirs[b] & bit != 0, self.levels[b] & bit != 0, afr, self.rise[b] & bit != 0, self.fall[b] & bit != 0)
            })
            .collect()
    }
}
