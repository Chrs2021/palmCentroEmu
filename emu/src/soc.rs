//! The PXA270 system: the memory map, the peripherals, and the run loop that interleaves them
//! with the CPU on the same instruction counts uARM uses (socPXA.c).

use crate::cpu::{Cpu, Event, CPUID_PXA270};
use crate::periph::ac97::Ac97;
use crate::periph::dma::{self, Dma, DmaReq, DREQ_LINES};
use crate::periph::gpio::Gpio;
use crate::periph::ic::{self, Ic};
use crate::periph::kpc::Kpc;
use crate::periph::lcd::Lcd;
use crate::periph::misc::{I2c, I2s, Imc, MemCtrl, PwrClk, Pwm, Ssp, Udc};
use crate::periph::nand::Nand;
use crate::periph::rtc::Rtc;
use crate::periph::timer::Timer;
use crate::periph::uart::Uart;
use crate::Bus;
use std::collections::HashSet;

pub const RAM_BASE: u32 = 0xA000_0000;
pub const SRAM_BASE: u32 = 0x5C00_0000;
pub const SRAM_SIZE: u32 = 0x0004_0000;

/// Everything on the bus except the CPU.
pub struct Soc {
    pub rom: Vec<u8>,
    pub ram: Vec<u8>,
    pub sram: Vec<u8>,
    pub ic: Ic,
    pub dma: Option<Box<Dma>>,
    pub dreq: DmaReq,
    pub gpio: Gpio,
    pub timer: Timer,
    /// the core's performance monitor (CP14 CRm 1 and 2)
    pub pmu: Pmu,
    pub rtc: Rtc,
    pub lcd: Lcd,
    pub ac97: Ac97,
    pub kpc: Kpc,
    pub ffuart: Uart,
    pub btuart: Uart,
    pub stuart: Uart,
    pub i2c: I2c,
    pub pwr_i2c: I2c,
    pub ssp: [Ssp; 3],
    pub i2s: I2s,
    pub udc: Udc,
    pub memctrl: MemCtrl,
    pub pwrclk: PwrClk,
    pub pwm: [Pwm; 4],
    pub imc: Imc,
    /// the MMC/SD controller and its card
    pub mmc: crate::periph::mmc::Mmc,
    /// the camera interface (the sensor sits on the I2C bus)
    pub qci: crate::periph::qci::Qci,
    /// the USB host controller (OHCI); the Centro's radio is on its port 1
    pub ohci: crate::periph::ohci::Ohci,
    /// unmapped reads give 0 and writes are dropped, instead of an external abort
    pub lenient: bool,
    /// log every access to an unmapped address (each 4 KB page once)
    pub warned: HashSet<u32>,
    /// the first unmapped access, for a caller that wants to stop on it
    pub unmapped: Option<(u32, bool)>,
    /// log accesses to these 64 KB I/O blocks (PALM_IO_LOG=0x48000000,0x40f00000)
    pub io_log: Vec<u32>,
    /// the instruction being run, for the I/O log
    pub pc: u32,
    /// log RAM writes in this physical range (PALM_RAM_WATCH=lo-hi)
    pub ram_watch: Option<(u32, u32)>,
    /// PALM_RAM_WATCH_VAL=hex: a watched write of this value dumps PALM_ABORT_TAIL's history
    pub watch_val: Option<u32>,
    pub watch_hit: bool,
    /// log ROM (NOR) reads in this physical range (PALM_ROM_WATCH=lo-hi)
    pub rom_watch: Option<(u32, u32)>,
    /// raw NAND on chip select 5 (0x14000000): A24 is CLE, A23 ALE
    pub nand: Option<Nand>,
    /// devices not modelled yet, kept as registers that hold what is written (base, bytes)
    pub scratch: Vec<(u32, Vec<u8>)>,
    /// a 1-Wire master in a board device: (base, master), e.g. the 755p ASIC's battery bus
    pub onewire: Option<(u32, crate::periph::onewire::Ds1wm)>,
    /// a 1-Wire bus bit-banged on a GPIO: (pin, bus), the Centro's battery gauge
    pub sw1w: Option<(u32, crate::periph::onewire::SwOneWire)>,
    /// an mDOC H3 window over the start of chip select 0 (the Centro)
    pub doch: Option<crate::periph::doch::Doch>,
    /// bring-up: the first PALM_CS0_WINDOW bytes of chip select 0 as logged plain registers
    pub cs0_window: u32,
    pub cs0_regs: Vec<u8>,
    /// the GPIO the NAND's ready/busy line drives (high = ready)
    pub nand_ready_gpio: Option<u32>,
}

impl Soc {
    pub fn new(mut rom: Vec<u8>, ram_size: usize) -> Soc {
        // whole cache lines, so an instruction fetch near the end can fill its line
        rom.resize(rom.len().div_ceil(32) * 32, 0);
        let cs0_regs = {
            let mut v = rom.get(..0x10000).unwrap_or(&rom[..]).to_vec();
            v.resize(0x10000, 0xff);
            v
        };
        let mut ic = Ic::new();
        let mut dreq = DmaReq([false; DREQ_LINES]);
        let ssp = [
            Ssp::new(ic::I_SSP, dma::CMR_SSP_RX, &mut dreq, &mut ic),
            Ssp::new(ic::I_SSP2, dma::CMR_SSP2_RX, &mut dreq, &mut ic),
            Ssp::new(ic::I_SSP3, dma::CMR_SSP3_RX, &mut dreq, &mut ic),
        ];
        let mmc = crate::periph::mmc::Mmc::new(&mut ic, &mut dreq);
        Soc {
            rom,
            ram: vec![0; ram_size],
            sram: vec![0; SRAM_SIZE as usize],
            ic,
            dma: Some(Box::new(Dma::new())),
            dreq,
            gpio: Gpio::new(),
            timer: Timer::new(),
            pmu: Pmu::default(),
            rtc: Rtc::new(),
            lcd: Lcd::new(),
            ac97: Ac97::new(),
            kpc: Kpc::new(),
            ffuart: Uart::new(ic::I_FFUART),
            btuart: Uart::new(ic::I_BTUART),
            stuart: Uart::new(ic::I_STUART),
            i2c: I2c::new(ic::I_I2C),
            pwr_i2c: I2c::new(ic::I_PWR_I2C),
            ssp,
            i2s: I2s::new(),
            udc: Udc::new(),
            memctrl: MemCtrl::new(),
            pwrclk: PwrClk::new(),
            pwm: Default::default(),
            imc: Imc::default(),
            mmc,
            ohci: crate::periph::ohci::Ohci::new(),
            qci: crate::periph::qci::Qci::new(std::rc::Rc::new(std::cell::RefCell::new(crate::periph::qci::Mt9m112::new()))),
            lenient: false,
            warned: HashSet::new(),
            unmapped: None,
            io_log: std::env::var("PALM_IO_LOG")
                .map(|v| v.split(',').filter_map(|x| u32::from_str_radix(x.trim().trim_start_matches("0x"), 16).ok()).map(|a| a & 0xFFFF_0000).collect())
                .unwrap_or_default(),
            pc: 0,
            nand: None,
            scratch: Vec::new(),
            nand_ready_gpio: None,
            onewire: None,
            sw1w: None,
            doch: None,
            cs0_window: std::env::var("PALM_CS0_WINDOW").ok().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0),
            cs0_regs,
            rom_watch: std::env::var("PALM_ROM_WATCH").ok().and_then(|v| {
                let (a, b) = v.split_once('-')?;
                Some((u32::from_str_radix(a.trim_start_matches("0x"), 16).ok()?, u32::from_str_radix(b.trim_start_matches("0x"), 16).ok()?))
            }),
            watch_val: std::env::var("PALM_RAM_WATCH_VAL").ok().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()),
            watch_hit: false,
            ram_watch: std::env::var("PALM_RAM_WATCH").ok().and_then(|v| {
                let (a, b) = v.split_once('-')?;
                Some((u32::from_str_radix(a.trim_start_matches("0x"), 16).ok()?, u32::from_str_radix(b.trim_start_matches("0x"), 16).ok()?))
            }),
        }
    }

    #[inline(always)]
    fn ram_off(&self, pa: u32) -> Option<usize> {
        // the RAM, then its mirror (the RAM probe expects it to repeat)
        let off = pa.wrapping_sub(RAM_BASE) as usize;
        let n = self.ram.len();
        if off < 2 * n {
            Some(off % n)
        } else {
            None
        }
    }

    fn unmapped(&mut self, pa: u32, write: bool, size: u32) -> bool {
        if self.warned.insert(pa >> 12) {
            eprintln!("bus: {} of {} bytes at unmapped 0x{:08x}{}", if write { "write" } else { "read" }, size, pa, if self.lenient { " (ignored)" } else { "" });
        }
        if self.unmapped.is_none() {
            self.unmapped = Some((pa, write));
        }
        self.lenient
    }

    fn with_dma<R>(&mut self, f: impl FnOnce(&mut Dma, &mut Soc) -> R) -> Option<R> {
        let mut d = self.dma.take()?;
        let r = f(&mut d, self);
        let irq = d.irq();
        self.dma = Some(d);
        self.ic.set(ic::I_DMA, irq);
        Some(r)
    }

    /// One step of each periodic piece that runs on DMA timing (every 256 instructions).
    pub fn dma_periodic(&mut self) {
        self.with_dma(|d, soc| {
            // the request lines are copied first: a transfer may change them
            let req = DmaReq(soc.dreq.0);
            d.periodic(soc, &req)
        });
    }

    pub fn lcd_step(&mut self) {
        let mut view = MemView { ram: &self.ram, sram: &self.sram };
        self.lcd.frame_step(&mut view, &mut self.ic);
    }
}

