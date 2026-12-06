//! The camera: the PXA27x Quick Capture Interface (QCI, 0x50000000) and the Centro's sensor, a
//! Micron MT9M112 system-on-chip camera on the I2C bus (address 0x48, 16-bit registers in
//! pages chosen by R0xF0).
//!
//! The sensor makes frames of the size the QCI is set to capture (CICR1's pixels per line,
//! CICR3's lines per frame) in the output format its context's R0x13A/R0x19B asks for (YCbCr
//! 4:2:2 or RGB565, with the byte swaps), from a scene: a test card, or a picture
//! (`PALM_CAMERA=file.bmp` or `.ppm`). The QCI passes the bytes to its FIFOs (one, or three
//! for planar YCbCr), from which the DMA controller drains them on requests 68-70; the FIFOs
//! refill from the frame as they drain. Frames come at `PALM_CAMERA_FPS` (default 15) of
//! guest time while capture is enabled.

use super::dma::DmaReq;
use super::ic::Ic;
use super::misc::I2cDevice;
use std::cell::RefCell;
use std::rc::Rc;

pub const I_CAMERA: u8 = 33;
pub const CMR_QCI: [usize; 3] = [68, 69, 70];

fn log_on() -> bool {
    std::env::var_os("PALM_CAM_LOG").is_some()
}

// ---------------------------------------------------------------- the scene

/// A live camera: a command that writes raw RGB24 frames of a set size to its stdout (on a
/// Linux phone, a GStreamer pipeline from libcamerasrc). It runs only while the guest captures:
/// started by the first frame the QCI makes, stopped after a few seconds without one.
struct Live {
    w: u32,
    h: u32,
    cmd: String,
    latest: std::sync::Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    child: Option<std::process::Child>,
    last_use: std::time::Instant,
}

impl Live {
    fn parse(spec: &str) -> Option<Live> {
        let (size, cmd) = spec.split_once(':')?;
        let (w, h) = size.split_once('x')?;
        Some(Live { w: w.parse().ok()?, h: h.parse().ok()?, cmd: cmd.to_string(), latest: Default::default(), child: None, last_use: std::time::Instant::now() })
    }

    fn run(&mut self) {
        self.last_use = std::time::Instant::now();
        if self.child.is_some() {
            return;
        }
        let spawned = std::process::Command::new("sh").arg("-c").arg(&self.cmd).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn();
        match spawned {
            Ok(mut c) => {
                let mut out = c.stdout.take().unwrap();
                let latest = self.latest.clone();
                let n = (self.w * self.h * 3) as usize;
                std::thread::spawn(move || {
                    let mut buf = vec![0u8; n];
                    while std::io::Read::read_exact(&mut out, &mut buf).is_ok() {
                        *latest.lock().unwrap() = Some(buf.clone());
                    }
                });
                self.child = Some(c);
                if log_on() {
                    eprintln!("camera: started the live source");
                }
            }
            Err(e) => eprintln!("palm-emu: camera command: {e}"),
        }
    }

