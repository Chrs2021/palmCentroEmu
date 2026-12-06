//! The OS timer (OSMR0-3, OSCR, OSSR, OWER, OIER), ticking once per eight instructions as in
//! uARM. The PXA27x's extra timers 4-11 read as zero, as they do in uARM. Ported from
//! pxa_TIMR.c.

use super::ic::{self, Ic};

#[derive(Default)]
pub struct Timer {
    osmr: [u32; 4],
    pub oscr: u32,
    oier: u32,
    ower: u32,
    ossr: u32,
    /// the watchdog (match 3 with OWER set) fired: the machine should reset
    pub watchdog: bool,
}

impl Timer {
    pub fn new() -> Timer {
        Timer::default()
    }

    fn update(&mut self, ic: &mut Ic) {
        for i in 0..4 {
            if self.oscr == self.osmr[i] {
                if i == 3 && self.ower != 0 {
                    self.watchdog = true;
                }
                if self.oier & (1 << i) != 0 {
                    self.ossr |= 1 << i;
                }
            }
        }
        for i in 0..4u8 {
            ic.set(ic::I_TIMR0 + i, self.ossr & (1 << i) != 0);
        }
    }

    #[inline]
    pub fn tick(&mut self, ic: &mut Ic) {
        self.oscr = self.oscr.wrapping_add(1);
        self.update(ic);
    }

    /// `k` ticks at once (the block cache's catch-up): a match fires if its register lies in
    /// the counts crossed, as k calls of tick would find it, and the lines are set once.
    pub fn advance(&mut self, ic: &mut Ic, k: u32) {
        if k == 0 {
            return;
        }
        let first = self.oscr.wrapping_add(1);
        for i in 0..4 {
            if self.osmr[i].wrapping_sub(first) < k {
                if i == 3 && self.ower != 0 {
                    self.watchdog = true;
                }
                if self.oier & (1 << i) != 0 {
                    self.ossr |= 1 << i;
                }
            }
        }
        self.oscr = self.oscr.wrapping_add(k);
        for i in 0..4u8 {
            ic.set(ic::I_TIMR0 + i, self.ossr & (1 << i) != 0);
        }
    }

    pub fn read(&self, off: u32) -> u32 {
        match off >> 2 {
            0..=3 => self.osmr[(off >> 2) as usize],
            4 => self.oscr,
            5 => self.ossr,
            6 => self.ower,
            7 => self.oier,
            _ => 0,
        }
    }

    pub fn write(&mut self, ic: &mut Ic, off: u32, val: u32) {
        match off >> 2 {
            0..=3 => {
                self.osmr[(off >> 2) as usize] = val;
                self.update(ic);
            }
            4 => self.oscr = val,
            5 => {
                self.ossr &= !val;
                self.update(ic);
            }
            6 => self.ower = val,
            7 => {
                self.oier = val;
                self.update(ic);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advance_is_ticks() {
        for (start, m, k) in [(0u32, 5u32, 8u32), (0, 9, 8), (0, 8, 8), (u32::MAX - 2, 2, 8), (10, 10, 8), (10, 11, 1)] {
            let (mut a, mut b) = (Timer::default(), Timer::default());
            let (mut ia, mut ib) = (Ic::new(), Ic::new());
            for t in [&mut a, &mut b] {
                t.oscr = start;
                t.osmr[1] = m;
                t.oier = 2;
            }
            for _ in 0..k {
                a.tick(&mut ia);
            }
            b.advance(&mut ib, k);
            assert_eq!((a.oscr, a.ossr), (b.oscr, b.ossr), "start {start} match {m} k {k}");
        }
    }
}