fn rd(buf: &[u8], off: usize, size: u32) -> Option<u32> {
    let b = buf.get(off..off + size as usize)?;
    Some(match size {
        1 => b[0] as u32,
        2 => u16::from_le_bytes([b[0], b[1]]) as u32,
        _ => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
    })
}

fn wr(buf: &mut [u8], off: usize, size: u32, val: u32) -> bool {
    let Some(b) = buf.get_mut(off..off + size as usize) else { return false };
    match size {
        1 => b[0] = val as u8,
        2 => b.copy_from_slice(&(val as u16).to_le_bytes()),
        _ => b.copy_from_slice(&val.to_le_bytes()),
    }
    true
}

/// Plain memory only, for the LCD controller's fetches.
struct MemView<'a> {
    ram: &'a [u8],
    sram: &'a [u8],
}

impl Bus for MemView<'_> {
    fn read(&mut self, pa: u32, size: u32) -> Option<u32> {
        let off = pa.wrapping_sub(RAM_BASE) as usize;
        if off < 2 * self.ram.len() {
            return rd(self.ram, off % self.ram.len(), size);
        }
        let off = pa.wrapping_sub(SRAM_BASE) as usize;
        if off < self.sram.len() {
            return rd(self.sram, off, size);
        }
        None
    }
    fn write(&mut self, _: u32, _: u32, _: u32) -> bool {
        false
    }
    fn read_line(&mut self, _: u32) -> Option<[u32; 8]> {
        None
    }
    fn mrc(&mut self, _: u8, _: bool, _: u8, _: u8, _: u8, _: u8) -> Option<u32> {
        None
    }
    fn mcr(&mut self, _: u8, _: bool, _: u8, _: u8, _: u8, _: u8, _: u32) -> bool {
        false
    }
    fn irq(&self) -> bool {
        false
    }
    fn fiq(&self) -> bool {
        false
    }
}

impl Bus for Soc {
    #[inline]
    fn read(&mut self, pa: u32, size: u32) -> Option<u32> {
        if let Some(off) = self.ram_off(pa) {
            return rd(&self.ram, off, size);
        }
        if pa < 0x2000 {
            if let Some(d) = self.doch.as_mut() {
                return Some(d.read(pa, size));
            }
        }
        if pa < self.cs0_window {
            let v = rd(&self.cs0_regs, pa as usize, size);
            eprintln!("cs0: pc {:08x} read{size} {pa:05x} -> {:x}", self.pc, v.unwrap_or(0));
            return v;
        }
        if (pa as usize) < self.rom.len() {
            if let Some((lo, hi)) = self.rom_watch {
                if pa >= lo && pa < hi {
                    eprintln!("romr: pc {:08x} read{size} {pa:08x} -> {:08x}", self.pc, rd(&self.rom, pa as usize, size).unwrap_or(0));
                }
            }
            return rd(&self.rom, pa as usize, size);
        }
        let v = self.read_io(pa, size);
        if !self.io_log.is_empty() && self.io_log.contains(&(pa & 0xFFFF_0000)) {
            eprintln!("io: pc {:08x} read{size} {pa:08x} -> {}", self.pc, v.map(|x| format!("{x:08x}")).unwrap_or("fail".into()));
        }
        if v.is_none() && self.unmapped(pa, false, size) {
            // past the internal SRAM, an undriven bus reads as ones
            return Some(if (0x5C04_0000..0x6000_0000).contains(&pa) { u32::MAX >> (32 - 8 * size) } else { 0 });
        }
        v
    }

    #[inline]
    fn write(&mut self, pa: u32, size: u32, val: u32) -> bool {
        if let Some(off) = self.ram_off(pa) {
            if let Some((lo, hi)) = self.ram_watch {
                if pa >= lo && pa < hi {
                    eprintln!("ramw: pc {:08x} [{pa:08x}] <- {val:08x}", self.pc);
                    if self.watch_val == Some(val) {
                        self.watch_hit = true;
                    }
                }
            }
            return wr(&mut self.ram, off, size, val);
        }
        if pa < 0x2000 {
            if let Some(d) = self.doch.as_mut() {
                d.write(pa, size, val);
                return true;
            }
        }
        if pa < self.cs0_window {
            eprintln!("cs0: pc {:08x} write{size} {pa:05x} <- {val:x}", self.pc);
            return wr(&mut self.cs0_regs, pa as usize, size, val);
        }
        if (pa as usize) < self.rom.len() {
            // NOR ignores a write that isn't a command sequence; uARM fails it (RomWriteError),
            // which the guest sees as a bus abort, and compat mode keeps that
            if crate::compat() {
                return false;
            }
            if self.warned.insert(pa & !0xFFFF) {
                eprintln!("bus: write to flash at 0x{pa:08x} ignored");
            }
            return true;
        }
        let ok = self.write_io(pa, size, val);
        if !self.io_log.is_empty() && self.io_log.contains(&(pa & 0xFFFF_0000)) {
            eprintln!("io: pc {:08x} write{size} {pa:08x} <- {val:08x}{}", self.pc, if ok { "" } else { " (fail)" });
        }
        ok || self.unmapped(pa, true, size)
    }

