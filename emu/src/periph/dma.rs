//! The PXA DMA controller: 32 channels, descriptor and no-descriptor modes, flow control from
//! peripheral requests (DRCMR mapping). Ported from uARM's pxa_DMA.c. Peripherals raise their
//! request lines in `DmaReq`; each pass of the engine copies them into the mapped channels'
//! REQPEND bit.

use crate::Bus;

pub const DREQ_LINES: usize = 75;

pub const CMR_I2S_RX: usize = 2;
pub const CMR_I2S_TX: usize = 3;
pub const CMR_AC97_MIC: usize = 8;
pub const CMR_AC97_MODEM_RX: usize = 9;
pub const CMR_AC97_MODEM_TX: usize = 10;
pub const CMR_AC97_AUDIO_RX: usize = 11;
pub const CMR_AC97_AUDIO_TX: usize = 12;
pub const CMR_SSP_RX: usize = 13;
pub const CMR_SSP2_RX: usize = 15;
pub const CMR_SSP3_RX: usize = 66;

/// The request line a DRCMR register (word offset `w`) maps: DRCMR0-63 at 0x100, DRCMR64-74
/// at 0x1100. uARM (pxa_DMA.c) maps the second bank onto lines 0-10 (it adds 64 and then takes
/// it off again), which the camera's requests 68-70 need right; compat keeps uARM's.
fn drcmr_line(w: u32) -> usize {
    if w >> 6 == 17 {
        (w - 1088 + if crate::compat() { 0 } else { 64 }) as usize
    } else {
        (w - 64) as usize
    }
}

/// Request lines from peripherals, as levels.
pub struct DmaReq(pub [bool; DREQ_LINES]);

