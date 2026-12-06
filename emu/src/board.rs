//! The Palm boards around the PXA270: RAM, the keyboard matrix, the touch codec, the GPIOs at
//! rest, and the radio on its UART.
//!
//! The target is the Centro (GSM, the user's ROM); the Treo 755p (CDMA, Palm OS 5.4.9), which
//! boots to its Launcher here, is kept as a second model. Nothing public documents either board:
//! values start from their nearest documented relative, the Treo 680, whose board file is in
//! Linux (arch/arm/mach-pxa/palmtreo.c and palmtreo.h, Tomas Cech, hackndev), which also covers
//! the Centro 685, and are replaced with what each ROM shows. The user's Centro GSM ROM (rebuilt from its split
//! databases by tools/palmcard.py) shows a 755p-family board: its DAL wants the board ID "GAND"
//! in the IPL header and runs the OS from NOR, as the 755p's does with "TORI".

use crate::periph::ac97::AuxPin;
use crate::radio::Modem;
use crate::soc::Machine;

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 320;

/// Which Palm.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Model {
    /// Treo 755p (CDMA): the second model, kept working (boots to its Launcher).
    Treo755p,
    /// Centro (GSM): the target. Keys and GPIOs from palmtreo.c; the OS from NOR as on the
    /// 755p, storage on an mDOC H3, the 755p's companion ASIC and battery gauge.
    Centro,
}

impl Model {
    pub fn parse(s: &str) -> Option<Model> {
        match s.to_ascii_lowercase().as_str() {
            "755p" | "treo755p" | "treo" => Some(Model::Treo755p),
            "centro" | "685" | "690" | "gsm" => Some(Model::Centro),
            _ => None,
        }
    }

    /// Where the Palm OS ROM card sits on chip select 0. Both DALs map the ROM's link address
    /// (0x20000000) to physical 0x00200000 (their own memory-map tables say so), below the
    /// IPL, SPL and boot loader.
    pub fn rom_card_base(self) -> u32 {
        0x0020_0000
    }

    /// The board ID in the IPL's header (NOR 0x58), which the DAL picks its memory map by: the
    /// 755p is "TORI" (Torino), the Centro "GAND" (Gandalf).
    pub fn board_id(self) -> &'static [u8; 4] {
        match self {
            Model::Treo755p => b"TORI",
            Model::Centro => b"GAND",
        }
    }

    /// The 700p, the 755p's predecessor, has 64 MB (an owner's report); the Centro too.
    pub fn ram_size(self) -> usize {
        64 << 20
    }

    /// (row = KP_MKIN, col = KP_MKOUT) of a key. palmtreo.c's maps; the 755p uses the 680's
    /// until its ROM says otherwise. The two differ only in where Home and Power sit.
    pub fn matrix_pos(self, k: Key) -> Option<(u8, u8)> {
        if let Key::Matrix(r, c) = k {
            return Some((r, c));
        }
        if self == Model::Centro {
            return centro_matrix_pos(k);
        }
        match (self, k) {
            (Model::Treo755p, Key::Power) => return Some((0, 0)),
            (Model::Treo755p, Key::Home) => return Some((5, 0)),
            _ => {}
        }
        Some(match k {
            Key::Left => (0, 1),
            Key::Option => (0, 2),
            Key::Char('l') => (0, 3),
            Key::Char('a') => (0, 4),
            Key::Char('q') => (0, 5),
            Key::Char('p') => (0, 6),
            Key::Menu => (1, 0),
            Key::Right => (1, 1),
            Key::Shift => (1, 2),
            Key::Char('z') => (1, 3),
            Key::Char('s') => (1, 4),
            Key::Char('w') => (1, 5),
            Key::Phone => (2, 0),
            Key::Up => (2, 1),
            Key::Char('0') => (2, 2),
            Key::Char('x') => (2, 3),
            Key::Char('d') => (2, 4),
            Key::Char('e') => (2, 5),
            Key::Calendar => (3, 0),
            Key::Down => (3, 1),
            Key::Space => (3, 2),
            Key::Char('c') => (3, 3),
            Key::Char('f') => (3, 4),
            Key::Char('r') => (3, 5),
            Key::Mail => (4, 0),
            Key::Center => (4, 1),
            Key::Alt => (4, 2),
            Key::Char('v') => (4, 3),
            Key::Char('g') => (4, 4),
            Key::Char('t') => (4, 5),
            Key::SideUp => (5, 1),
            Key::Char('.') => (5, 2),
            Key::Char('b') => (5, 3),
            Key::Char('h') => (5, 4),
            Key::Char('y') => (5, 5),
            Key::SideActivate => (6, 0),
            Key::SideDown => (6, 1),
            Key::Enter => (6, 2),
            Key::Char('n') => (6, 3),
            Key::Char('j') => (6, 4),
            Key::Char('u') => (6, 5),
            Key::Call => (7, 0),
            Key::Char('o') => (7, 1),
            Key::Backspace => (7, 2),
            Key::Char('m') => (7, 3),
            Key::Char('k') => (7, 4),
            Key::Char('i') => (7, 5),
            _ => return None,
        })
    }
}