    /// RAM (and its mirror) read-write and the ROM read-only, as plain memory for the JIT's
    /// direct accesses; not while a RAM or ROM watch is on, nor where the DiskOnChip or the
    /// CS0 window sits over the ROM
    fn host_page(&mut self, pa: u32) -> Option<(*mut u8, bool)> {
        if let Some(off) = self.ram_off(pa) {
            if self.ram_watch.is_some() || off + 1024 > self.ram.len() {
                return None;
            }
            // SAFETY: in bounds; the RAM is never reallocated
            return Some((unsafe { self.ram.as_mut_ptr().add(off) }, true));
        }
        let a = pa as usize;
        if pa >= 0x2000 && pa >= self.cs0_window && self.rom_watch.is_none() && a + 1024 <= self.rom.len() {
            // SAFETY: in bounds; read only (writes go through write, which ignores them)
            return Some((unsafe { self.rom.as_mut_ptr().add(a) }, false));
        }
        None
    }

    fn read_line(&mut self, pa: u32) -> Option<[u32; 8]> {
        let mut out = [0u32; 8];
        let (buf, off): (&[u8], usize) = if let Some(off) = self.ram_off(pa) {
            (&self.ram, off)
        } else if (pa as usize) < self.rom.len() {
            (&self.rom, pa as usize)
        } else if pa.wrapping_sub(SRAM_BASE) < SRAM_SIZE {
            (&self.sram, (pa - SRAM_BASE) as usize)
        } else {
            return None;
        };
        for (i, w) in out.iter_mut().enumerate() {
            *w = rd(buf, off + i * 4, 4)?;
        }
        Some(out)
    }

    fn mrc(&mut self, cp: u8, two: bool, op1: u8, crn: u8, crm: u8, op2: u8) -> Option<u32> {
        if two {
            return None;
        }
        match cp {
            6 if crm == 0 && op1 == 0 && op2 == 0 => self.ic.mrc(crn),
            7 if op1 == 0 && op2 == 0 && crn == 4 => Some(0), // PSFS
            14 if crm == 1 || crm == 2 => self.pmu.access(true, crn, crm, op1, op2, 0, self.timer.oscr),
            14 => self.pwrclk.cp14(true, crn, crm, op1, op2, 0),
            _ => None,
        }
    }

    fn mcr(&mut self, cp: u8, two: bool, op1: u8, crn: u8, crm: u8, op2: u8, val: u32) -> bool {
        if two {
            return false;
        }
        match cp {
            6 if crm == 0 && op1 == 0 && op2 == 0 => self.ic.mcr(crn, val),
            14 if crm == 1 || crm == 2 => self.pmu.access(false, crn, crm, op1, op2, val, self.timer.oscr).is_some(),
            14 => self.pwrclk.cp14(false, crn, crm, op1, op2, val).is_some(),
            _ => false,
        }
    }

    #[inline(always)]
    fn irq(&self) -> bool {
        self.ic.irq
    }

    #[inline(always)]
    fn fiq(&self) -> bool {
        self.ic.fiq
    }
}

impl Soc {
    /// Mirror the NAND's ready/busy line onto its GPIO.
    pub fn nand_ready_sync(&mut self) {
        if let (Some(n), Some(pin)) = (self.nand.as_ref(), self.nand_ready_gpio) {
            let r = n.ready();
            if self.gpio.level(pin) != r {
                self.gpio.set_input(&mut self.ic, pin, r);
            }
        }
    }

    fn read_io(&mut self, pa: u32, size: u32) -> Option<u32> {
        let w4 = size == 4;
        let (base, off) = (pa & 0xFFFF_0000, pa & 0xFFFF);
        match base {
            0x4000_0000 if off < 0x2000 && w4 => self.dma.as_ref()?.read(off),
            0x4010_0000 if size == 4 && off == 0 && self.ffuart.wide() => self.ffuart.read_rbr32(&mut self.ic),
            0x4010_0000 if size != 2 => Some(self.ffuart.read(&mut self.ic, off)),
            0x4020_0000 if size == 4 && off == 0 && self.btuart.wide() => self.btuart.read_rbr32(&mut self.ic),
            0x4020_0000 if size != 2 => Some(self.btuart.read(&mut self.ic, off)),
            0x4070_0000 if size == 4 && off == 0 && self.stuart.wide() => self.stuart.read_rbr32(&mut self.ic),
            0x4070_0000 if size != 2 => Some(self.stuart.read(&mut self.ic, off)),
            0x4030_0000 if (0x1680..0x16a4).contains(&off) && w4 => self.i2c.read(&mut self.ic, off - 0x1680),
            0x4040_0000 if w4 => self.i2s.read(&mut self.ic, &mut self.dreq, off),
            0x4050_0000 if size != 1 => self.ac97.read(&mut self.ic, &mut self.gpio, &mut self.dreq, off),
            0x4060_0000 if off < 0x1000 && w4 => self.udc.read(off),
            0x4090_0000 if off < 0x1000 && w4 => Some(self.rtc.read(off)),
            0x40A0_0000 if w4 => Some(self.timer.read(off)),
            0x40B0_0000 if off < 0x20 && w4 => Some(self.pwm[(off >> 4) as usize * 2].read(off)),
            0x40C0_0000 if off < 0x20 && w4 => Some(self.pwm[(off >> 4) as usize * 2 + 1].read(off)),
            0x40D0_0000 if w4 => self.ic.read(off),
            0x40E0_0000 if off < 0x1000 => {
                if let Some((pin, bus)) = self.sw1w.as_ref() {
                    // the line reads low while the gauge pulls it down
                    let low = bus.slave_low(self.timer.oscr);
                    let pin = *pin;
                    if self.gpio.level(pin) == low && !self.gpio.is_output(pin) {
                        self.gpio.set_input(&mut self.ic, pin, !low);
                    }
                }
                self.gpio.read(off, size)
            }
            0x40F0_0000 if off < 0x180 && w4 => self.pwrclk.pwr_read(off),
            0x40F0_0000 if (0x180..0x1a4).contains(&off) && w4 => self.pwr_i2c.read(&mut self.ic, off - 0x180),
            0x4100_0000 if w4 => self.ssp[0].read(&mut self.ic, &mut self.dreq, off),
            0x4170_0000 if w4 => self.ssp[1].read(&mut self.ic, &mut self.dreq, off),
            0x4190_0000 if w4 => self.ssp[2].read(&mut self.ic, &mut self.dreq, off),
            0x4130_0000 if off < 0x1000 && w4 => Some(self.pwrclk.clk_read(off)),
            0x4110_0000 if off < 0x1000 => self.mmc.read(&mut self.ic, &mut self.dreq, off),
            0x5000_0000 if off < 0x40 => self.qci.read(&mut self.ic, &mut self.dreq, off, size),
            0x4C00_0000 if off < 0x70 && w4 => Some(self.ohci.read(off)),
            0x4150_0000 if off < 0x4c && w4 => self.kpc.read(&mut self.ic, off),
            0x4400_0000 if off < 0x1000 && w4 => self.lcd.read(off),
            0x4800_0000 if off < 0x4000 && w4 => self.memctrl.read(off),
            0x5800_0000 if off < 0x0c && w4 => Some(self.imc.read(off)),
            _ => {
                if pa.wrapping_sub(SRAM_BASE) < SRAM_SIZE {
                    return rd(&self.sram, (pa - SRAM_BASE) as usize, size);
                }
                if (0x1400_0000..0x1800_0000).contains(&pa) {
                    if let Some(n) = self.nand.as_mut() {
                        // an 8-bit chip on D0-D7 of a 16-bit bus: one byte per 16-bit bus cycle,
                        // so a word access takes two bytes, landing in bits 0-7 and 16-23 (the
                        // OS's page copy unpacks LDM words that way)
                        let lo = n.read() as u32;
                        return Some(if size == 4 { lo | (n.read() as u32) << 16 } else { lo });
                    }
                }
                if let Some((b, ow)) = self.onewire.as_mut() {
                    if pa.wrapping_sub(*b) < 0x10 {
                        return Some(ow.read(pa - *b));
                    }
                }
                for (b, m) in self.scratch.iter() {
                    if pa.wrapping_sub(*b) < m.len() as u32 {
                        return rd(m, (pa - b) as usize, size);
                    }
                }
                None
            }
        }
    }

