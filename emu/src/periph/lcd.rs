//! The PXA LCD controller: registers, the channel-0 descriptor chain, palettes, and the frame
//! it scans out (as RGB565). Ported from uARM's pxa_LCD.c; the frame goes to `frame` for a
//! front end instead of to an SDL window. As in uARM, the controller runs a frame per three
//! calls of `frame_step` and only converts every `every`th frame to pixels.

use super::ic::{self, Ic};
use crate::Bus;

const UNMASKABLE: u16 = 0x7C8E;

/// frame steps (every 8192 cycles: 3174 a second at 26 MHz) between two frames drawn: 60 a
/// second
const SCAN_MIN_STEPS: u32 = 3174 / 60;

pub struct Lcd {
    lccr: [u32; 6],
    liicr: u32,
    trgbr: u32,
    tcr: u32,
    fbr: [u32; 7],
    fdadr: [u32; 7],
    fsadr: [u32; 7],
    fidr: [u32; 7],
    ldcmd: [u32; 7],
    lcsr: u16,
    int_mask: u16,
    /// PXA27x overlays: OVL1C1, OVL1C2, OVL2C1, OVL2C2, and LCSR1 (their status)
    ovl: [u32; 4],
    lcsr1: u32,
    state: u8,
    enb_changed: bool,
    palette: [u8; 512],
    frame_num: u32,
    /// convert every this many frames to pixels
    pub every: u32,
    /// frame steps since a frame was last drawn
    steps_since_scan: u32,
    pub width: u32,
    pub height: u32,
    /// the last frame scanned out, RGB565, width x height
    pub frame: Vec<u16>,
    /// counts frames written to `frame`
    pub frames_out: u64,
}

impl Lcd {
    pub fn new() -> Lcd {
        Lcd {
            lccr: [0; 6],
            liicr: 0,
            trgbr: 0,
            tcr: 0,
            fbr: [0; 7],
            fdadr: [0; 7],
            fsadr: [0; 7],
            fidr: [0; 7],
            ldcmd: [0; 7],
            lcsr: 0,
            int_mask: UNMASKABLE,
            ovl: [0; 4],
            lcsr1: 0,
            state: 0,
            enb_changed: false,
            palette: [0; 512],
            frame_num: 0,
            every: 4,
            steps_since_scan: u32::MAX,
            width: 0,
            height: 0,
            frame: Vec::new(),
            frames_out: 0,
        }
    }

    pub fn irq(&self) -> bool {
        self.lcsr & self.int_mask != 0 || (!crate::compat() && self.lcsr1 & !self.lccr[5] & 0x3f3f_3f3f != 0)
    }

    pub fn enabled(&self) -> bool {
        self.lccr[0] & 1 != 0
    }

    pub fn read(&self, off: u32) -> Option<u32> {
        let w = off >> 2;
        Some(match w {
            0..=5 => self.lccr[w as usize],
            // the PXA27x has FBR4 at 0x30 and LCSR1 at 0x34 (uARM's table stops at FBR3)
            12 if !crate::compat() => self.fbr[4],
            13 if !crate::compat() => self.lcsr1,
            20 if !crate::compat() => self.ovl[0],
            24 if !crate::compat() => self.ovl[1],
            28 if !crate::compat() => self.ovl[2],
            32 if !crate::compat() => self.ovl[3],
            8..=11 | 13 => self.fbr[(w - 8) as usize],
            68 | 69 => self.fbr[(w - 63) as usize],
            14 => self.lcsr as u32,
            15 => self.liicr,
            16 => self.trgbr,
            17 => self.tcr,
            128..=155 => {
                let (ch, r) = (((w - 128) / 4) as usize, (w - 128) % 4);
                match r {
                    0 => self.fdadr[ch],
                    1 => self.fsadr[ch],
                    2 => self.fidr[ch],
                    _ => self.ldcmd[ch],
                }
            }
            _ => 0,
        })
    }

    pub fn write(&mut self, ic: &mut Ic, off: u32, val: u32) {
        let w = off >> 2;
        match w {
            0 => {
                if (self.lccr[0] ^ val) & 1 != 0 {
                    self.enb_changed = true;
                }
                self.lccr[0] = val;
                let mut m = UNMASKABLE;
                if val & 0x0020_0000 != 0 {
                    m |= 0x0040;
                }
                if val & 0x0010_0000 != 0 {
                    m |= 0x0200;
                }
                if val & 0x0800 != 0 {
                    m |= 0x0001;
                }
                if val & 0x0040 != 0 {
                    m |= 0x0080;
                }
                if val & 0x0020 != 0 {
                    m |= 0x0030;
                }
                if val & 0x0010 != 0 {
                    m |= 0x0002;
                }
                self.int_mask = m;
            }
            1..=5 => self.lccr[w as usize] = val,
            12 if !crate::compat() => self.fbr[4] = val,
            13 if !crate::compat() => self.lcsr1 &= !val,
            20 if !crate::compat() => self.ovl[0] = val,
            24 if !crate::compat() => self.ovl[1] = val,
            28 if !crate::compat() => self.ovl[2] = val,
            32 if !crate::compat() => self.ovl[3] = val,
            8..=11 | 13 => self.fbr[(w - 8) as usize] = val,
            68 | 69 => self.fbr[(w - 63) as usize] = val,
            14 => self.lcsr &= !(val as u16),
            15 => self.liicr = val,
            16 => self.trgbr = val,
            17 => self.tcr = val,
            128 | 132 | 136 | 140 | 144 | 148 | 152 => self.fdadr[((w - 128) / 4) as usize] = val,
            _ => {}
        }
        ic.set(ic::I_LCD, self.irq());
    }