    fn idle(&mut self) {
        if self.child.is_some() && self.last_use.elapsed().as_secs() >= 3 {
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            *self.latest.lock().unwrap() = None;
            if log_on() {
                eprintln!("camera: stopped the live source");
            }
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// What the camera looks at: RGB pixels, any size, scaled to the frame. `PALM_CAMERA` is a
/// picture (BMP or PPM) or `exec:WxH:command` (a live source); the test card otherwise.
pub struct Scene {
    picture: Option<(u32, u32, Vec<[u8; 3]>)>,
    live: Option<Live>,
}

impl Scene {
    pub fn new() -> Scene {
        let spec = std::env::var("PALM_CAMERA").ok();
        if let Some(live) = spec.as_deref().and_then(|s| s.strip_prefix("exec:")) {
            let live = Live::parse(live);
            if live.is_none() {
                eprintln!("palm-emu: PALM_CAMERA=exec:WxH:command");
            }
            return Scene { picture: None, live };
        }
        let picture = spec.and_then(|p| match load_picture(&p) {
            Ok(pic) => Some(pic),
            Err(e) => {
                eprintln!("palm-emu: camera picture {p}: {e}");
                None
            }
        });
        Scene { picture, live: None }
    }

    /// Before a frame: run the live source and take its latest frame as the picture.
    fn refresh(&mut self) {
        if let Some(l) = self.live.as_mut() {
            l.run();
            if let Some(buf) = l.latest.lock().unwrap().clone() {
                self.picture = Some((l.w, l.h, buf.chunks_exact(3).map(|p| [p[0], p[1], p[2]]).collect()));
            }
        }
    }

    /// Between frames: let an unused live source go.
    pub fn idle(&mut self) {
        if let Some(l) = self.live.as_mut() {
            l.idle();
            if l.child.is_none() {
                self.picture = None;
            }
        }
    }

    /// The scene at (x, y) of a w x h frame, frame number n.
    fn pixel(&self, x: u32, y: u32, w: u32, h: u32, n: u32) -> [u8; 3] {
        if let Some((pw, ph, px)) = &self.picture {
            let (sx, sy) = ((x as u64 * *pw as u64 / w as u64) as u32, (y as u64 * *ph as u64 / h as u64) as u32);
            return px[(sy * pw + sx) as usize];
        }
        // a test card: colour bars over the top two thirds, a grey ramp, and a white square
        // that moves one step a frame
        let s = (w / 8).max(4);
        let bx = (n * 4) % w.max(1);
        if x >= bx && x < bx + s && y >= h / 2 - s / 2 && y < h / 2 + s / 2 {
            return [255, 255, 255];
        }
        if y < h * 2 / 3 {
            const BARS: [[u8; 3]; 8] = [[255, 255, 255], [255, 255, 0], [0, 255, 255], [0, 255, 0], [255, 0, 255], [255, 0, 0], [0, 0, 255], [0, 0, 0]];
            BARS[(x * 8 / w.max(1)) as usize % 8]
        } else {
            let g = (x * 255 / w.max(1)) as u8;
            [g, g, g]
        }
    }
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

/// A 24- or 32-bit uncompressed BMP, or a binary PPM (P6).
fn load_picture(path: &str) -> Result<(u32, u32, Vec<[u8; 3]>), String> {
    let d = std::fs::read(path).map_err(|e| e.to_string())?;
    let le32 = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
    let le16 = |o: usize| u16::from_le_bytes(d[o..o + 2].try_into().unwrap());
    if d.len() > 54 && &d[..2] == b"BM" {
        let off = le32(10) as usize;
        let w = le32(18) as i32;
        let h = le32(22) as i32;
        let bpp = le16(28) as usize;
        if le32(30) != 0 || (bpp != 24 && bpp != 32) || w <= 0 || h == 0 {
            return Err("only 24- or 32-bit uncompressed BMPs".into());
        }
        let (w, top_down, h) = (w as u32, h < 0, h.unsigned_abs());
        let stride = (w as usize * bpp / 8 + 3) & !3;
        let mut px = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let row = if top_down { y } else { h - 1 - y } as usize;
            for x in 0..w as usize {
                let o = off + row * stride + x * bpp / 8;
                let p = d.get(o..o + 3).ok_or("short BMP")?;
                px.push([p[2], p[1], p[0]]);
            }
        }
        return Ok((w, h, px));
    }
    if d.starts_with(b"P6") {
        // header: P6 w h max, separated by whitespace (comments not handled)
        let mut fields = Vec::new();
        let mut i = 2;
        while fields.len() < 3 {
            while i < d.len() && d[i].is_ascii_whitespace() {
                i += 1;
            }
            let st = i;
            while i < d.len() && d[i].is_ascii_digit() {
                i += 1;
            }
            fields.push(std::str::from_utf8(&d[st..i]).ok().and_then(|s| s.parse::<u32>().ok()).ok_or("bad PPM header")?);
        }
        i += 1;
        let (w, h) = (fields[0], fields[1]);
        let body = d.get(i..i + (w * h * 3) as usize).ok_or("short PPM")?;
        return Ok((w, h, body.chunks_exact(3).map(|p| [p[0], p[1], p[2]]).collect()));
    }
    Err("not a BMP or PPM".into())
}

// ---------------------------------------------------------------- the sensor

/// The MT9M112's registers, as the QCI needs to see them (output format, context).
pub struct Mt9m112 {
    /// three pages of 256 registers
    regs: [[u16; 256]; 3],
}

const CHIP_VERSION: u16 = 0x148c;

impl Mt9m112 {
    pub fn new() -> Mt9m112 {
        let mut m = Mt9m112 { regs: [[0; 256]; 3] };
        m.reset();
        m
    }

    fn reset(&mut self) {
        self.regs = [[0; 256]; 3];
        let id = std::env::var("PALM_CAM_ID").ok().and_then(|v| u16::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(CHIP_VERSION);
        let p0 = &mut self.regs[0];
        p0[0x00] = id;
        p0[0x01] = 0x000c; // row start
        p0[0x02] = 0x001c; // column start
        p0[0x03] = 0x0400; // window height
        p0[0x04] = 0x0500; // window width
        p0[0x05] = 0x0126; // horizontal blank B
        p0[0x06] = 0x0019; // vertical blank B
        p0[0x07] = 0x0068; // horizontal blank A
        p0[0x08] = 0x000c; // vertical blank A
        p0[0x09] = 0x04d0; // shutter width
        p0[0x0a] = 0x0011; // pixel clock speed
        p0[0x0d] = 0x0008; // reset: chip enable
        p0[0x20] = 0x0300; // read mode B
        p0[0x21] = 0x040c; // read mode A
        p0[0x2b] = 0x0020; // green 1 gain
        p0[0x2c] = 0x0020;
        p0[0x2d] = 0x0020;
        p0[0x2e] = 0x0020;
        p0[0xf0] = 0;
        p0[0xff] = id;
        let p1 = &mut self.regs[1];
        p1[0x06] = 0x708e; // operating mode
        p1[0x08] = 0x0080; // output format: YCbCr
        p1[0x3a] = 0x0000; // output format control 2, context A
        p1[0x9b] = 0x0000; // ... context B
        p1[0xa1] = 0x0500; // reducer: x size B
        p1[0xa4] = 0x0400; // y size B
        p1[0xa7] = 0x0280; // x size A
        p1[0xaa] = 0x01e0; // y size A
        p1[0xff] = id;
        let p2 = &mut self.regs[2];
        p2[0x2e] = 0x0c58; // auto exposure: target luma
        p2[0x37] = 0x0080; // AE: shutter delay limits
        p2[0xc8] = 0x0000; // context control: A
        p2[0xff] = id;
    }

    fn page(&self) -> usize {
        (self.regs[0][0xf0] as usize).min(2)
    }

    fn read(&self, reg: u8) -> u16 {
        if reg == 0xf0 {
            return self.regs[0][0xf0];
        }
        self.regs[self.page()][reg as usize]
    }

    fn write(&mut self, reg: u8, val: u16) {
        if log_on() {
            eprintln!("mt9m112: write {}:{reg:02x} <- {val:04x}", self.page());
        }
        if reg == 0xf0 {
            self.regs[0][0xf0] = val & 3;
            return;
        }
        let page = self.page();
        match (page, reg) {
            (_, 0x00) | (_, 0xff) => {} // chip version: read-only
            (0, 0x0d) => {
                // bit 0 resets the sensor (held while set)
                if val & 1 != 0 {
                    let pg = self.regs[0][0xf0];
                    self.reset();
                    self.regs[0][0xf0] = pg;
                }
                self.regs[0][0x0d] = val;
            }
            (2, 0xc8) => self.regs[2][0xc8] = val & !0x8000, // restart: self-clearing
            _ => self.regs[page][reg as usize] = val,
        }
    }

    /// The output format control 2 of the context in use (R0x13A for A, R0x19B for B).
    fn out_format(&self) -> u16 {
        if self.regs[2][0xc8] & (1 << 9) != 0 {
            self.regs[1][0x9b]
        } else {
            self.regs[1][0x3a]
        }
    }

    /// The bytes the sensor sends for a w x h frame, in its output order.
    fn frame_bytes(&self, scene: &Scene, w: u32, h: u32, n: u32) -> Vec<u8> {
        let fmt = self.out_format();
        let mut out = Vec::with_capacity((w * h * 2) as usize);
        let rgb = fmt & 0x0100 != 0;
        for y in 0..h {
            let mut x = 0;
            while x < w {
                let p0 = scene.pixel(x, y, w, h, n);
                let p1 = scene.pixel((x + 1).min(w - 1), y, w, h, n);
                if rgb {
                    for p in [p0, p1].iter().take((w - x).min(2) as usize) {
                        let (r, g, b) = (p[0] as u16, p[1] as u16, p[2] as u16);
                        let (r, b) = if fmt & 1 != 0 { (b, r) } else { (r, b) };
                        let v = match (fmt >> 6) & 3 {
                            0 => (r >> 3) << 11 | (g >> 2) << 5 | b >> 3,
                            1 => (r >> 3) << 10 | (g >> 3) << 5 | b >> 3,
                            2 => (r >> 4) << 12 | (g >> 4) << 8 | (b >> 4) << 4,
                            _ => (r >> 4) << 8 | (g >> 4) << 4 | b >> 4,
                        };
                        let (hi, lo) = ((v >> 8) as u8, v as u8);
                        if fmt & 2 != 0 {
                            out.extend_from_slice(&[lo, hi]);
                        } else {
                            out.extend_from_slice(&[hi, lo]);
                        }
                    }
                } else {
                    let (y0, cb0, cr0) = ycbcr(p0);
                    let (y1, cb1, cr1) = ycbcr(p1);
                    let (cb, cr) = (((cb0 as u16 + cb1 as u16) / 2) as u8, ((cr0 as u16 + cr1 as u16) / 2) as u8);
                    let (c0, c1) = if fmt & 1 != 0 { (cr, cb) } else { (cb, cr) };
                    // default order Cb Y Cr Y; bit 1 puts luma first (Y Cb Y Cr)
                    if fmt & 2 != 0 {
                        out.extend_from_slice(&[y0, c0, y1, c1]);
                    } else {
                        out.extend_from_slice(&[c0, y0, c1, y1]);
                    }
                }
                x += 2;
            }
        }
        out
    }
}

impl Default for Mt9m112 {
    fn default() -> Self {
        Self::new()
    }
}

fn ycbcr(p: [u8; 3]) -> (u8, u8, u8) {
    let (r, g, b) = (p[0] as i32, p[1] as i32, p[2] as i32);
    let y = (66 * r + 129 * g + 25 * b + 128) / 256 + 16;
    let cb = (-38 * r - 74 * g + 112 * b + 128) / 256 + 128;
    let cr = (112 * r - 94 * g - 18 * b + 128) / 256 + 128;
    (y.clamp(0, 255) as u8, cb.clamp(0, 255) as u8, cr.clamp(0, 255) as u8)
}

/// The sensor's I2C side: address 0x48; a write sends the register then MSB, LSB pairs, a
/// read returns MSB, LSB of the register last named, both incrementing.
pub struct Mt9m112I2c {
    pub sensor: Rc<RefCell<Mt9m112>>,
    state: u8,
    reg: u8,
    hi: u8,
    reading: bool,
    second: bool,
}

impl Mt9m112I2c {
    pub fn new(sensor: Rc<RefCell<Mt9m112>>) -> Mt9m112I2c {
        Mt9m112I2c { sensor, state: 0, reg: 0, hi: 0, reading: false, second: false }
    }
}

const ADDR: u8 = 0x48;

impl I2cDevice for Mt9m112I2c {
    fn start(&mut self, _restart: bool) {
        self.state = 1; // expect the address
    }

    fn stop(&mut self) {
        self.state = 0;
    }

    fn tx(&mut self, b: u8) -> bool {
        match self.state {
            1 => {
                if b >> 1 != ADDR {
                    self.state = 0;
                    return false;
                }
                self.reading = b & 1 != 0;
                self.second = false;
                self.state = if self.reading { 4 } else { 2 };
                true
            }
            2 => {
                self.reg = b;
                self.state = 3;
                self.second = false;
                true
            }
            3 => {
                if !self.second {
                    self.hi = b;
                    self.second = true;
                } else {
                    self.sensor.borrow_mut().write(self.reg, (self.hi as u16) << 8 | b as u16);
                    self.reg = self.reg.wrapping_add(1);
                    self.second = false;
                }
                true
            }
            _ => false,
        }
    }

    fn rx(&mut self, _will_ack: bool) -> u8 {
        if self.state != 4 {
            return 0;
        }
        let v = self.sensor.borrow().read(self.reg);
        if log_on() && !self.second {
            eprintln!("mt9m112: read {}:{:02x} -> {v:04x}", self.sensor.borrow().page(), self.reg);
        }
        if !self.second {
            self.second = true;
            (v >> 8) as u8
        } else {
            self.second = false;
            self.reg = self.reg.wrapping_add(1);
            v as u8
        }
    }
}

// ---------------------------------------------------------------- the QCI

pub struct Qci {
    cicr: [u32; 5],
    cisr: u32,
    cifr: u32,
    citor: u32,
    pub sensor: Rc<RefCell<Mt9m112>>,
    pub scene: Scene,
    /// the frame being sent: one byte stream per FIFO, and how far each has been read
    planes: [Vec<u8>; 3],
    pos: [usize; 3],
    capturing: bool,
    /// a disable asked for: stop at the end of this frame
    stopping: bool,
    in_frame: bool,
    frames: u32,
    /// OSCR when the next frame starts, and when the one being sent ends if nobody reads it
    next_frame: u32,
    frame_end: u32,
    frame_ticks: u32,
    idle_calls: u32,
}

impl Qci {
    pub fn new(sensor: Rc<RefCell<Mt9m112>>) -> Qci {
        let fps = std::env::var("PALM_CAMERA_FPS").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(15).clamp(1, 60);
        Qci {
            cicr: [0; 5],
            cisr: 0,
            cifr: 0,
            citor: 0,
            sensor,
            scene: Scene::new(),
            planes: Default::default(),
            pos: [0; 3],
            capturing: false,
            stopping: false,
            in_frame: false,
            frames: 0,
            next_frame: 0,
            frame_end: 0,
            frame_ticks: 3_250_000 / fps,
            idle_calls: 0,
        }
    }

    fn left(&self, i: usize) -> usize {
        self.planes[i].len() - self.pos[i]
    }

    /// Status bits that follow the FIFOs: RDAV (data to read) and FEMPTY.
    fn fifo_status(&mut self, req: &mut DmaReq) {
        for i in 0..3 {
            let have = self.left(i) > 0;
            if have {
                self.cisr = (self.cisr | 1 << (12 + i)) & !(1 << (9 + i));
            } else {
                self.cisr = (self.cisr & !(1 << (12 + i))) | 1 << (9 + i);
            }
            req.set(CMR_QCI[i], have && self.cicr[0] & 0x8000_0000 != 0);
        }
    }

    fn irq(&self, ic: &mut Ic) {
        let m = self.cicr[0];
        let mut s = self.cisr;
        for (mask, bits) in [(0x001, 0x0007), (0x002, 0x0008), (0x004, 0x0010), (0x008, 0x0020), (0x010, 0x0040), (0x020, 0x0080), (0x040, 0x0100), (0x080, 0x0e00), (0x100, 0x7000), (0x200, 0x8000)] {
            if m & mask != 0 {
                s &= !bits;
            }
        }
        ic.set(I_CAMERA, s != 0);
    }

    fn size(&self) -> (u32, u32) {
        (((self.cicr[1] >> 15) & 0x7ff) + 1, (self.cicr[3] & 0x7ff) + 1)
    }

    fn start_frame(&mut self) {
        let (w, h) = self.size();
        // the DAL's 1x1 capture at boot (to start the sensor clock) needs no live source
        if w * h >= 256 {
            self.scene.refresh();
        }
        let bytes = self.sensor.borrow().frame_bytes(&self.scene, w, h, self.frames);
        let planar = (self.cicr[1] >> 3) & 3 == 2 && self.cicr[1] & (1 << 10) != 0;
        if planar {
            // the QCI splits Cb Y Cr Y into Y, Cb and Cr; the sensor's swaps are taken as set
            // to give that order
            let mut p: [Vec<u8>; 3] = Default::default();
            for q in bytes.chunks_exact(4) {
                p[1].push(q[0]);
                p[0].push(q[1]);
                p[2].push(q[2]);
                p[0].push(q[3]);
            }
            self.planes = p;
        } else {
            self.planes = [bytes, Vec::new(), Vec::new()];
        }
        self.pos = [0; 3];
        self.in_frame = true;
        self.frames += 1;
        self.cisr |= 0x10; // SOF
        if log_on() {
            eprintln!("qci: frame {} {w}x{h}, cicr1 {:08x}, format {:04x}, {} bytes", self.frames, self.cicr[1], self.sensor.borrow().out_format(), self.planes.iter().map(|p| p.len()).sum::<usize>());
        }
    }

    /// Frame timing; `oscr` is the OS timer (3.25 MHz).
    pub fn periodic(&mut self, ic: &mut Ic, req: &mut DmaReq, oscr: u32) {
        if !self.capturing {
            self.idle_calls = self.idle_calls.wrapping_add(1);
            if self.idle_calls & 0x3FFF == 0 {
                self.scene.idle();
            }
            return;
        }
        if self.in_frame {
            // a frame nobody reads still ends on time: the sensor keeps sending, the FIFOs
            // overrun (IFO) and the rest of the frame is lost; one being read ends when drained
            let untouched = self.pos.iter().all(|&p| p == 0);
            if untouched && oscr.wrapping_sub(self.frame_end) as i32 >= 0 {
                for i in 0..3 {
                    if self.left(i) > 0 {
                        self.cisr |= 1 << i;
                        self.pos[i] = self.planes[i].len();
                    }
                }
                self.fifo_status(req);
            }
            if (0..3).all(|i| self.left(i) == 0) {
                self.in_frame = false;
                self.cisr |= 0x08; // EOF
                if log_on() {
                    eprintln!("qci: end of frame {}, cicr0 {:08x}", self.frames, self.cicr[0]);
                }
                if self.stopping || self.cicr[0] & (1 << 29) != 0 {
                    // a disable, or still capture: one frame and stop
                    self.capturing = false;
                    self.stopping = false;
                    self.cicr[0] &= !(1 << 28);
                    self.cisr |= 0x20; // CDD
                }
                self.irq(ic);
            }
        } else if oscr.wrapping_sub(self.next_frame) as i32 >= 0 {
            self.next_frame = oscr.wrapping_add(self.frame_ticks);
            self.frame_end = oscr.wrapping_add(self.frame_ticks * 3 / 4);
            self.start_frame();
            self.fifo_status(req);
            self.irq(ic);
        }
    }

    fn fifo_read(&mut self, ic: &mut Ic, req: &mut DmaReq, i: usize, size: u32) -> u32 {
        let mut v = 0u32;
        for k in 0..size.min(4) {
            if self.pos[i] < self.planes[i].len() {
                v |= (self.planes[i][self.pos[i]] as u32) << (8 * k);
                self.pos[i] += 1;
            }
        }
        if self.left(i) == 0 {
            self.fifo_status(req);
            self.irq(ic);
        }
        v
    }

    pub fn read(&mut self, ic: &mut Ic, req: &mut DmaReq, off: u32, size: u32) -> Option<u32> {
        Some(match off {
            0x00..=0x10 if off & 3 == 0 => self.cicr[(off >> 2) as usize],
            0x14 => self.cisr,
            0x18 => {
                let lv = |i: usize| self.left(i).min(if i == 0 { 128 } else { 64 }) as u32;
                (self.cifr & 0x3f) | lv(0) << 8 | lv(1) << 16 | lv(2) << 23
            }
            0x1c => self.citor,
            0x28 => self.fifo_read(ic, req, 0, size),
            0x30 => self.fifo_read(ic, req, 1, size),
            0x38 => self.fifo_read(ic, req, 2, size),
            _ => return None,
        })
    }

    pub fn write(&mut self, ic: &mut Ic, req: &mut DmaReq, off: u32, val: u32, oscr: u32) -> bool {
        match off {
            0x00 => {
                let was = self.cicr[0];
                self.cicr[0] = val & !(1 << 27);
                if val & (1 << 27) != 0 && self.capturing {
                    // DIS: finish the frame (QDM-style quick disable when none is running)
                    if self.in_frame {
                        self.stopping = true;
                    } else {
                        self.capturing = false;
                        self.cicr[0] &= !(1 << 28);
                        self.cisr |= 0x40; // CQD
                    }
                } else if val & (1 << 28) != 0 && was & (1 << 28) == 0 {
                    self.capturing = true;
                    self.stopping = false;
                    self.next_frame = oscr;
                    if log_on() {
                        eprintln!("qci: enable, cicr0 {val:08x} cicr1 {:08x} cicr3 {:08x} cicr4 {:08x}", self.cicr[1], self.cicr[3], self.cicr[4]);
                    }
                } else if val & (1 << 28) == 0 && was & (1 << 28) != 0 {
                    self.capturing = false;
                    self.in_frame = false;
                    self.planes = Default::default();
                    self.pos = [0; 3];
                }
                self.fifo_status(req);
            }
            0x04..=0x10 if off & 3 == 0 => self.cicr[(off >> 2) as usize] = val,
            0x14 => self.cisr &= !(val & 0x81ff), // W1C status (not RDAV/FEMPTY, which follow the FIFOs)
            0x18 => {
                if val & 8 != 0 {
                    // RESET_F: empty the FIFOs (the rest of a frame is lost)
                    for i in 0..3 {
                        self.pos[i] = self.planes[i].len();
                    }
                    self.fifo_status(req);
                }
                self.cifr = val & 0x37;
            }
            0x1c => self.citor = val,
            _ => return false,
        }
        self.irq(ic);
        true
    }
}