    fn write_io(&mut self, pa: u32, size: u32, val: u32) -> bool {
        let w4 = size == 4;
        let (base, off) = (pa & 0xFFFF_0000, pa & 0xFFFF);
        match base {
            0x4000_0000 if off < 0x2000 && w4 => self.with_dma(|d, soc| d.write(soc, off, val)).unwrap_or(false),
            0x4010_0000 if size != 2 => {
                if !(size == 4 && off == 0 && self.ffuart.write_thr32(&mut self.ic, val)) {
                    self.ffuart.write(&mut self.ic, off, val);
                }
                true
            }
            0x4020_0000 if size != 2 => {
                if !(size == 4 && off == 0 && self.btuart.write_thr32(&mut self.ic, val)) {
                    self.btuart.write(&mut self.ic, off, val);
                }
                true
            }
            0x4070_0000 if size != 2 => {
                if !(size == 4 && off == 0 && self.stuart.write_thr32(&mut self.ic, val)) {
                    self.stuart.write(&mut self.ic, off, val);
                }
                true
            }
            0x4030_0000 if (0x1680..0x16a4).contains(&off) && w4 => self.i2c.write(&mut self.ic, off - 0x1680, val),
            0x4040_0000 if w4 => self.i2s.write(&mut self.ic, &mut self.dreq, off, val),
            0x4050_0000 if size != 1 => self.ac97.write(&mut self.ic, &mut self.gpio, &mut self.dreq, off, val),
            0x4060_0000 if off < 0x1000 && w4 => self.udc.write(off, val),
            0x4090_0000 if off < 0x1000 && w4 => {
                self.rtc.write(&mut self.ic, off, val);
                true
            }
            0x40A0_0000 if w4 => {
                self.timer.write(&mut self.ic, off, val);
                true
            }
            0x40B0_0000 if off < 0x20 && w4 => {
                self.pwm[(off >> 4) as usize * 2].write(off, val);
                true
            }
            0x40C0_0000 if off < 0x20 && w4 => {
                self.pwm[(off >> 4) as usize * 2 + 1].write(off, val);
                true
            }
            0x40D0_0000 if w4 => self.ic.write(off, val),
            0x40E0_0000 if off < 0x1000 => {
                let ok = self.gpio.write(&mut self.ic, off, size, val);
                if let Some((pin, bus)) = self.sw1w.as_mut() {
                    let low = self.gpio.is_output(*pin) && !self.gpio.level(*pin);
                    bus.master(low, self.timer.oscr);
                }
                ok
            }
            0x40F0_0000 if off < 0x180 && w4 => self.pwrclk.pwr_write(off, val),
            0x40F0_0000 if (0x180..0x1a4).contains(&off) && w4 => self.pwr_i2c.write(&mut self.ic, off - 0x180, val),
            0x4100_0000 if w4 => self.ssp[0].write(&mut self.ic, &mut self.dreq, off, val),
            0x4170_0000 if w4 => self.ssp[1].write(&mut self.ic, &mut self.dreq, off, val),
            0x4190_0000 if w4 => self.ssp[2].write(&mut self.ic, &mut self.dreq, off, val),
            0x4110_0000 if off < 0x1000 => self.mmc.write(&mut self.ic, &mut self.dreq, off, val),
            0x5000_0000 if off < 0x40 => self.qci.write(&mut self.ic, &mut self.dreq, off, val, self.timer.oscr),
            0x4C00_0000 if off < 0x70 && w4 => {
                self.ohci.write(&mut self.ic, off, val);
                true
            }
            0x4130_0000 if off < 0x1000 && w4 => {
                self.pwrclk.clk_write(off, val);
                true
            }
            0x4150_0000 if off < 0x4c && w4 => self.kpc.write(&mut self.ic, off, val),
            0x4400_0000 if off < 0x1000 && w4 => {
                self.lcd.write(&mut self.ic, off, val);
                true
            }
            0x4800_0000 if off < 0x4000 && w4 => self.memctrl.write(off, val),
            0x5800_0000 if off < 0x0c && w4 => self.imc.write(off, val),
            _ => {
                if pa.wrapping_sub(SRAM_BASE) < SRAM_SIZE {
                    return wr(&mut self.sram, (pa - SRAM_BASE) as usize, size, val);
                }
                if (0x1400_0000..0x1800_0000).contains(&pa) {
                    if let Some(n) = self.nand.as_mut() {
                        let (cle, ale) = (pa & 0x0100_0000 != 0, pa & 0x0080_0000 != 0);
                        n.write(cle, ale, val as u8);
                        if size == 4 {
                            n.write(cle, ale, (val >> 16) as u8);
                        }
                        self.nand_ready_sync();
                        return true;
                    }
                }
                if let Some((b, ow)) = self.onewire.as_mut() {
                    if pa.wrapping_sub(*b) < 0x10 {
                        ow.write(pa - *b, val);
                        return true;
                    }
                }
                for (b, m) in self.scratch.iter_mut() {
                    if pa.wrapping_sub(*b) < m.len() as u32 {
                        return wr(m, (pa - *b) as usize, size, val);
                    }
                }
                false
            }
        }
    }
}

/// Why `Machine::run` returned before its instruction budget ran out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunStop {
    /// the budget ran out
    Budget,
    /// the guest went to sleep; `wake` resumes it
    Sleeping,
    /// an unmapped access (strict mode)
    Unmapped(u32, bool),
}