    /// One step of the controller's frame state machine.
    pub fn frame_step<B: Bus>(&mut self, mem: &mut B, ic: &mut Ic) {
        self.steps_since_scan = self.steps_since_scan.saturating_add(1);
        if self.enb_changed {
            if self.lccr[0] & 1 == 0 {
                self.lcsr |= 0x0080; // quick disable done
                self.state = 0;
                // the panel goes dark (the guest's display off: Power, Auto-off), not left
                // showing its last frame
                self.frame.iter_mut().for_each(|p| *p = 0);
            }
            self.enb_changed = false;
        }
        if self.lccr[0] & 1 != 0 {
            if self.lccr[0] & 0x400 != 0 {
                self.lcsr |= 0x0001;
                self.state = 0;
                self.lccr[0] &= !1;
                // a normal disable (DIS) darkens the panel as the quick one does
                self.frame.iter_mut().for_each(|p| *p = 0);
            } else {
                match self.state {
                    0 => {
                        let descr = if self.fbr[0] & 1 != 0 {
                            self.fbr[0] &= !1;
                            if self.fbr[0] & 2 != 0 {
                                self.lcsr |= 0x0200;
                            }
                            self.fbr[0] & !0xF
                        } else {
                            self.fdadr[0]
                        };
                        self.fdadr[0] = mem.read(descr, 4).unwrap_or(0);
                        self.fsadr[0] = mem.read(descr + 4, 4).unwrap_or(0);
                        self.fidr[0] = mem.read(descr + 8, 4).unwrap_or(0);
                        self.ldcmd[0] = mem.read(descr + 12, 4).unwrap_or(0);
                        self.state = 1;
                    }
                    1 => {
                        if self.ldcmd[0] & 0x0040_0000 != 0 {
                            self.lcsr |= 0x0002;
                        }
                        let len = (self.ldcmd[0] & 0x000F_FFFF) as usize;
                        if self.ldcmd[0] & 0x0400_0000 != 0 {
                            let len = len.min(self.palette.len());
                            for i in (0..len).step_by(4) {
                                let w = mem.read(self.fsadr[0] + i as u32, 4).unwrap_or(0);
                                for b in 0..4 {
                                    if i + b < len {
                                        self.palette[i + b] = (w >> (8 * b)) as u8;
                                    }
                                }
                            }
                        } else {
                            if !crate::compat() {
                                self.overlay_fetch(mem);
                            }
                            self.frame_num = self.frame_num.wrapping_add(1);
                            // and at most 60 a second of guest time (the controller here runs
                            // several hundred frames a second: drawing them all was 15% of a
                            // phone core at rest)
                            if (self.every <= 1 || self.frame_num % self.every == 0) && self.steps_since_scan >= SCAN_MIN_STEPS {
                                self.scan_out(mem, len);
                                self.steps_since_scan = 0;
                            }
                        }
                        self.state = 2;
                    }
                    _ => {
                        if self.ldcmd[0] & 0x0020_0000 != 0 {
                            self.lcsr |= 0x0100;
                        }
                        self.state = 0;
                    }
                }
            }
        }
        ic.set(ic::I_LCD, self.irq());
    }

    /// Overlay 2 on: load its channels' descriptors (2, 3, 4: Y or RGB, Cb, Cr) for this frame,
    /// taking a branch (FBRn) when one is set, and post their start/end of frame in LCSR1.
    fn overlay_fetch<B: Bus>(&mut self, mem: &mut B) {
        if self.ovl[2] & 0x8000_0000 == 0 {
            return;
        }
        let planar = (self.ovl[3] >> 20) & 7 >= 2;
        for ch in 2..if planar { 5 } else { 3 } {
            let descr = if self.fbr[ch] & 1 != 0 {
                self.fbr[ch] &= !1;
                self.lcsr1 |= 1 << (16 + ch - 1);
                self.fbr[ch] & !0xF
            } else {
                self.fdadr[ch]
            };
            if descr == 0 {
                continue;
            }
            self.fdadr[ch] = mem.read(descr, 4).unwrap_or(0);
            self.fsadr[ch] = mem.read(descr + 4, 4).unwrap_or(0);
            self.fidr[ch] = mem.read(descr + 8, 4).unwrap_or(0);
            self.ldcmd[ch] = mem.read(descr + 12, 4).unwrap_or(0);
            self.lcsr1 |= 1 << (ch - 1) | 1 << (8 + ch - 1);
        }
    }