// GPIOs (palmtreo.h; the 755p's provisional)
const GPIO_POWER_DETECT: u32 = 0;
/// the Centro's Power button (its ROM: GPIO 0 is its only GPIO wake source)
const GPIO_POWER_BUTTON: u32 = 0;
const GPIO_USB_DETECT: u32 = 1;
const GPIO_BT_HOST_WAKE: u32 = 11;
const GPIO_RADIO_HOST_WAKE: u32 = 14;
const GPIO_SD_DETECT_N: u32 = 113;
const GPIO_EP_DETECT_N: u32 = 116;

/// The keys of a Treo or Centro.
/// The Centro's keypad, from its DAL's scan table (7 columns by 8 rows, manual scan): each cell
/// names a state word and bit; word 1 is the keyboard in the order of the DAL's character table
/// (q w e r t y u i o p a s d f g h j k l Backspace Shift z x c v b n m . Enter Option Space),
/// word 0 the hard keys (Power, the 5-way, Hard1-4 = Phone, Calendar, Mail, Home), word 2
/// Alt, Menu and the side keys. (row, column).
fn centro_matrix_pos(k: Key) -> Option<(u8, u8)> {
    Some(match k {
        Key::Char(c) => match c.to_ascii_lowercase() {
            'q' => (0, 5),
            'w' => (1, 5),
            'e' => (2, 5),
            'r' => (3, 5),
            't' => (4, 5),
            'y' => (5, 5),
            'u' => (6, 5),
            'i' => (7, 5),
            'o' => (7, 1),
            'p' => (0, 6),
            'a' => (0, 4),
            's' => (1, 4),
            'd' => (2, 4),
            'f' => (3, 4),
            'g' => (4, 4),
            'h' => (5, 4),
            'j' => (6, 4),
            'k' => (7, 4),
            'l' => (0, 3),
            'z' => (1, 3),
            'x' => (2, 3),
            'c' => (3, 3),
            'v' => (4, 3),
            'b' => (5, 3),
            'n' => (6, 3),
            'm' => (7, 3),
            '.' => (5, 2),
            ' ' => (3, 2),
            _ => return None,
        },
        Key::Backspace => (7, 2),
        Key::Shift => (0, 2),
        Key::Enter => (6, 2),
        Key::Option => (1, 2),
        Key::Space => (3, 2),
        Key::Alt => (2, 2),
        Key::Power => (5, 0),
        Key::Up => (2, 1),
        Key::Down => (3, 1),
        Key::Left => (0, 1),
        Key::Right => (1, 1),
        Key::Center => (4, 1),
        // Phone opens the Phone app; Send (Call, the tall green key) dials, answers, and with
        // nothing to dial shows the recent calls (both found by pressing the cells)
        Key::Phone => (7, 0),
        Key::Call => (2, 0),
        Key::Calendar => (3, 0),
        Key::Mail => (4, 0),
        Key::Home => (0, 0),
        Key::Menu => (1, 0),
        // the side keys, as the ROM reads them (checked with its Ringer Volume popup: up
        // fills a bar, down empties one, the Side key confirms)
        Key::SideUp => (6, 0),
        Key::SideDown => (5, 1),
        Key::SideActivate => (6, 1),
        Key::Matrix(r, c) => (r, c),
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Key {
    Char(char),
    Home,
    Power,
    Phone,
    Calendar,
    Mail,
    Call,
    Left,
    Right,
    Up,
    Down,
    Center,
    Option,
    Shift,
    Alt,
    Menu,
    Space,
    Enter,
    Backspace,
    SideUp,
    SideDown,
    SideActivate,
    HotSync,
    /// a keypad matrix cell by (row, column), for bring-up
    Matrix(u8, u8),
}

/// Which UART the radio is on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RadioPort {
    Ff,
    Bt,
    St,
}

pub struct Palm {
    pub model: Model,
    pub machine: Machine,
    /// the cellular modem the guest's phone library talks to
    pub modem: Modem,
    /// the Centro's CDMA radio (Palm HCI over HDLC), in place of the AT modem
    pub hci: Option<crate::hci::Msm6500>,
    /// whether the radio's USB function is connected (it follows the radio's power)
    usb_power: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// the USB data port's call, for the radio's call and packet data events
    data_link: std::sync::Arc<crate::radio_usb::DataLink>,
    /// where the modem is attached: the FFUART on the 680/Centro (palmtreo.c); provisional on
    /// the 755p, whose CDMA radio may sit on another link (see the README)
    pub radio_port: RadioPort,
    /// print every byte on every UART (to learn the radio protocol from a real ROM)
    pub log_uarts: bool,
    uart_line: [Vec<u8>; 3],
}

impl Palm {
    /// A Palm with `rom` on chip select 0. A Palm OS ROM card (a "PalmCard" image, as in an
    /// updater's .rom) goes where the model's DAL expects it, and the CPU starts there, as if the
    /// boot loader had just handed over; anything else is mapped at the reset vector.
    pub fn new(model: Model, mut rom: Vec<u8>) -> Palm {
        let is_card = rom.len() > 0x40 && rom[8..12] == [0xEF, 0xBE, 0xED, 0xFE] && &rom[0x10..0x18] == b"PalmCard";
        let base = if is_card { model.rom_card_base() } else { 0 };
        if base > 0 {
            // a bare card: erased flash below it, with the IPL header's board ID and revision
            // (3, the 755p's), which is all the DAL reads there
            let mut v = vec![0xffu8; base as usize];
            v[0x58..0x5c].copy_from_slice(model.board_id());
            v[0x5c..0x60].copy_from_slice(&3u32.to_be_bytes());
            v.append(&mut rom);
            rom = v;
        }
        if rom.len() < (64 << 20) {
            rom.resize(64 << 20, 0xff); // a 64 MB NOR; the rest is erased flash
        }
        if std::env::var_os("PALM_NO_QUIRKS").is_none() {
            // the Centro's ROM shares the 755p's drivers; a quirk applies wherever its code is
            apply_quirks(&mut rom, ROM_QUIRKS);
        }
        let mut machine = Machine::new(rom, model.ram_size());
        // the PXA270's iWMMXt (coprocessors 0 and 1): the Centro's JPEG encoder uses it
        if !crate::compat() {
            machine.cpu.wmmx = Some(Box::default());
        }
        if base > 0 {
            machine.cpu.reset(base);
            machine.resume_from_pspr = true;
            machine.card_entry = base;
        }
        if model == Model::Treo755p {
            // the 755p's storage: a 64 MB small-page NAND on chip select 5 (the SPL probes it
            // there and knows 0xEC/0x35, 0xEC/0x36 and 0x20/0x36); the Centro's is an mDOC H3
            let file = std::env::var_os("PALM_NAND").map(std::path::PathBuf::from);
            machine.soc.nand = Some(crate::periph::nand::Nand::new(&crate::periph::nand::K9F1208, file));
            machine.soc.nand_ready_gpio = Some(36); // the SPL waits on GPIO 36 around NAND commands
        }
        {
            // both boards: the Centro's DAL names the same companion ASIC, 1-Wire code and
            // DS2761 gauge as the 755p's
            // not modelled yet: Palm's companion ASIC ("Asic 6": GPIOs, UART control) on chip
            // select 2, which the IPL and SPL configure, and a device on chip select 4 the boot
            // loader writes; registers that keep what is written
            machine.soc.scratch.push((0x0800_0000, vec![0; 0x2000]));
            // ... except its 1-Wire master (DS1WM-like, registers two bytes apart) at 0xB0, with
            // the battery's DS2761 gauge on the bus (HALBatteryDS2761AcDc.c, HALOneWireSwIo.c)
            machine.soc.onewire = Some((0x0800_00b0, crate::periph::onewire::Ds1wm::new(2, Some(crate::periph::onewire::Ds2761::new()))));
            machine.soc.scratch.push((0x1000_0000, vec![0; 0x1000]));
            // PALM_BOOT=bl: do the SPL's job (copy the boot loader from NOR 0x100000 to RAM
            // 0xA0100000, as its "TORI" layout table says) and start there; the SPL itself
            // needs the factory "romtokens" data on the NAND, which a blank NAND lacks
            // PALM_BOOT=os: start the OS card at NOR 0x200000, as the SPL launches it (its
            // boot.conf names the image); the IPL's header at NOR 0x58 tells the DAL the board
            let nor_has_card = machine.soc.rom.len() > 0x20_0040 && machine.soc.rom[0x20_0008..0x20_000c] == [0xEF, 0xBE, 0xED, 0xFE];
            match std::env::var("PALM_BOOT").as_deref() {
                Ok("bl") if base == 0 => {
                    let bl = machine.soc.rom[0x10_0000..0x14_0000].to_vec();
                    machine.soc.ram[0x10_0000..0x14_0000].copy_from_slice(&bl);
                    machine.cpu.reset(0xA010_0000);
                }
                Ok("os") if base == 0 && nor_has_card => machine.cpu.reset(0x20_0000),
                _ => {}
            }
        }
        if model == Model::Centro && std::env::var_os("PALM_POWER_LOW").is_some() {
            machine.soc.gpio.set_input(&mut machine.soc.ic, GPIO_POWER_BUTTON, true);
        }
        if model == Model::Centro {
            // the battery's DS2761 on a 1-Wire bus bit-banged on GPIO 23 (HALOneWireSwIo.c);
            // the Centro has no ASIC on chip select 2
            machine.soc.onewire = None;
            machine.soc.scratch.retain(|(b, _)| *b != 0x0800_0000);
            machine.soc.sw1w = Some((23, crate::periph::onewire::SwOneWire::new(crate::periph::onewire::Ds2761::with_family(0x32))));
            // storage: an mDOC H3 whose window covers the start of chip select 0 (TFFS)
            let ipl = machine.soc.rom[..0x800].to_vec();
            machine.soc.doch = Some(crate::periph::doch::Doch::new(&ipl));
            // its DAL reads KPDK's direct keys as 1 = pressed (the 755p's, as uARM, 0 =
            // pressed); read inverted, every key event also looked like the direct keys held,
            // and the Phone app opened HotSync
            machine.soc.kpc.direct_active_high = true;
            // the camera: an MT9M112 on the I2C bus at 0x48, behind the QCI
            let sensor = machine.soc.qci.sensor.clone();
            machine.soc.i2c.devices.push(Box::new(crate::periph::qci::Mt9m112I2c::new(sensor)));
        }
        // PALM_RESET=hex: start the CPU there, for bring-up (any model)
        if let Some(pc) = std::env::var("PALM_RESET").ok().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()) {
            machine.cpu.reset(pc);
        }
        let soc = &mut machine.soc;
        // pen-down: on the 755p the OS arms GPIO 3 for falling edges and nothing else is left
        // for it (15 is the silent switch, 113 SD detect); taken as the codec's line, inverted
        // (the Centro's taken as the same)
        soc.ac97.codec.pen_down_pin = Some(3);
        soc.ac97.codec.pen_down_low = true;
        soc.ac97.codec.set_aux_mv(AuxPin::Bmon, 4100 / 3);
        for (pin, level) in [
            (GPIO_POWER_DETECT, false),
            (GPIO_USB_DETECT, false),
            (GPIO_BT_HOST_WAKE, false),
            (GPIO_RADIO_HOST_WAKE, false),
            (GPIO_SD_DETECT_N, true),
            (GPIO_EP_DETECT_N, true),
        ] {
            soc.gpio.set_input(&mut soc.ic, pin, level);
        }
        // PALM_RCSR=n: the reset cause the boot sees (1 power-on, 2 watchdog, 4 sleep, 8 the
        // reset button)
        if let Some(v) = std::env::var("PALM_RCSR").ok().and_then(|v| v.parse::<u32>().ok()) {
            soc.pwrclk.rcsr = v;
        }
        // PALM_GPIO_HIGH=n,m: hold these inputs high (bring-up)
        if let Ok(v) = std::env::var("PALM_GPIO_HIGH") {
            for n in v.split(',').filter_map(|x| x.trim().parse::<u32>().ok()) {
                soc.gpio.set_input(&mut soc.ic, n, true);
            }
        }
        // the Centro's radio speaks Palm's HCI (a CDMA MSM6500); PALM_RADIO=at keeps the AT modem
        let hci = (model == Model::Centro && std::env::var("PALM_RADIO").as_deref() != Ok("at")).then(crate::hci::Msm6500::new);
        // its packet data and diagnostics go over USB: the radio's USB function on host port 1
        let usb_power = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let data_link = std::sync::Arc::new(crate::radio_usb::DataLink::default());
        if hci.is_some() {
            let mut r = crate::radio_usb::RadioUsb::new();
            r.power = usb_power.clone();
            r.link = data_link.clone();
            machine.soc.ohci.attach(1, Box::new(r));
        }
        let mut palm = Palm { model, machine, modem: Modem::new(), hci, usb_power, data_link, radio_port: RadioPort::Ff, log_uarts: false, uart_line: Default::default() };
        // PALM_SD=file: an SD card in the slot, a raw image (PALM_SD_DETECT=n moves its
        // card-detect GPIO, active low)
        if let Ok(path) = std::env::var("PALM_SD") {
            if let Err(e) = palm.insert_sd(&path) {
                eprintln!("palm-emu: SD card {path}: {e}");
            }
        }
        palm
    }

    fn sd_detect_pin() -> u32 {
        std::env::var("PALM_SD_DETECT").ok().and_then(|v| v.parse().ok()).unwrap_or(GPIO_SD_DETECT_N)
    }

    /// Put an SD card (a raw image file) in the slot: the card-detect GPIO goes low.
    pub fn insert_sd(&mut self, path: &str) -> std::io::Result<()> {
        let card = crate::periph::mmc::SdCard::open(path)?;
        eprintln!("SD card: {path}, {} MB", card.sectors() / 2048);
        let soc = &mut self.machine.soc;
        soc.mmc.card = Some(card);
        let pin = Self::sd_detect_pin();
        soc.gpio.set_input(&mut soc.ic, pin, false);
        if soc.pwrclk.gpio_wake(pin, false) {
            self.machine.wake();
        }
        Ok(())
    }

    /// Take the SD card out.
    pub fn eject_sd(&mut self) {
        let soc = &mut self.machine.soc;
        soc.mmc.card = None;
        let pin = Self::sd_detect_pin();
        soc.gpio.set_input(&mut soc.ic, pin, true);
        if soc.pwrclk.gpio_wake(pin, true) {
            self.machine.wake();
        }
    }

    pub fn sd_inserted(&self) -> bool {
        self.machine.soc.mmc.card.is_some()
    }

    pub fn key(&mut self, k: Key, down: bool) {
        self.input();
        if self.model == Model::Centro && k == Key::Power && !down {
            // a release goes to both, as the press may have put the chip to sleep
            let level = std::env::var_os("PALM_POWER_LOW").is_some();
            let soc = &mut self.machine.soc;
            if soc.gpio.level(GPIO_POWER_BUTTON) != level {
                soc.gpio.set_input(&mut soc.ic, GPIO_POWER_BUTTON, level);
                soc.pwrclk.gpio_wake(GPIO_POWER_BUTTON, level);
            }
            if let Some((r, c)) = self.model.matrix_pos(k) {
                soc.kpc.matrix_key(&mut soc.ic, r, c, false);
            }
            return;
        }
        if self.model == Model::Centro && k == Key::Power && self.machine.sleeping() {
            // asleep, the Centro's Power key reaches the chip as GPIO 0, the wake source its
            // DAL arms (both edges) with keypad wake off; high while pressed. Awake it is a
            // keypad key like the others (row 5, column 0: vchrHardPower)
            let soc = &mut self.machine.soc;
            let level = down != std::env::var_os("PALM_POWER_LOW").is_some();
            soc.gpio.set_input(&mut soc.ic, GPIO_POWER_BUTTON, level);
            if soc.pwrclk.gpio_wake(GPIO_POWER_BUTTON, level) {
                self.machine.wake();
            }
            return;
        }
        let soc = &mut self.machine.soc;
        if k == Key::HotSync {
            soc.kpc.direct_key(&mut soc.ic, 0, down);
        } else if let Some((r, c)) = self.model.matrix_pos(k) {
            soc.kpc.matrix_key(&mut soc.ic, r, c, down);
        }
        if down {
            self.machine.wake();
        }
    }

    /// Touch at screen pixel (x, y), or None for pen up. Palm OS calibrates the raw values.
    /// Input from the user: the guest's idle loop runs in full for half a second
    /// (Machine::busy_until), so it notices the pen.
    fn input(&mut self) {
        self.machine.busy_until = self.machine.cycles + self.machine.ips / 2;
    }

    pub fn touch(&mut self, at: Option<(u32, u32)>) {
        self.input();
        let raw = at.map(|(x, y)| ((320 + 11 * x).min(0xfff) as u16, 3800u32.saturating_sub(11 * y) as u16, 1000));
        self.machine.soc.ac97.codec.set_pen(raw);
    }

    /// The last frame the LCD scanned out, RGB565.
    pub fn frame(&self) -> (&[u16], u32, u32) {
        let l = &self.machine.soc.lcd;
        (&l.frame, l.width, l.height)
    }

    /// Run a millisecond of guest time at `per_ms` instructions, moving bytes between the
    /// radio and its UART and advancing the modem's clock.
    pub fn run_ms(&mut self, per_ms: u64) -> crate::RunStop {
        let r = self.machine.run(per_ms);
        self.pump_uarts();
        self.modem.tick_ms(1);
        if let Some(h) = self.hci.as_mut() {
            h.tick_ms(1);
            // the radio's USB function is on the bus while the radio is powered
            self.usb_power.store(h.powered(), std::sync::atomic::Ordering::Relaxed);
            // and its data call's state reaches the control side as call and packet events
            use std::sync::atomic::Ordering::Relaxed;
            h.data_link(self.data_link.up.load(Relaxed), self.data_link.traffic.swap(false, Relaxed));
        }
        let rx = match self.hci.as_mut() {
            Some(h) => h.take_output(),
            None => self.modem.take_output(),
        };
        if !rx.is_empty() {
            if self.log_uarts {
                eprintln!("radio> {}", printable(&rx));
            }
            self.radio_uart().rx.extend(rx.iter().map(|&b| b as u16));
        }
        r
    }

    fn radio_uart(&mut self) -> &mut crate::periph::uart::Uart {
        let soc = &mut self.machine.soc;
        match self.radio_port {
            RadioPort::Ff => &mut soc.ffuart,
            RadioPort::Bt => &mut soc.btuart,
            RadioPort::St => &mut soc.stuart,
        }
    }

    fn pump_uarts(&mut self) {
        for (i, port) in [RadioPort::Ff, RadioPort::Bt, RadioPort::St].into_iter().enumerate() {
            let soc = &mut self.machine.soc;
            let u = match port {
                RadioPort::Ff => &mut soc.ffuart,
                RadioPort::Bt => &mut soc.btuart,
                RadioPort::St => &mut soc.stuart,
            };
            if u.tx.is_empty() {
                continue;
            }
            let bytes: Vec<u8> = u.tx.drain(..).map(|c| c as u8).collect();
            if self.log_uarts {
                let name = ["ffuart", "btuart", "stuart"][i];
                self.uart_line[i].extend_from_slice(&bytes);
                if self.uart_line[i].len() > 64 || bytes.iter().any(|&b| b == b'\r' || b == b'\n') {
                    eprintln!("{name}< {}", printable(&self.uart_line[i]));
                    self.uart_line[i].clear();
                }
            }
            if port == self.radio_port {
                match self.hci.as_mut() {
                    Some(h) => h.input(&bytes),
                    None => self.modem.input(&bytes),
                }
            }
        }
    }
}

/// Bytes as text, with control and high bytes escaped.
pub fn printable(b: &[u8]) -> String {
    let mut s = String::new();
    for &c in b {
        match c {
            b'\r' => s.push_str("\\r"),
            b'\n' => s.push_str("\\n"),
            0x20..=0x7e => s.push(c as char),
            _ => s.push_str(&format!("\\x{c:02x}")),
        }
    }
    s
}

/// A fix to the ROM in memory (never to the file): at NOR offset `pa`, words `old` become `new`.
/// A ROM whose words differ there is left alone.
pub struct Quirk {
    pub pa: usize,
    pub old: &'static [u32],
    pub new: &'static [u32],
    pub what: &'static str,
}

/// ROM fixes, each applied wherever its original words are found (755p and Centro).
pub const ROM_QUIRKS: &[Quirk] = &[Quirk {
    // The UART virtual driver ('vdrv' x37u, "UartBulverdeIntel", module 0x29) sets itself up on
    // any call to its entry: it allocates its port object and starts a polling task. The boot's
    // driver catalogue loads every vdrv, asks only commands 0 (port count) and 2 (port info) and
    // unloads it, freeing the globals the task still holds. A second later the task reads its
    // object pointer from that freed block; here the Bluetooth vdrv has since left 115200 in it
    // and the task takes a data abort at 0x1c200. On a phone the stale block holds whatever the
    // heap left there, 0 or a pointer without the 'Uar1' tag, and the task just exits. The fix:
    // set up only for command 1 (the function table a real client asks for before opening a
    // port). At 0x202bb20c: the add and the load of the globals slot fold into one
    // register-offset load, which frees a slot for "cmpeq r5, #1".
    pa: 0x202bb20c - 0x2000_0000 + 0x20_0000,
    old: &[0xe1a05000, 0xe59f015c, 0xe1a04001, 0xe0800009, 0xe5900000, 0xe3500000, 0x0bffffa9],
    new: &[0xe1a05000, 0xe1a04001, 0xe59f0158, 0xe7990000, 0xe3500000, 0x03550001, 0x0bffffa9],
    what: "UART vdrv: set up only for command 1",
}, Quirk {
    // The same driver in the Centro GSM ROM ('vdrv' u73x): the same fault, reading 12 000 000
    // where its object pointer was. Same patch; its literal sits 4 bytes closer.
    pa: 0,
    old: &[0xe1a05000, 0xe59f0158, 0xe1a04001, 0xe0800009, 0xe5900000, 0xe3500000, 0x0bffffa3],
    new: &[0xe1a05000, 0xe1a04001, 0xe59f0154, 0xe7990000, 0xe3500000, 0x03550001, 0x0bffffa3],
    what: "UART vdrv (Centro): set up only for command 1",
}, Quirk {
    // The same driver's other leak: once a port is open its event task runs the port's state
    // machine (UartBulverdeIntel +0x1300), which outlives a close. The Serial Manager's close
    // (Boot, Thumb, at 0x2004af5c) unloads the driver as soon as the port is shut, freeing the
    // globals slot (module 0x29) the task's next pass reads; the task then calls through a
    // null globals pointer (data abort at 0xfffffffc) and the system resets. The Centro
    // opens its IR port (ST UART, SIR) at boot for beam receive and closes it when the
    // Camera starts. The fix: leave the driver loaded after a close (its load count stays
    // one up; a later open finds it loaded). The "bl unload" becomes "movs r0, #0; nop".
    pa: 0,
    old: &[0x6840_9801, 0xfbac_f022, 0x62c4_9801],
    new: &[0x6840_9801, 0x46c0_2000, 0x62c4_9801],
    what: "Serial Manager (Centro): keep a driver loaded after its port closes",
}];

/// Apply each quirk where its original words are: at `pa` if they're there, else wherever the
/// ROM holds them (a card laid out anew moves the code; the patch is position-independent).
pub fn apply_quirks(rom: &mut [u8], quirks: &[Quirk]) {
    for q in quirks {
        let old: Vec<u8> = q.old.iter().flat_map(|w| w.to_le_bytes()).collect();
        let at = |rom: &[u8], o: usize| o + old.len() <= rom.len() && rom[o..o + old.len()] == old[..];
        let found = if at(rom, q.pa) {
            Some(q.pa)
        } else {
            (0..rom.len().saturating_sub(old.len())).step_by(4).find(|&o| at(rom, o))
        };
        if let Some(o) = found {
            for (i, &w) in q.new.iter().enumerate() {
                rom[o + 4 * i..o + 4 * i + 4].copy_from_slice(&w.to_le_bytes());
            }
            eprintln!("rom quirk at 0x{o:x}: {}", q.what);
        }
    }
}
