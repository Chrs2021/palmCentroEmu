//! The PXA27x keypad controller: the 8x8 matrix with automatic scan, direct keys and rotary
//! inputs. Ported from uARM's pxa270_KPC.c.

use super::ic::{self, Ic};

pub struct Kpc {
    kpc: u32,
    kpmk: u32,
    kpas: u32,
    kpasmkp: [u32; 4],
    kpkdi: u32,
    kpdk_changed: bool,
    prev_keys: u64,
    /// indexed by column (KP_MKOUT); bits by row (KP_MKIN); 1 = down
    matrix: [u8; 8],
    direct: u8,
    /// KPDK reads a pressed key as 1 (uARM: the pin level, 0 when pressed)
    pub direct_active_high: bool,
    num_down: u32,
    jog: [u16; 2],
}

impl Kpc {
    pub fn new() -> Kpc {
        Kpc { kpc: 0, kpmk: 0, kpas: 0xff, kpasmkp: [0; 4], kpkdi: 0x64, kpdk_changed: false, prev_keys: 0, matrix: [0; 8], direct: 0, direct_active_high: std::env::var_os("PALM_KPDK_HIGH").is_some(), num_down: 0, jog: [0; 2] }
    }

    fn auto_scan(&mut self, cause_irq: bool) {
        let mut now: u64 = 0;
        let mut nkeys = 0;
        self.kpasmkp = [0; 4];
        let nrows = ((self.kpc >> 26) & 7) + 1;
        self.kpas &= !0x7c00_00ff;
        for c in 0..=((self.kpc >> 23) & 7) as usize {
            let v = self.matrix[c] as u32 & ((1 << nrows) - 1);
            now = (now << 8) + v as u64;
            self.kpasmkp[c / 2] |= v << (16 * (c % 2));
            if v == 0 {
                continue;
            } else if v & (v - 1) != 0 {
                nkeys += 2;
            } else {
                if nkeys == 0 {
                    self.kpas |= c as u32;
                    self.kpas |= v.trailing_zeros() << 4;
                }
                nkeys += 1;
            }
        }
        if nkeys == 1 {
            self.kpas |= 0x0400_0000;
        } else if nkeys != 0 {
            self.kpas |= 0x1000_00ff;
        }
        if cause_irq && now != self.prev_keys {
            self.kpc |= 0x0040_0000;
        }
        self.prev_keys = now;
    }

    fn irq(&self, ic: &mut Ic) {
        let irq = self.kpc & 0x0040_1800 == 0x0040_1800 || self.kpc & 0x23 == 0x23;
        ic.set(ic::I_KEYPAD, irq);
    }

    fn matrix_recalc(&mut self, ic: &mut Ic, last_down: bool) {
        if self.kpc & 0x1000 == 0 {
            return;
        }
        if self.kpc & 0x2000_0000 != 0 {
            if self.kpc & 0x0020_0000 != 0 && ((last_down && self.num_down != 1) || (!last_down && self.num_down != 0)) {
                return;
            }
            self.auto_scan(true);
        } else {
            // manual scan: the rows that read active through the columns MS0-7 (bits 13-20)
            // drive; uARM looked at bit 12 + c, stopped a column short and kept only the rows
            // past the matrix, which it still does in compat mode
            let rows_mask = (1u32 << (((self.kpc >> 26) & 7) + 1)) - 1;
            let mut v = 0u32;
            if crate::compat() {
                for c in 0..((self.kpc >> 23) & 7) as usize {
                    if self.kpc & (1 << (12 + c)) != 0 {
                        v |= self.matrix[c] as u32;
                    }
                }
                v &= !rows_mask;
            } else {
                for c in 0..=((self.kpc >> 23) & 7) as usize {
                    if self.kpc & (1 << (13 + c)) != 0 {
                        v |= self.matrix[c] as u32;
                    }
                }
                v &= rows_mask;
            }
            if v != 0 {
                self.kpc |= 0x0040_0000;
            }
            self.kpmk = (self.kpmk & 0x8000_0000) | v;
        }
        self.irq(ic);
    }

    pub fn read(&mut self, ic: &mut Ic, off: u32) -> Option<u32> {
        if off & 7 != 0 {
            return None;
        }
        Some(match off {
            0x00 => {
                let v = self.kpc;
                self.kpc &= !0x0040_0020;
                self.irq(ic);
                v
            }
            0x08 => {
                let level = if self.direct_active_high { self.direct } else { !self.direct };
                let mut v = if self.kpdk_changed { 0x8000_0000 } else { 0 } | (level as u32 & 0xff);
                if self.kpc & 4 != 0 {
                    v = (v & !3) | ((self.jog[0] as u32 >> 12) & 3);
                }
                if self.kpc & 8 != 0 {
                    v = (v & !0xc) | ((self.jog[0] as u32 >> 10) & 0xc);
                }
                self.kpdk_changed = false;
                v
            }
            0x10 => {
                let v = ((self.jog[1] as u32 & 0xc0ff) << 16) + (self.jog[0] as u32 & 0xc0ff);
                self.jog[0] &= !0xc000;
                self.jog[1] &= !0xc000;
                v
            }
            0x18 => {
                let v = self.kpmk;
                self.kpmk &= !0x8000_0000;
                v
            }
            0x20 => self.kpas,
            0x28 | 0x30 | 0x38 | 0x40 => self.kpasmkp[((off - 0x28) / 8) as usize],
            0x48 => self.kpkdi,
            _ => return None,
        })
    }

    pub fn write(&mut self, ic: &mut Ic, off: u32, val: u32) -> bool {
        if off & 7 != 0 {
            return false;
        }
        match off {
            0x00 => {
                self.kpc = (self.kpc & 0x0040_0020) | (val & 0x7fbf_fbdf);
                if val & 0x8000_0000 != 0 {
                    self.auto_scan(false);
                } else {
                    self.matrix_recalc(ic, false);
                }
            }
            0x10 => {
                self.jog[0] = (self.jog[0] & 0x0300) | (val as u16 & 0xc0ff);
                self.jog[1] = (self.jog[1] & 0x0300) | ((val >> 16) as u16 & 0xc0ff);
            }
            0x48 => self.kpkdi = val,
            0x08 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 | 0x40 => {}
            _ => return false,
        }
        true
    }

    pub fn matrix_key(&mut self, ic: &mut Ic, row: u8, col: u8, down: bool) {
        if row >= 8 || col >= 8 {
            return;
        }
        let cur = (self.matrix[col as usize] >> row) & 1 != 0;
        if cur != down {
            self.matrix[col as usize] ^= 1 << row;
            if down {
                self.num_down += 1;
            } else {
                self.num_down -= 1;
            }
            self.kpmk |= 0x8000_0000;
            self.matrix_recalc(ic, down);
        }
    }

    pub fn direct_key(&mut self, ic: &mut Ic, idx: u8, down: bool) {
        if idx >= 8 {
            return;
        }
        let cur = (self.direct >> idx) & 1 != 0;
        if cur != down {
            self.direct ^= 1 << idx;
            self.kpdk_changed = !crate::compat();
            self.kpc |= 0x20;
            self.irq(ic);
        }
    }

    /// The matrix as the automatic scan last saw it (KPASMKP0-3), for tests.
    pub fn scan_registers(&self) -> [u32; 4] {
        self.kpasmkp
    }
}

impl Default for Kpc {
    fn default() -> Self {
        Self::new()
    }
}