    /// Draw overlay 2 over the base frame (formats: RGB565, planar YCbCr 4:4:4, 4:2:2, 4:2:0).
    fn overlay_draw<B: Bus>(&self, mem: &mut B, out: &mut [u16], w: u32, h: u32) {
        let (c1, c2) = (self.ovl[2], self.ovl[3]);
        if c1 & 0x8000_0000 == 0 {
            return;
        }
        let (ow, oh) = ((c1 & 0x3ff) + 1, ((c1 >> 10) & 0x3ff) + 1);
        let (ox, oy) = (c2 & 0x3ff, (c2 >> 10) & 0x3ff);
        let fmt = (c2 >> 20) & 7;
        let read_plane = |mem: &mut B, addr: u32, n: u32| -> Vec<u8> {
            let mut v = Vec::with_capacity(n as usize);
            for i in (0..n).step_by(4) {
                v.extend_from_slice(&mem.read(addr + i, 4).unwrap_or(0).to_le_bytes());
            }
            v
        };
        let (cw, chh) = match fmt {
            2 => (ow, oh),
            3 => (ow.div_ceil(2), oh),
            4 => (ow.div_ceil(2), oh.div_ceil(2)),
            _ => (0, 0),
        };
        let planes = if fmt >= 2 {
            Some((read_plane(mem, self.fsadr[2], ow * oh), read_plane(mem, self.fsadr[3], cw * chh), read_plane(mem, self.fsadr[4], cw * chh)))
        } else {
            None
        };
        let rgb = if fmt == 0 { Some(read_plane(mem, self.fsadr[2], ow * oh * 2)) } else { None };
        for y in 0..oh {
            let sy = oy + y;
            if sy >= h {
                break;
            }
            for x in 0..ow {
                let sx = ox + x;
                if sx >= w {
                    break;
                }
                let px = if let Some((yp, cb, cr)) = planes.as_ref() {
                    let ci = match fmt {
                        2 => (y * ow + x) as usize,
                        3 => (y * cw + x / 2) as usize,
                        _ => ((y / 2) * cw + x / 2) as usize,
                    };
                    let yy = *yp.get((y * ow + x) as usize).unwrap_or(&16) as i32 - 16;
                    let u = *cb.get(ci).unwrap_or(&128) as i32 - 128;
                    let v = *cr.get(ci).unwrap_or(&128) as i32 - 128;
                    let r = ((298 * yy + 409 * v + 128) >> 8).clamp(0, 255) as u16;
                    let g = ((298 * yy - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u16;
                    let b = ((298 * yy + 516 * u + 128) >> 8).clamp(0, 255) as u16;
                    (r >> 3) << 11 | (g >> 2) << 5 | b >> 3
                } else if let Some(p) = rgb.as_ref() {
                    let i = ((y * ow + x) * 2) as usize;
                    u16::from_le_bytes([*p.get(i).unwrap_or(&0), *p.get(i + 1).unwrap_or(&0)])
                } else {
                    continue;
                };
                out[(sy * w + sx) as usize] = px;
            }
        }
    }

    fn scan_out<B: Bus>(&mut self, mem: &mut B, len: usize) {
        let w = (self.lccr[1] & 0x3ff) + 1;
        let h = (self.lccr[2] & 0x3ff) + 1;
        if w != self.width || h != self.height {
            self.width = w;
            self.height = h;
            self.frame = vec![0; (w * h) as usize];
        }
        let pal = |i: usize| u16::from_le_bytes([self.palette[i * 2], self.palette[i * 2 + 1]]);
        let mut out: Vec<u16> = Vec::with_capacity((w * h) as usize);
        let bpp = (self.lccr[3] >> 24) & 7;
        let mut addr = self.fsadr[0];
        for _ in 0..len / 4 {
            if out.len() >= (w * h) as usize {
                break;
            }
            let word = mem.read(addr, 4).unwrap_or(0);
            addr = addr.wrapping_add(4);
            match bpp {
                0..=3 => {
                    let bits = 1u32 << bpp;
                    let mask = (1u32 << bits) - 1;
                    for b in word.to_le_bytes() {
                        for j in (0..8).step_by(bits as usize) {
                            out.push(pal(((b as u32 >> j) & mask) as usize));
                        }
                    }
                }
                4 => {
                    out.push(word as u16);
                    out.push((word >> 16) as u16);
                }
                _ => {}
            }
        }
        let total = (w * h) as usize;
        if out.len() >= total {
            out.truncate(total);
            if !crate::compat() {
                self.overlay_draw(mem, &mut out, w, h);
            }
            self.frame = out;
            self.frames_out += 1;
        }
    }
}

impl Default for Lcd {
    fn default() -> Self {
        Self::new()
    }
}