impl DmaReq {
    #[inline]
    pub fn set(&mut self, line: usize, on: bool) {
        if line < DREQ_LINES {
            self.0[line] = on;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Channel {
    dar: u32,
    sar: u32,
    tar: u32,
    cr: u32,
    csr: u32,
    sar_written: bool,
    tar_written: bool,
    cr_written: bool,
}

pub struct Dma {
    dalgn: u32,
    dint: u32,
    ch: [Channel; 32],
    cmr: [u8; DREQ_LINES],
}

fn running(csr: u32) -> bool {
    csr & 0x8000_0008 == 0x8000_0000
}

impl Dma {
    pub fn new() -> Dma {
        let mut d = Dma { dalgn: 0, dint: 0, ch: [Channel::default(); 32], cmr: [0; DREQ_LINES] };
        for c in d.ch.iter_mut() {
            c.csr = 8;
        }
        d
    }

    /// The DMA interrupt line.
    pub fn irq(&self) -> bool {
        self.dint != 0
    }

    fn irq_recalc(&mut self, n: usize) {
        self.dint &= !(1 << n);
        let csr = self.ch[n].csr;
        if (csr & 0x2000_0000 != 0 && csr & 8 != 0) || csr & 7 != 0 {
            self.dint |= 1 << n;
        }
    }

    fn stop(c: &mut Channel) {
        c.sar_written = false;
        c.tar_written = false;
        c.cr_written = false;
        c.csr &= !0x8000_0000;
        c.csr |= 0x08;
    }

    fn descr_fetch<B: Bus>(c: &mut Channel, mem: &mut B) {
        let mut dar = c.dar & !0x0f;
        if c.dar & 2 != 0 && c.csr & 0x0400 != 0 {
            dar = dar.wrapping_add(32);
        }
        match (mem.read(dar, 4), mem.read(dar + 4, 4), mem.read(dar + 8, 4), mem.read(dar + 12, 4)) {
            (Some(d), Some(s), Some(t), Some(cmd)) => {
                c.dar = d;
                c.sar = s;
                c.tar = t;
                c.cr = cmd;
                if cmd & 0x0040_0000 != 0 {
                    c.csr |= 2;
                }
            }
            _ => {
                eprintln!("DMA: descriptor fetch error at 0x{dar:08x}");
                c.csr |= 1;
                Self::stop(c);
            }
        }
    }

    fn check_end<B: Bus>(c: &mut Channel, mem: &mut B) -> bool {
        if !running(c.csr) || c.cr & 0x1fff != 0 {
            return false;
        }
        if c.cr & 0x0020_0000 != 0 {
            c.csr |= 4;
        }
        if c.csr & 0x4000_0000 != 0 || c.dar & 1 != 0 {
            Self::stop(c);
        } else {
            Self::descr_fetch(c, mem);
        }
        true
    }

    fn burst<B: Bus>(c: &mut Channel, mem: &mut B) -> bool {
        let mut width = (c.cr >> 14) & 3;
        if width == 0 && !crate::compat() {
            // width 0 with flow control from a peripheral: the camera's FIFOs are read this way
            // (Intel's XLLP and Linux's pxa_camera both leave WIDTH clear); words
            width = 3;
        }
        if width == 0 {
            eprintln!("DMA: channel on with no width");
            c.csr |= 1;
            Self::stop(c);
            return true;
        }
        let each = 1u32 << (width - 1);
        let mut num = (4u32 << ((c.cr >> 16) & 3)).min(c.cr & 0x1fff);
        if num % each != 0 {
            eprintln!("DMA: {num} bytes in {each}-byte pieces");
            c.csr |= 1;
            Self::stop(c);
            return true;
        }
        num /= each;
        for _ in 0..num {
            let ok = match mem.read(c.sar, each) {
                Some(v) => mem.write(c.tar, each, v),
                None => false,
            };
            if !ok {
                eprintln!("DMA: bus error 0x{:08x} -> 0x{:08x}", c.sar, c.tar);
                c.csr |= 1;
                Self::stop(c);
                return true;
            }
            if c.cr & 0x8000_0000 != 0 {
                c.sar = c.sar.wrapping_add(each);
            }
            if c.cr & 0x4000_0000 != 0 {
                c.tar = c.tar.wrapping_add(each);
            }
            c.cr -= each;
        }
        Self::check_end(c, mem)
    }

    /// One pass over the channels. `mem` is the bus as the controller sees it.
    pub fn periodic<B: Bus>(&mut self, mem: &mut B, req: &DmaReq) {
        for (line, &m) in self.cmr.iter().enumerate() {
            if m & 0x80 != 0 {
                let c = &mut self.ch[(m & 0x1f) as usize];
                if req.0[line] {
                    c.csr |= 0x100;
                } else {
                    c.csr &= !0x100;
                }
            }
        }
        for n in 0..32 {
            if !running(self.ch[n].csr) {
                continue;
            }
            let mut c = self.ch[n];
            let mut irq_update = Self::check_end(&mut c, mem);
            if running(c.csr) {
                let mut work = c.csr & 0x100 != 0;
                let mut just_one = true;
                if c.cr & 0x3000_0000 == 0 {
                    work = true;
                    just_one = false;
                }
                if work {
                    loop {
                        if Self::burst(&mut c, mem) {
                            irq_update = true;
                        }
                        if c.cr & 0x1fff == 0 || just_one || !running(c.csr) {
                            break;
                        }
                    }
                }
            }
            self.ch[n] = c;
            if irq_update {
                self.irq_recalc(n);
            }
        }
    }

    fn maybe_start<B: Bus>(c: &mut Channel, mem: &mut B, prev_csr: u32) {
        if running(c.csr) && !running(prev_csr) {
            c.csr &= !0x100;
            if c.csr & 0x4000_0000 == 0 {
                c.cr &= !0x1fff;
                Self::descr_fetch(c, mem);
            }
        }
    }

    fn reg_write<B: Bus>(&mut self, mem: &mut B, n: usize, reg: u32, val: u32) {
        let c = &mut self.ch[n];
        let prev = c.csr;
        let (mut check_start, mut maybe) = (false, false);
        match reg {
            0 => {
                c.dar = val;
                if val != 0 && c.csr & 0x4000_0000 == 0 {
                    maybe = true;
                }
            }
            1 => {
                check_start = c.csr & 0x4000_0000 != 0;
                c.sar_written = true;
                c.sar = val;
            }
            2 => {
                check_start = c.csr & 0x4000_0000 != 0;
                c.tar_written = true;
                c.tar = val;
            }
            3 => {
                check_start = c.csr & 0x4000_0000 != 0;
                c.cr_written = true;
                c.cr = val;
            }
            _ => {
                let mut nv = ((prev & 0x0000_031f) | (val & 0xfcc0_0400)) & !(val & 0x0000_0217);
                if val & 0x0200_0000 != 0 {
                    nv |= 0x0400;
                } else if val & 0x0100_0000 != 0 {
                    nv &= !0x0400;
                }
                if nv & 0x0040_0000 != 0 {
                    nv = (nv & !0x8000_0000) | (prev & 0x8000_0000);
                }
                c.csr = nv;
                Self::maybe_start(c, mem, prev);
                if nv & 0x8000_0000 == 0 && prev & 0x8000_0000 != 0 {
                    Self::stop(c);
                }
                self.irq_recalc(n);
            }
        }
        let c = &mut self.ch[n];
        if check_start && c.sar_written && c.tar_written && c.cr_written {
            maybe = true;
        }
        if maybe {
            c.csr &= !0x08;
            Self::maybe_start(c, mem, prev);
        }
    }

    pub fn read(&self, off: u32) -> Option<u32> {
        let w = off >> 2;
        Some(match w >> 6 {
            0 => match w {
                0x28 => self.dalgn,
                0x3c => self.dint,
                0..=31 => self.ch[w as usize].csr,
                _ => return None,
            },
            1 | 17 => {
                let i = drcmr_line(w);
                *self.cmr.get(i)? as u32
            }
            2 | 3 => {
                let i = w - 128;
                let c = &self.ch[(i >> 2) as usize];
                match i & 3 {
                    0 => c.dar,
                    1 => c.sar,
                    2 => c.tar,
                    _ => c.cr,
                }
            }
            _ => return None,
        })
    }

    pub fn write<B: Bus>(&mut self, mem: &mut B, off: u32, val: u32) -> bool {
        let w = off >> 2;
        match w >> 6 {
            0 => match w {
                0x28 => self.dalgn = val,
                0x3c => {}
                0..=31 => self.reg_write(mem, w as usize, 4, val),
                _ => return false,
            },
            1 | 17 => {
                let i = drcmr_line(w);
                if i >= DREQ_LINES {
                    return false;
                }
                self.cmr[i] = val as u8;
            }
            2 | 3 => {
                let i = w - 128;
                self.reg_write(mem, (i >> 2) as usize, i & 3, val);
            }
            _ => return false,
        }
        true
    }
}

impl Default for Dma {
    fn default() -> Self {
        Self::new()
    }
}