/// The CPU and the SoC, and the instruction counter that paces the peripherals.
pub struct Machine {
    pub cpu: Cpu,
    pub soc: Soc,
    pub cycles: u64,
    /// stop at the first unmapped access instead of raising an abort
    pub stop_on_unmapped: bool,
    /// print every instruction (slow)
    pub trace: bool,
    /// PALM_SAMPLE=N: print the CPU state every N instructions (to compare with uARM)
    pub sample: u64,
    /// PALM_TRACE_FROM=a-b: print every instruction from cycle a to b
    pub trace_from: Option<(u64, u64)>,
    /// PALM_TRACE_AT=pc,n: trace n instructions from the first time pc is reached
    pub trace_at: Option<(u32, u64)>,
    /// PALM_POKE=pc,va,value: write a word at va the first time pc is reached
    pub poke: Option<(u32, u32, u32)>,
    /// a ROM card booted without its boot stages: on a wake from sleep, do the IPL's part
    /// (restart the card; its DAL resumes from the block it left in PSPR)
    pub resume_from_pspr: bool,
    /// guest instructions a second (the front end's --mips), for time that passes in sleep
    pub ips: u64,
    hund_acc: u64,
    /// guest time owed to the AC97 codec's DAC, in instruction-hertz
    pcm_acc: u64,
    /// where the OS card starts (the CPU's first instruction on a cold boot)
    pub card_entry: u32,
    /// keep the last this-many instructions and print them at the first abort or undefined
    /// instruction (a flight recorder for bring-up); 0 = off
    pub abort_tail: usize,
    tail: std::collections::VecDeque<[u32; 17]>,
    pub aborted: bool,
    /// keep recording after the first abort (PALM_SLEEP_TAIL)
    pub keep_tail: bool,
    /// PALM_BREAK=pc[,count[,cycle]]: print the CPU state each time this PC is reached
    pub break_pc: Option<u32>,
    /// PALM_LOGFN=addr:reg,...: when the PC reaches addr, print the C string register reg points
    /// to (a guest logging function's format or name argument) and r3
    logfns: Vec<(u32, usize, usize)>,
    break_left: u32,
    /// instructions per OS-timer tick, less one (a power of two less one): 7 is uARM's 26 MIPS
    /// against the 3.25 MHz timer, 127 a 416 MHz PXA270 (PALM_TIMER_DIV=128)
    pub timer_mask: u32,
    /// guest cycles spent in idle mode (skipped), for the run's summary
    pub idle_cycles: u64,
    /// PALM_IDLE_LOG=N: print what ends idle the first N times
    pub idle_log: u32,
    /// the block cache (arm-core's run_block), unless PALM_BLOCKS=0
    pub blocks: bool,
    /// skip the guest's idle time (on unless PALM_IDLE_SKIP=0)
    pub idle_skip: bool,
    /// no idle skipping before this cycle: set for half a second after input (Palm::touch, key)
    pub busy_until: u64,
    /// the longest stretch skipped at once (PALM_IDLE_MAX cycles, 2.6 M (0.1 s) by default), and where
    /// this one began
    pub idle_max: u64,
    idle_since: u64,
    /// PALM_SWI_TAIL: dump the flight recorder at the first semihosting write (SWI 0x123456, Thumb SWI 0xab) in the
    /// ROM card window (VA 0x20000000 = NOR 0x200000)
    swi_tail: Option<std::collections::HashSet<u32>>,
    /// PALM_BREAK's third field: ignore the PC before this cycle
    break_after: u64,
    sleeping: bool,
}

impl Machine {
    pub fn new(rom: Vec<u8>, ram_size: usize) -> Machine {
        if std::env::var_os("PALM_UARM_COMPAT").is_some() {
            crate::UARM_COMPAT.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let sample = std::env::var("PALM_SAMPLE").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let trace_from = std::env::var("PALM_TRACE_FROM").ok().and_then(|v| {
            let (a, b) = v.split_once('-')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        });
        let swi_tail = std::env::var_os("PALM_SWI_TAIL").map(|_| {
            (0x20_0000..rom.len().min(0x200_0000))
                .step_by(2)
                .filter(|&o| (o & 2 == 0 && rom[o..o + 4] == [0x56, 0x34, 0x12, 0xef]) || rom[o..o + 2] == [0xab, 0xdf])
                .map(|o| (o - 0x20_0000) as u32 + 0x2000_0000)
                .collect()
        });
        let mut soc = Soc::new(rom, ram_size);
        if crate::compat() {
            soc.rtc.counter = Some(0);
        }
        Machine {
            sample,
            trace_from,
            resume_from_pspr: false,
            ips: 26_000_000,
            hund_acc: 0,
            pcm_acc: 0,
            card_entry: 0,
            poke: std::env::var("PALM_POKE").ok().and_then(|v| {
                let mut it = v.split(',').map(|x| u32::from_str_radix(x.trim().trim_start_matches("0x"), 16).ok());
                Some((it.next()??, it.next()??, it.next()??))
            }),
            trace_at: std::env::var("PALM_TRACE_AT").ok().and_then(|v| {
                let (a, b) = v.split_once(',')?;
                Some((u32::from_str_radix(a.trim_start_matches("0x"), 16).ok()?, b.parse().ok()?))
            }),
            cpu: Cpu::new(0, CPUID_PXA270, 0x0B16_A16A),
            soc,
            cycles: 0,
            stop_on_unmapped: false,
            trace: false,
            abort_tail: 0,
            tail: std::collections::VecDeque::new(),
            aborted: false,
            keep_tail: std::env::var_os("PALM_SLEEP_TAIL").is_some(),
            logfns: std::env::var("PALM_LOGFN")
                .map(|v| {
                    v.split(',')
                        .filter_map(|i| {
                            // addr:rN prints the C string rN points to; addr:rN@K prints K
                            // words there instead
                            let (a, r) = i.split_once(':')?;
                            let (r, k) = r.split_once('@').unwrap_or((r, "0"));
                            Some((u32::from_str_radix(a.trim_start_matches("0x"), 16).ok()?, r.trim_start_matches('r').parse::<usize>().ok()? & 15, k.parse::<usize>().ok()?))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            break_pc: std::env::var("PALM_BREAK").ok().and_then(|v| u32::from_str_radix(v.split(',').next()?.trim_start_matches("0x"), 16).ok()),
            break_left: std::env::var("PALM_BREAK").ok().and_then(|v| v.split(',').nth(1)?.parse().ok()).unwrap_or(20),
            idle_cycles: 0,
            busy_until: 0,
            idle_max: std::env::var("PALM_IDLE_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(2_600_000),
            idle_since: 0,
            idle_log: std::env::var("PALM_IDLE_LOG").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
            idle_skip: std::env::var("PALM_IDLE_SKIP").map_or(true, |v| v != "0"),
            blocks: std::env::var("PALM_BLOCKS").map_or(true, |v| v != "0"),
            timer_mask: std::env::var("PALM_TIMER_DIV").ok().and_then(|v| v.parse::<u32>().ok()).filter(|d| d.is_power_of_two()).unwrap_or(8) - 1,
            swi_tail,
            break_after: std::env::var("PALM_BREAK").ok().and_then(|v| v.split(',').nth(2)?.parse().ok()).unwrap_or(0),
            sleeping: false,
        }
    }

    /// A guest C string (at most 200 bytes, unprintable bytes as '.').
    fn cstr(&mut self, mut va: u32) -> String {
        let mut out = String::new();
        for _ in 0..200 {
            match self.cpu.peek(&mut self.soc, va, 1) {
                Some(0) | None => break,
                Some(c) => out.push(if (0x20..0x7f).contains(&c) { c as u8 as char } else { '.' }),
            }
            va = va.wrapping_add(1);
        }
        out
    }

    /// PALM_PEEK=item,...: at each break, print guest words; an item is "rN+hex", "rN-hex" or
    /// "hex", with an optional "*count".
    fn break_peek(&mut self) {
        let Ok(spec) = std::env::var("PALM_PEEK") else { return };
        for item in spec.split(',') {
            if let Some(r) = item.strip_prefix("s:r") {
                // a C string at a register
                let mut va = self.cpu.regs[r.parse::<usize>().unwrap_or(0) & 15];
                let mut out = String::new();
                for _ in 0..200 {
                    match self.cpu.peek(&mut self.soc, va, 1) {
                        Some(0) | None => break,
                        Some(c) => out.push(if (0x20..0x7f).contains(&c) || c == 10 { c as u8 as char } else { '.' }),
                    }
                    va = va.wrapping_add(1);
                }
                eprintln!("  [{item}] \"{out}\"");
                continue;
            }
            let (e, n) = match item.split_once('*') {
                Some((e, n)) => (e, n.parse().unwrap_or(1)),
                None => (item, 1u32),
            };
            let va = if let Some(r) = e.strip_prefix('r') {
                let (reg, off, neg) = match r.find(['+', '-']) {
                    Some(i) => (&r[..i], u32::from_str_radix(&r[i + 1..], 16).unwrap_or(0), &r[i..i + 1] == "-"),
                    None => (r, 0, false),
                };
                let base = self.cpu.regs[reg.parse::<usize>().unwrap_or(0) & 15];
                if neg { base.wrapping_sub(off) } else { base.wrapping_add(off) }
            } else {
                u32::from_str_radix(e.trim_start_matches("0x"), 16).unwrap_or(0)
            };
            let words: Vec<String> = (0..n)
                .map(|i| match self.cpu.peek(&mut self.soc, va.wrapping_add(i * 4), 4) {
                    Some(w) => format!("{w:08x}"),
                    None => "--------".into(),
                })
                .collect();
            eprintln!("  [{e}] {va:08x}: {}", words.join(" "));
        }
    }

    /// `n` more instructions' worth of guest time, for the RTC's stopwatch.
    fn hundredths(&mut self, n: u64) {
        self.hund_acc += n;
        let per = (self.ips / 100).max(1);
        while self.hund_acc >= per {
            self.hund_acc -= per;
            self.soc.rtc.tick_hundredth(&mut self.soc.ic);
        }
    }

    pub fn sleeping(&self) -> bool {
        self.sleeping
    }

    /// Wake from sleep: the PXA resets with the sleep-reset flag set and the guest resumes.
    pub fn wake(&mut self) {
        if self.sleeping {
            self.sleeping = false;
            if std::env::var_os("PALM_SLEEP_LOG").is_some() {
                eprintln!("wake at cycle {}: pspr {:08x}", self.cycles, self.soc.pwrclk.pspr);
            }
            // sleep mode powers the USB host down: its state is gone at the wake
            self.soc.ohci.full_reset();
            self.soc.pwrclk.sleep = false;
            self.soc.pwrclk.rcsr |= 4;
            if self.resume_from_pspr {
                // no IPL: do its part of a wake from sleep, restarting the OS card with RCSR
                // showing a sleep reset; the DAL's reset handler finds the block it left in PSPR
                // (length and checksum checked) and resumes from it
                self.soc.pwrclk.rcsr = 4;
                self.cpu.reset(self.card_entry);
            } else {
                self.cpu.reset(0);
            }
        }
    }

    /// The guest's first-level page table as merged ranges: "va-va -> pa (kind)".
    pub fn describe_mmu(&mut self) -> String {
        let Some(ttb) = self.cpu.mmu.ttb else { return "MMU off".into() };
        let mut out = format!("TTB 0x{ttb:08x}, domains 0x{:08x}\n", self.cpu.mmu.domains);
        let mut i = 0u32;
        while i < 4096 {
            let e = self.soc.read(ttb + i * 4, 4).unwrap_or(0);
            if e & 3 == 0 {
                i += 1;
                continue;
            }
            let start = i;
            if e & 3 == 2 {
                // merge consecutive sections that map linearly with the same attributes
                let mut j = i + 1;
                while j < 4096 {
                    let f = self.soc.read(ttb + j * 4, 4).unwrap_or(0);
                    if f & 3 != 2 || f & 0xFFFFF != e & 0xFFFFF || f >> 20 != (e >> 20) + (j - i) {
                        break;
                    }
                    j += 1;
                }
                out += &format!("  va 0x{:08x}-0x{:08x} -> pa 0x{:08x} section ap{} dom{} {}{}\n", start << 20, (j << 20).wrapping_sub(1), e & 0xFFF0_0000, (e >> 10) & 3, (e >> 5) & 15, if e & 8 != 0 { "C" } else { "-" }, if e & 4 != 0 { "B" } else { "-" });
                i = j;
            } else {
                out += &format!("  va 0x{:08x} -> {} table at 0x{:08x} dom{}\n", i << 20, if e & 3 == 1 { "coarse" } else { "fine" }, e & if e & 3 == 1 { 0xFFFF_FC00 } else { 0xFFFF_F000 }, (e >> 5) & 15);
                i += 1;
            }
        }
        out
    }

    /// Run up to `budget` instructions.
    pub fn run(&mut self, budget: u64) -> RunStop {
        if self.sleeping {
            // guest time goes on in sleep: the RTC's stopwatch counts, and an RTC alarm wakes
            // the chip when PWER enables it (bit 31)
            if !crate::compat() {
                self.hundredths(budget);
                let rtc_wake = self.soc.rtc.alarm_pending() || self.soc.rtc.rtar_reached(&mut self.soc.ic);
                if rtc_wake && self.soc.pwrclk.pwer & 0x8000_0000 != 0 {
                    self.wake();
                }
            }
            return RunStop::Sleeping;
        }
        let end = self.cycles + budget;
        // the debugging hooks, looked at once a run rather than at every instruction
        let hooks = self.sample > 0
            || self.poke.is_some()
            || self.trace_at.is_some()
            || self.trace_from.is_some()
            || self.trace
            || self.abort_tail > 0
            || !self.logfns.is_empty()
            || self.break_pc.is_some()
            || self.swi_tail.is_some();
        // the block cache (arm-core's run_block): a block of instructions, then the cycles'
        // ticks it crossed, when no debugging hook needs each instruction
        let blocks = self.blocks && !hooks && !crate::compat();
        if blocks && self.cpu.block_stats().is_none() {
            // PALM_JIT=1: arm-core's JIT over the blocks (aarch64 hosts)
            if std::env::var("PALM_JIT").is_ok_and(|v| v == "1") {
                self.cpu.enable_jit();
            }
            if self.cpu.block_stats().is_none() {
                self.cpu.enable_blocks();
            }
        }
        let tick_step = (self.timer_mask as u64 + 1).min(256);
        // PALM_STATE_EVERY=cycles: the registers' hash that often (comparing two runs)
        let state_every = std::env::var("PALM_STATE_EVERY").ok().and_then(|v| v.parse::<u64>().ok()).filter(|v| *v > 0);
        // the most instructions run_block runs at once (the devices' ticks catch up after):
        // arm-core's CHAIN_MAX, or PALM_CHAIN (longer is faster with the JIT, whose blocks
        // link, but delays interrupts: at 256 a first boot slept from 43 s on)
        let chain = std::env::var("PALM_CHAIN").ok().and_then(|v| v.parse::<u64>().ok()).filter(|v| *v > 0).unwrap_or(crate::cpu::CHAIN_MAX as u64);
        while self.cycles < end {
            if blocks && !(self.soc.pwrclk.idle && self.idle_skip && self.cycles >= self.busy_until) {
                let from = self.cycles;
                let max = (end - from).min(chain) as u32;
                self.soc.pc = self.cpu.regs[15];
                let (n, _) = self.cpu.run_block(&mut self.soc, max);
                self.cycles += n as u64;
                if let Some(every) = state_every {
                    if self.cycles / every != from / every {
                        let h = self.cpu.regs.iter().fold(self.cpu.cpsr() as u64, |h, r| h.wrapping_mul(0x100_0000_01b3) ^ *r as u64);
                        eprintln!("state {} {:08x} {:016x}", self.cycles, self.cpu.regs[15], h);
                    }
                }
                // the timer's ticks crossed at once, then the 256-cycle devices at theirs
                let ticks = (self.cycles / tick_step - from / tick_step) as u32;
                self.soc.timer.advance(&mut self.soc.ic, ticks);
                let mut c = (from / 256 + 1) * 256;
                while c <= self.cycles {
                    self.tick_devices(c as u32);
                    c += 256;
                }
                if let Some(stop) = self.after_step() {
                    return stop;
                }
                continue;
            }
            self.cycles += 1;
            let c = self.cycles as u32;
            self.tick_cycle(c);
            // the core in idle mode (CP14 c7 = 1, Palm OS's idle loop asks each time it has
            // nothing to do): no instructions until an interrupt would wake it, only the
            // clocks and peripherals, 256 cycles at a step, for at most idle_max cycles at once
            // (unless PALM_IDLE_SKIP=0, when the guest's idle loop runs at full speed: about
            // half the instructions at rest). With its idle time real, the guest's own power
            // management runs as on the phone: at rest the Centro turns its display off and
            // arms Keyguard after its Auto-off time, and then ignores the touch screen until
            // Power (once taken for lost taps; the idle loop at full speed never got there).
            if self.soc.pwrclk.idle && self.idle_skip && self.cycles >= self.busy_until {
                if self.idle_since == 0 {
                    self.idle_since = self.cycles;
                }
                if self.soc.ic.wakes_idle() || self.soc.timer.watchdog || self.cycles - self.idle_since >= self.idle_max {
                    self.idle_since = 0;
                    if self.idle_log > 0 {
                        self.idle_log -= 1;
                        let (p, m, cr) = self.soc.ic.state();
                        eprintln!("idle ends at {}: pending {:08x} {:08x} mask {:08x} {:08x} iccr {cr}", self.cycles, p[0], p[1], m[0], m[1]);
                    }
                    self.soc.pwrclk.idle = false;
                } else {
                    // on to the next 256-cycle boundary at once: the timer's ticks crossed, then
                    // the devices there (as after a block); a wake is seen there, at most 256
                    // cycles late
                    let from = self.cycles;
                    let next = ((from | 0xff) + 1).min(end);
                    self.idle_cycles += next - from;
                    self.cycles = next;
                    let ticks = (next / tick_step - from / tick_step) as u32;
                    self.soc.timer.advance(&mut self.soc.ic, ticks);
                    if next & 0xff == 0 {
                        self.tick_devices(next as u32);
                    }
                    continue;
                }
            }
            if !hooks {
                self.soc.pc = self.cpu.regs[15];
            } else {
            if self.sample > 0 && self.cycles % self.sample == 0 {
                eprintln!("S {} {}", self.cycles, self.cpu.trace_line());
            }
            if let Some((pc, va, val)) = self.poke {
                if self.cpu.regs[15] == pc {
                    if let Ok(t) = self.cpu.mmu.translate(&mut self.soc, va, true, true) {
                        let _ = self.soc.write(t.pa, 4, val);
                        eprintln!("poke: [{va:08x}] (pa {:08x}) <- {val:08x}", t.pa);
                    }
                    self.poke = None;
                }
            }
            if let Some((pc, n)) = self.trace_at {
                if self.cpu.regs[15] == pc {
                    self.trace_from = Some((self.cycles, self.cycles + n));
                    self.trace_at = None;
                }
            }
            if let Some((a, b)) = self.trace_from {
                if self.cycles >= a && self.cycles <= b {
                    eprintln!("S {} {}", self.cycles, self.cpu.trace_line());
                }
            }
            if self.trace {
                eprintln!("{}", self.cpu.trace_line());
            }
            if self.abort_tail > 0 && (!self.aborted || self.keep_tail) {
                if self.tail.len() == self.abort_tail {
                    self.tail.pop_front();
                }
                self.tail.push_back(self.cpu.snapshot());
            }
            self.soc.pc = self.cpu.regs[15];
            if !self.logfns.is_empty() {
                if let Some(&(_, reg, words)) = self.logfns.iter().find(|(a, _, _)| *a == self.soc.pc) {
                    let s = if words == 0 {
                        self.cstr(self.cpu.regs[reg])
                    } else {
                        let base = self.cpu.regs[reg];
                        let w: Vec<String> = (0..words as u32).map(|i| format!("{:08x}", self.cpu.peek(&mut self.soc, base.wrapping_add(i * 4), 4).unwrap_or(0xdeadbeef))).collect();
                        format!("r{reg}={base:08x}: {}", w.join(" "))
                    };
                    let ms = self.cycles / (self.ips / 1000).max(1);
                    eprintln!("log: {ms} {:08x} \"{s}\" r3={:08x}", self.soc.pc, self.cpu.regs[3]);
                }
            }
            if self.break_pc == Some(self.soc.pc) && self.break_left > 0 && self.cycles >= self.break_after {
                self.break_left -= 1;
                eprintln!("break: @{} {}", self.cycles, self.cpu.trace_line());
                self.break_peek();
            }
            if let Some(set) = self.swi_tail.as_ref() {
                if set.contains(&self.soc.pc) && matches!(self.cpu.regs[0], 3 | 4) && !self.aborted {
                    self.aborted = true;
                    for l in self.tail.drain(..) {
                        eprintln!("{}", Cpu::format_snapshot(&l));
                    }
                    eprintln!("semihosting call at 0x{:08x}, cycle {}", self.soc.pc, self.cycles);
                }
            }
            }
            let ev = self.cpu.step(&mut self.soc);
            if self.soc.watch_hit {
                self.soc.watch_hit = false;
                for l in self.tail.iter() {
                    eprintln!("{}", Cpu::format_snapshot(l));
                }
                eprintln!("watched value written at cycle {}", self.cycles);
            }
            if self.abort_tail > 0 && !self.aborted {
                let off = self.cpu.regs[15].wrapping_sub(self.cpu.vector_base);
                let pabt = off == 0x0c && self.cpu.mode == crate::cpu::MODE_ABT;
                let dabt = off == 0x10 && self.cpu.mode == crate::cpu::MODE_ABT;
                if pabt || dabt || ev != Event::None {
                    self.aborted = true;
                    for l in self.tail.drain(..) {
                        eprintln!("{}", Cpu::format_snapshot(&l));
                    }
                    eprintln!(
                        "{} at cycle {}: FAR 0x{:08x} FSR 0x{:03x}, lr 0x{:08x}",
                        if pabt { "prefetch abort" } else if dabt { "data abort" } else { "undefined instruction" },
                        self.cycles,
                        self.cpu.far,
                        self.cpu.fsr,
                        self.cpu.regs[14]
                    );
                }
            }
            if let Some(stop) = self.after_step() {
                return stop;
            }
        }
        RunStop::Budget
    }

    /// The work of guest cycle `c` (the loop's peripherals: the OS timer, the 256-cycle
    /// devices, the codec, the LCD, the RTC), before its instruction.
    fn tick_cycle(&mut self, c: u32) {
        if c & self.timer_mask == 0 {
            self.soc.timer.tick(&mut self.soc.ic);
        }
        if c & 0xFF == 0 {
            self.tick_devices(c);
        }
    }

    /// The work of a guest cycle that's a multiple of 256: the devices stepped every 256
    /// cycles, the codec, the LCD, the RTC.
    fn tick_devices(&mut self, c: u32) {
        if c & 0xFF == 0 {
            if !crate::compat() {
                self.hundredths(256);
                // the codec pulls samples at its DAC rate in guest time
                self.pcm_acc += 256 * self.soc.ac97.dac_rate() as u64;
                while self.pcm_acc >= self.ips {
                    self.pcm_acc -= self.ips;
                    self.soc.ac97.pcm_tick(&mut self.soc.ic, &mut self.soc.dreq);
                }
            }
            for s in self.soc.ssp.iter_mut() {
                s.periodic(&mut self.soc.ic, &mut self.soc.dreq);
            }
            self.soc.qci.periodic(&mut self.soc.ic, &mut self.soc.dreq, self.soc.timer.oscr);
            self.soc.ohci.periodic(&mut self.soc.ram, &mut self.soc.ic, self.soc.timer.oscr);
            self.soc.dma_periodic();
            self.soc.ffuart.process(&mut self.soc.ic);
            self.soc.stuart.process(&mut self.soc.ic);
            self.soc.btuart.process(&mut self.soc.ic);
            if let Some(n) = self.soc.nand.as_mut() {
                n.periodic();
                self.soc.nand_ready_sync();
            }
        }
        if c & 0x7FF == 0 {
            self.soc.i2s.periodic(&mut self.soc.ic, &mut self.soc.dreq);
            self.soc.ac97.periodic(&mut self.soc.ic, &mut self.soc.gpio, &mut self.soc.dreq);
        }
        if c & 0x1FFF == 0 {
            self.soc.lcd_step();
        }
        if crate::compat() {
            if c & 0x03FF_FFFF == 0 {
                self.soc.rtc.uarm_tick(&mut self.soc.ic);
            }
        } else if c & 0xF_FFFF == 0 {
            self.soc.rtc.update(&mut self.soc.ic);
        }
    }

    /// The checks after an instruction (or a block): a watchdog reset, a sleep asked for, an
    /// unmapped access when that stops the run.
    fn after_step(&mut self) -> Option<RunStop> {
        if self.soc.timer.watchdog {
            eprintln!("watchdog reset");
            self.soc.timer.watchdog = false;
            self.soc.pwrclk.rcsr |= 2;
            self.cpu.reset(0);
        }
        if self.soc.pwrclk.sleep {
            if self.abort_tail > 0 && std::env::var_os("PALM_SLEEP_TAIL").is_some() {
                for l in self.tail.drain(..) {
                    eprintln!("{}", Cpu::format_snapshot(&l));
                }
                eprintln!("sleep requested at cycle {}", self.cycles);
            }
            if std::env::var_os("PALM_SLEEP_LOG").is_some() {
                eprintln!("sleep at cycle {}: pwer {:08x}, {}, pc {:08x} lr {:08x}", self.cycles, self.soc.pwrclk.pwer, self.soc.rtc.describe(), self.cpu.cur_pc, self.cpu.regs[14]);
            }
            self.sleeping = true;
            return Some(RunStop::Sleeping);
        }
        if self.stop_on_unmapped {
            if let Some((pa, w)) = self.soc.unmapped.take() {
                return Some(RunStop::Unmapped(pa, w));
            }
        }
        None
    }
}

/// The XScale core's performance monitor: PMNC, CCNT, INTEN, FLAG and EVTSEL (CP14 CRm 1) and
/// the four event counters PMN0-3 (CRm 2). CCNT counts core clocks, 128 per tick of the
/// 3.25 MHz OS timer (a 416 MHz core), or one per 64 with PMNC.D, while PMNC.E is set. The
/// event counters run at a fixed share of core clocks for the event EVTSEL picks for them
/// (instructions at one per two clocks, branches, cache accesses and misses less often), as the
/// kernel's CPU-load sampler divides by them. No overflow interrupts.
#[derive(Default)]
pub struct Pmu {
    pmnc: u32,
    inten: u32,
    flag: u32,
    evtsel: u32,
    /// CCNT then PMN0-3: the value when last set (or stopped) and the clock count then
    base: [u32; 5],
    at: [u32; 5],
}

impl Pmu {
    fn clocks(oscr: u32) -> u32 {
        oscr.wrapping_mul(128)
    }

    /// Events per 1024 core clocks for counter `i` (0 = CCNT).
    fn rate(&self, i: usize) -> u32 {
        if i == 0 {
            return if self.pmnc & 8 != 0 { 16 } else { 1024 };
        }
        match (self.evtsel >> (8 * (i - 1))) & 0xff {
            0x07 => 512,               // instructions executed
            0x05 | 0x0d => 96,         // branches executed, PC changed by software
            0x0a => 192,               // data cache accesses
            0x02 | 0x08 => 48,         // stall cycles
            0x00 | 0x0b | 0x0c => 8,   // cache misses and write-backs
            0x01 | 0x03 | 0x04 | 0x06 | 0x09 => 4,
            _ => 0,                    // 0xff: power saving, no event
        }
    }

    fn get(&self, i: usize, oscr: u32) -> u32 {
        if self.pmnc & 1 == 0 {
            return self.base[i];
        }
        let d = Self::clocks(oscr).wrapping_sub(self.at[i]) as u64;
        self.base[i].wrapping_add((d * self.rate(i) as u64 / 1024) as u32)
    }

    fn set(&mut self, i: usize, v: u32, oscr: u32) {
        self.base[i] = v;
        self.at[i] = Self::clocks(oscr);
    }

    /// Freeze every counter at its value now, before a change of PMNC or EVTSEL.
    fn rebase(&mut self, oscr: u32) {
        for i in 0..5 {
            let v = self.get(i, oscr);
            self.set(i, v, oscr);
        }
    }

    pub fn access(&mut self, read: bool, crn: u8, crm: u8, op1: u8, op2: u8, val: u32, oscr: u32) -> Option<u32> {
        if op1 != 0 || op2 != 0 {
            return None;
        }
        match (crm, crn) {
            (1, 0) => {
                if !read {
                    self.rebase(oscr);
                    if val & 4 != 0 {
                        self.set(0, 0, oscr); // C: reset CCNT
                    }
                    if val & 2 != 0 {
                        for i in 1..5 {
                            self.set(i, 0, oscr); // P: reset the event counters
                        }
                    }
                    self.pmnc = val & 0x09;
                }
                Some(self.pmnc | 0x2400_0000) // ID: PXA27x
            }
            (1, 1) => {
                if !read {
                    self.set(0, val, oscr);
                }
                Some(self.get(0, oscr))
            }
            (1, 4) => {
                if !read {
                    self.inten = val & 0x1F;
                }
                Some(self.inten)
            }
            (1, 5) => {
                if !read {
                    self.flag &= !val;
                }
                Some(self.flag)
            }
            (1, 8) => {
                if !read {
                    self.rebase(oscr);
                    self.evtsel = val;
                }
                Some(self.evtsel)
            }
            (2, n @ 0..=3) => {
                let i = n as usize + 1;
                if !read {
                    self.set(i, val, oscr);
                }
                Some(self.get(i, oscr))
            }
            _ => None,
        }
    }
}
