//! palm-emu: run a Palm Centro (or Treo 755p) image.
//!
//!   palm-emu ROM [options]
//!     --model centro|755p  the board (default centro; the 755p is kept as a second model)
//!     --log-uarts         print every byte on every UART (the radio protocol, on a real ROM)
//!     --radio-control ADDR  a socket (a Unix socket's path, or tcp:PORT / HOST:PORT for TCP,
//!                         the only form on Windows) for the radio's host lines (SET, GET, CALL,
//!                         ANSWER, HANGUP, SMS; WATCH streams what the guest did; see
//!                         docs/radio.md) and, headless, the UI: KEY name [ms], TAP x y [ms],
//!                         SHOT file.png, SAVE (the flash image), TIME; and for a front end
//!                         that holds its own keys and stylus, KEYDOWN name, KEYUP name,
//!                         TOUCH x y 1 (down or moved), TOUCH x y 0 (up); keep a path short
//!     --headless SECS     no window: run SECS seconds of guest time, then exit (`inf`: until
//!                         killed, with SIGTERM or SIGINT saving the flash first)
//!     --frame-file FILE   with --headless, each changed frame written to FILE for a front end
//!                         to map: a 16-byte header (magic `PLFB`, a sequence
//!                         number, odd while the frame is being written, width, height; u32
//!                         little-endian) and the frame, RGB565 little-endian
//!     --shot FILE.png     with --headless, save the last frame
//!     --keys SPEC         press keys at set times: key:down_ms:up_ms,... (key: a letter, or
//!                         home power phone calendar mail call left right up down center
//!                         option shift alt menu space enter backspace sideup sidedown
//!                         sideactivate hotsync, or tap@X.Y for the stylus at screen pixel
//!                         X,Y); times are guest milliseconds
//!     --shot-at MS:FILE   with --headless, also save the frame at guest time MS (repeatable)
//!     --mips N            guest instructions per second of real time (default 26, uARM's
//!                         rate: the OS timer ticks once per 8 instructions at 3.25 MHz)
//!     --lenient           unmapped reads give 0 and writes are dropped
//!     --stop-unmapped     stop at the first unmapped access
//!     --trace N           print the first N instructions
//!     --every N           convert every Nth LCD frame to pixels (default 4)
//!     --realtime          with --headless, keep guest time to wall-clock time
//!     --sd FILE           an SD card in the slot: a raw image (also PALM_SD=FILE)
//!     --wav FILE          with --headless, save the sound the guest played (48 kHz stereo)
//!     --mute              no sound from the window
//!
//! Keys in the window (macOS, Linux, Windows): letters, digits, space, '.', Return, Backspace
//! and the arrows are themselves; Esc is Power, F1 Phone, F2 Calendar, F3 Mail, F4 Home, F5
//! Call, F6 the side button, Page Up/Down the side volume keys, '\' the centre of the
//! five-way, Left Alt (Option on a Mac) Palm's Option, Right Alt Alt, Left Control Menu, F7
//! HotSync, F8 takes the SD card out or puts it back, F12 hides or shows the Centro's front
//! keys under the screen (laid out as on the device, each clickable, the key under the mouse
//! named with its computer key; PALM_NO_STRIP=1 starts without them). The mouse is the stylus.

use palm_emu::{Key, Model, Palm, RunStop};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Instant;

fn key_by_name(s: &str) -> Option<Key> {
    if let Some(rc) = s.strip_prefix("kp@") {
        // kp@R.C: the keypad matrix cell at row R, column C
        let (r, c) = rc.split_once('.')?;
        return Some(Key::Matrix(r.parse().ok()?, c.parse().ok()?));
    }
    Some(match s {
        "home" => Key::Home,
        "power" => Key::Power,
        "phone" => Key::Phone,
        "calendar" => Key::Calendar,
        "mail" => Key::Mail,
        "call" => Key::Call,
        "left" => Key::Left,
        "right" => Key::Right,
        "up" => Key::Up,
        "down" => Key::Down,
        "center" => Key::Center,
        "option" => Key::Option,
        "shift" => Key::Shift,
        "alt" => Key::Alt,
        "menu" => Key::Menu,
        "space" => Key::Space,
        "enter" => Key::Enter,
        "backspace" => Key::Backspace,
        "sideup" => Key::SideUp,
        "sidedown" => Key::SideDown,
        "sideactivate" => Key::SideActivate,
        "hotsync" => Key::HotSync,
        c if c.chars().count() == 1 => Key::Char(c.chars().next()?.to_ascii_lowercase()),
        _ => return None,
    })
}

struct TestKey {
    /// a key, or the stylus at a screen pixel
    key: Option<Key>,
    tap: Option<(u32, u32)>,
    down_ms: u64,
    up_ms: u64,
    state: u8,
}

fn parse_keys(spec: &str) -> Vec<TestKey> {
    spec.split(',')
        .filter(|s| !s.is_empty())
        .filter_map(|item| {
            let mut p = item.split(':');
            let name = p.next()?;
            let (key, tap) = match name.strip_prefix("tap@") {
                Some(xy) => {
                    let (x, y) = xy.split_once('.')?;
                    (None, Some((x.parse().ok()?, y.parse().ok()?)))
                }
                None => (Some(key_by_name(name)?), None),
            };
            let down_ms = p.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let up_ms = p.next().and_then(|v| v.parse().ok()).unwrap_or(down_ms + 100);
            Some(TestKey { key, tap, down_ms, up_ms, state: 0 })
        })
        .collect()
}

/// A PNG of an RGB565 frame, uncompressed (stored deflate blocks), with no dependencies.
fn write_png(path: &str, px: &[u16], w: u32, h: u32) -> std::io::Result<()> {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    }
    let mut raw = Vec::with_capacity((w * h * 3 + h) as usize);
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            let p = px[(y * w + x) as usize];
            let (r, g, b) = ((p >> 11) & 31, (p >> 5) & 63, p & 31);
            raw.extend_from_slice(&[((r << 3) | (r >> 2)) as u8, ((g << 2) | (g >> 4)) as u8, ((b << 3) | (b >> 2)) as u8]);
        }
    }
    let mut z = vec![0x78, 0x01];
    for (i, block) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(last as u8);
        z.extend_from_slice(&(block.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    std::fs::write(path, out)
}

struct Opts {
    rom: String,
    headless: Option<f64>,
    shot: Option<String>,
    shots_at: Vec<(u64, String)>,
    keys: Vec<TestKey>,
    mips: f64,
    lenient: bool,
    stop_unmapped: bool,
    trace: u64,
    every: u32,
    model: Model,
    log_uarts: bool,
    radio_control: Option<String>,
    realtime: bool,
    wav: Option<String>,
    sd: Option<String>,
    mute: bool,
    frame_file: Option<String>,
}

/// The guest's sound, from its codec's DAC rate to 48 kHz (linear).
struct Resampler {
    phase: f64,
    prev: [i16; 2],
}

impl Resampler {
    const RATE: u32 = 48000;

    fn new() -> Resampler {
        Resampler { phase: 0.0, prev: [0, 0] }
    }

    /// Guest frames (left in bits 0-15, right in 16-31) played at `rate` Hz, appended to
    /// `out` at 48 kHz.
    fn run(&mut self, frames: &[u32], rate: u32, out: &mut Vec<[i16; 2]>) {
        let step = rate as f64 / Self::RATE as f64;
        for &w in frames {
            let cur = [w as u16 as i16, (w >> 16) as u16 as i16];
            while self.phase < 1.0 {
                let t = self.phase;
                let mix = |a: i16, b: i16| (a as f64 + (b as f64 - a as f64) * t) as i16;
                out.push([mix(self.prev[0], cur[0]), mix(self.prev[1], cur[1])]);
                self.phase += step;
            }
            self.phase -= 1.0;
            self.prev = cur;
        }
    }
}

/// Take what the guest played since the last call, at 48 kHz.
fn drain_audio(c: &mut Palm, rs: &mut Resampler, out: &mut Vec<[i16; 2]>) {
    let rate = c.machine.soc.ac97.dac_rate();
    let frames = std::mem::take(&mut c.machine.soc.ac97.audio_out);
    rs.run(&frames, rate, out);
}

fn write_wav(path: &str, frames: &[[i16; 2]]) -> std::io::Result<()> {
    let data = frames.len() as u32 * 4;
    let mut v = Vec::with_capacity(44 + data as usize);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&Resampler::RATE.to_le_bytes());
    v.extend_from_slice(&(Resampler::RATE * 4).to_le_bytes());
    v.extend_from_slice(&4u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data.to_le_bytes());
    for f in frames {
        v.extend_from_slice(&f[0].to_le_bytes());
        v.extend_from_slice(&f[1].to_le_bytes());
    }
    std::fs::write(path, v)
}

fn parse_args() -> Opts {
    let mut a = std::env::args().skip(1);
    let mut o = Opts { rom: String::new(), headless: None, shot: None, shots_at: Vec::new(), keys: Vec::new(), mips: 26.0, lenient: false, stop_unmapped: false, trace: 0, every: 4, model: Model::Centro, log_uarts: false, radio_control: None, realtime: false, wav: None, sd: None, mute: false, frame_file: None };
    while let Some(s) = a.next() {
        match s.as_str() {
            "--headless" => o.headless = a.next().and_then(|v| v.parse().ok()),
            "--shot" => o.shot = a.next(),
            "--shot-at" => {
                if let Some((ms, f)) = a.next().as_deref().and_then(|v| v.split_once(':')) {
                    o.shots_at.push((ms.parse().unwrap_or(0), f.to_string()));
                }
            }
            "--keys" => o.keys = parse_keys(&a.next().unwrap_or_default()),
            "--mips" => o.mips = a.next().and_then(|v| v.parse().ok()).unwrap_or(26.0),
            "--lenient" => o.lenient = true,
            "--stop-unmapped" => o.stop_unmapped = true,
            "--trace" => o.trace = a.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--model" => {
                let m = a.next().unwrap_or_default();
                o.model = Model::parse(&m).unwrap_or_else(|| {
                    eprintln!("palm-emu: unknown model {m} (755p, centro)");
                    std::process::exit(2);
                })
            }
            "--log-uarts" => o.log_uarts = true,
            "--realtime" => o.realtime = true,
            "--radio-control" => o.radio_control = a.next(),
            "--wav" => o.wav = a.next(),
            "--sd" => o.sd = a.next(),
            "--mute" => o.mute = true,
            "--frame-file" => o.frame_file = a.next(),
            "--every" => o.every = a.next().and_then(|v| v.parse().ok()).unwrap_or(4),
            "-h" | "--help" => {
                eprintln!("usage: palm-emu ROM [--headless SECS] [--shot FILE.png] [--shot-at MS:FILE] [--keys SPEC] [--mips N] [--lenient] [--stop-unmapped] [--trace N] [--every N]");
                std::process::exit(0);
            }
            _ if o.rom.is_empty() => o.rom = s,
            _ => {
                eprintln!("palm-emu: unknown argument {s}");
                std::process::exit(2);
            }
        }
    }
    if o.rom.is_empty() {
        eprintln!("usage: palm-emu ROM [options]  (--help)");
        std::process::exit(2);
    }
    o
}

/// the shortest press a front end's KEYDOWN and KEYUP make, in guest milliseconds (the
/// Centro's keypad is scanned every few)
const KEY_MIN_MS: u64 = 60;

fn apply_test_keys(c: &mut Palm, keys: &mut [TestKey], guest_ms: u64) {
    for k in keys.iter_mut() {
        if k.state == 0 && guest_ms >= k.down_ms {
            match (k.key, k.tap) {
                (Some(key), _) => c.key(key, true),
                (None, at) => {
                    c.touch(at);
                    c.machine.wake();
                }
            }
            k.state = 1;
        }
        if k.state == 1 && guest_ms >= k.up_ms {
            match k.key {
                Some(key) => c.key(key, false),
                None => c.touch(None),
            }
            k.state = 2;
        }
    }
}

/// A line from a control connection, and where its answer goes.
struct Req {
    line: String,
    reply: Sender<String>,
}

/// The modem's host side on a socket: a Unix socket's path, or `tcp:PORT` / `HOST:PORT` for TCP
/// (127.0.0.1 unless a host is named; the only form on Windows). Each line is a host command
/// answered by one line; `WATCH` keeps the connection and streams `EV ...` lines of what the
/// guest did.
struct RadioCtl {
    rx: Receiver<Req>,
    watchers: Vec<Sender<String>>,
}

/// A control connection: its lines to the emulator, the answers back (a WATCH's go on).
fn serve<R: Read + Send + 'static, W: Write + Send + 'static>(conn: R, mut w: W, tx: Sender<Req>) {
    std::thread::spawn(move || {
        for line in BufReader::new(conn).lines().map_while(Result::ok) {
            let (rtx, rrx) = channel();
            if tx.send(Req { line, reply: rtx }).is_err() {
                return;
            }
            // a WATCH answers many lines; anything else answers one
            for r in rrx.iter() {
                if w.write_all(format!("{r}\n").as_bytes()).is_err() {
                    return;
                }
            }
        }
    });
}

impl RadioCtl {
    fn listen(path: &str) -> RadioCtl {
        let (tx, rx) = channel::<Req>();
        let tcp = path.strip_prefix("tcp:").map(|p| format!("127.0.0.1:{p}")).or_else(|| (cfg!(windows) || path.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok())).then(|| path.to_string()));
        if let Some(addr) = tcp {
            let l = std::net::TcpListener::bind(&addr).unwrap_or_else(|e| {
                eprintln!("palm-emu: {addr}: {e}");
                std::process::exit(1);
            });
            std::thread::spawn(move || {
                for conn in l.incoming().flatten() {
                    let _ = conn.set_nodelay(true);
                    let Ok(w) = conn.try_clone() else { continue };
                    serve(conn, w, tx.clone());
                }
            });
        } else {
            #[cfg(unix)]
            {
                let _ = std::fs::remove_file(path);
                let l = std::os::unix::net::UnixListener::bind(path).unwrap_or_else(|e| {
                    eprintln!("palm-emu: {path}: {e}");
                    std::process::exit(1);
                });
                std::thread::spawn(move || {
                    for conn in l.incoming().flatten() {
                        let Ok(w) = conn.try_clone() else { continue };
                        serve(conn, w, tx.clone());
                    }
                });
            }
        }
        eprintln!("radio control on {path}");
        RadioCtl { rx, watchers: Vec::new() }
    }

    /// Answer radio commands; UI commands (KEY, TAP, SHOT, TIME) are handed back to the caller.
    fn service(&mut self, c: &mut Palm) -> Vec<Req> {
        let mut ui = Vec::new();
        while let Ok(r) = self.rx.try_recv() {
            let w = r.line.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
            if matches!(w.as_str(), "KEY" | "TAP" | "SHOT" | "TIME" | "SAVE" | "KEYDOWN" | "KEYUP" | "TOUCH") {
                ui.push(r);
                continue;
            }
            if r.line.trim().eq_ignore_ascii_case("WATCH") {
                // as the radio line protocol has it : what follows is news; a
                // bridge waits for this line
                let _ = r.reply.send("OK watching".into());
                self.watchers.push(r.reply);
            } else {
                let answer = match c.hci.as_mut() {
                    Some(h) => h.host_command(&r.line),
                    None => c.modem.host_command(&r.line),
                };
                let _ = r.reply.send(answer);
            }
        }
        let mut evs = c.modem.take_events();
        if let Some(h) = c.hci.as_mut() {
            evs.extend(h.take_events());
        }
        for ev in evs {
            if c.log_uarts {
                eprintln!("radio event: {ev}");
            }
            self.watchers.retain(|w| w.send(format!("EV {ev}")).is_ok());
        }
        ui
    }
}

/// A headless UI command from the control socket, at guest time `ms`:
/// `KEY name [hold_ms]`, `TAP x y [hold_ms]`, `SHOT file.png`, `SAVE` (the flash image), `TIME`.
fn ui_command(c: &mut Palm, keys: &mut Vec<TestKey>, ms: u64, r: Req) {
    let p: Vec<&str> = r.line.split_whitespace().collect();
    let num = |i: usize, d: u64| p.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
    let answer = match p[0].to_ascii_uppercase().as_str() {
        "KEY" => match p.get(1).and_then(|n| key_by_name(n)) {
            Some(k) => {
                keys.push(TestKey { key: Some(k), tap: None, down_ms: ms + 1, up_ms: ms + 1 + num(2, 150), state: 0 });
                format!("OK {ms}")
            }
            None => "ERR key".into(),
        },
        "TAP" => {
            keys.push(TestKey { key: None, tap: Some((num(1, 0) as u32, num(2, 0) as u32)), down_ms: ms + 1, up_ms: ms + 1 + num(3, 150), state: 0 });
            format!("OK {ms}")
        }
        // a front end's own keys and stylus, at once; a key let go sooner than KEY_MIN_MS after
        // its press is held that long (a compositor may send a short back or home press as a press
        // and a release together: the keypad scan never saw it down)
        "KEYDOWN" | "KEYUP" => match p.get(1).and_then(|n| key_by_name(n)) {
            Some(k) => {
                let down = p[0].eq_ignore_ascii_case("KEYDOWN");
                keys.retain(|t| t.state != 2);
                if down {
                    c.key(k, true);
                    c.machine.wake();
                    // held until its release (state 1: down, up at u64::MAX)
                    keys.push(TestKey { key: Some(k), tap: None, down_ms: ms, up_ms: u64::MAX, state: 1 });
                } else {
                    match keys.iter_mut().find(|t| t.key == Some(k) && t.state == 1 && t.up_ms == u64::MAX) {
                        Some(t) => t.up_ms = ms.max(t.down_ms + KEY_MIN_MS),
                        None => c.key(k, false),
                    }
                }
                format!("OK {ms}")
            }
            None => "ERR key".into(),
        },
        "TOUCH" => {
            if num(3, 0) == 1 {
                c.touch(Some((num(1, 0).min(319) as u32, num(2, 0).min(319) as u32)));
                c.machine.wake();
            } else {
                c.touch(None);
            }
            format!("OK {ms}")
        }
        "SHOT" => {
            let (px, w, h) = c.frame();
            match p.get(1) {
                Some(path) if w > 0 && write_png(path, px, w, h).is_ok() => format!("OK {ms}"),
                _ => "ERR shot".into(),
            }
        }
        "SAVE" => {
            // write the flash image now (it is otherwise written when the run ends)
            if let Some(d) = c.machine.soc.doch.as_mut() {
                d.save();
            }
            if let Some(n) = c.machine.soc.nand.as_mut() {
                n.save();
            }
            format!("OK {ms}")
        }
        _ => format!("OK {ms}"),
    };
    let _ = r.reply.send(answer);
}

/// The frames for a front end in another process (--frame-file): rewritten in place whenever
/// the LCD has a new one, the sequence number odd while it is written.
struct FrameFile {
    file: std::fs::File,
    seq: u32,
    last: u64,
    buf: Vec<u8>,
    size: (u32, u32),
}

impl FrameFile {
    const MAGIC: u32 = u32::from_le_bytes(*b"PLFB");

    fn create(path: &str) -> FrameFile {
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path).unwrap_or_else(|e| {
            eprintln!("palm-emu: {path}: {e}");
            std::process::exit(1);
        });
        FrameFile { file, seq: 0, last: u64::MAX, buf: Vec::new(), size: (0, 0) }
    }

    fn header(&self, seq: u32, w: u32, h: u32) -> [u8; 16] {
        let mut b = [0u8; 16];
        for (i, v) in [Self::MAGIC, seq, w, h].into_iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    fn update(&mut self, c: &Palm) {
        let n = c.machine.soc.lcd.frames_out;
        if n == self.last {
            return;
        }
        self.last = n;
        let (px, w, h) = c.frame();
        if w == 0 {
            return;
        }
        // only a frame that differs from the last one written: the LCD scans out the same
        // picture over and over, and each new one costs the front end a texture
        if self.size == (w, h) && self.buf.len() == px.len() * 2 && self.buf.chunks_exact(2).zip(px).all(|(b, p)| u16::from_le_bytes([b[0], b[1]]) == *p) {
            return;
        }
        self.size = (w, h);
        self.buf.clear();
        self.buf.extend(px.iter().flat_map(|p| p.to_le_bytes()));
        let _ = palm_emu::fileio::write_all_at(&self.file, &self.header(self.seq | 1, w, h), 0);
        let _ = palm_emu::fileio::write_all_at(&self.file, &self.buf, 16);
        self.seq = (self.seq | 1).wrapping_add(1);
        let _ = palm_emu::fileio::write_all_at(&self.file, &self.header(self.seq, w, h), 0);
    }
}

/// set by SIGTERM or SIGINT: a headless run ends (saving its flash) at the next millisecond
fn stop_flag() -> &'static std::sync::atomic::AtomicBool {
    static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn on_signal(_: i32) {
        STOP.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    // SAFETY: the handler only stores to an atomic
    unsafe {
        signal(2, on_signal); // SIGINT
        signal(15, on_signal); // SIGTERM
    }
    &STOP
}

/// PALM_PROF=FILE (the `sampler` feature, Linux on aarch64): the program counter 1000 times a
/// second of CPU time, written at the end with the executable's load address, for addr2line.
#[cfg(all(feature = "sampler", target_os = "linux", target_arch = "aarch64"))]
mod sampler {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const N: usize = 1 << 20;
    static mut PCS: [u64; N] = [0; N];
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn on_prof(_: i32, _: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
        // SAFETY: the kernel hands a ucontext_t; each sample's slot is claimed once
        unsafe {
            let uc = ctx as *mut libc::ucontext_t;
            let pc = (*uc).uc_mcontext.pc;
            let i = NEXT.fetch_add(1, Ordering::Relaxed);
            if i < N {
                *std::ptr::addr_of_mut!(PCS[i]) = pc;
            }
        }
    }

    pub fn start() {
        if std::env::var_os("PALM_PROF").is_none() {
            return;
        }
        // SAFETY: a plain signal handler and an interval timer
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_prof as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigaction(libc::SIGPROF, &sa, std::ptr::null_mut());
            let t = libc::itimerval { it_interval: libc::timeval { tv_sec: 0, tv_usec: 1000 }, it_value: libc::timeval { tv_sec: 0, tv_usec: 1000 } };
            libc::setitimer(libc::ITIMER_PROF, &t, std::ptr::null_mut());
        }
    }

    pub fn finish() {
        let Some(path) = std::env::var_os("PALM_PROF") else { return };
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        let exe = std::fs::read_link("/proc/self/exe").map(|p| p.display().to_string()).unwrap_or_default();
        let base = maps.lines().find(|l| l.ends_with(&exe)).and_then(|l| u64::from_str_radix(l.split('-').next()?, 16).ok()).unwrap_or(0);
        let n = NEXT.load(Ordering::Relaxed).min(N);
        let mut out = format!("base {base:x}\n");
        for i in 0..n {
            // SAFETY: written before n was read
            let pc = unsafe { *std::ptr::addr_of!(PCS[i]) };
            out.push_str(&format!("{:x}\n", pc.wrapping_sub(base)));
        }
        let _ = std::fs::write(path, out);
    }
}

fn main() {
    #[cfg(all(feature = "sampler", target_os = "linux", target_arch = "aarch64"))]
    sampler::start();
    let mut o = parse_args();
    let rom = std::fs::read(&o.rom).unwrap_or_else(|e| {
        eprintln!("palm-emu: {}: {e}", o.rom);
        std::process::exit(1);
    });
    eprintln!("read {} bytes of ROM", rom.len());
    let mut c = Palm::new(o.model, rom);
    c.log_uarts = o.log_uarts;
    c.machine.abort_tail = std::env::var("PALM_ABORT_TAIL").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut radio = o.radio_control.as_deref().map(RadioCtl::listen);
    eprintln!("model {:?}", o.model);
    c.machine.soc.lenient = o.lenient;
    c.machine.stop_on_unmapped = o.stop_unmapped;
    c.machine.soc.lcd.every = o.every.max(1);
    let per_ms = (o.mips * 1000.0) as u64;
    c.machine.ips = per_ms * 1000;
    if let Some(p) = o.sd.as_deref() {
        if let Err(e) = c.insert_sd(p) {
            eprintln!("palm-emu: SD card {p}: {e}");
        }
    }

    if o.trace > 0 {
        c.machine.trace = true;
        c.machine.run(o.trace);
        c.machine.trace = false;
    }

    if let Some(secs) = o.headless {
        let total_ms = (secs * 1000.0) as u64;
        let start = Instant::now();
        let mut ms = 0;
        let (mut rs, mut wav) = (Resampler::new(), Vec::new());
        let mut frames = o.frame_file.as_deref().map(FrameFile::create);
        let stop = stop_flag();
        while ms < total_ms && !stop.load(std::sync::atomic::Ordering::Relaxed) {
            apply_test_keys(&mut c, &mut o.keys, ms);
            if let Some(r) = radio.as_mut() {
                for req in r.service(&mut c) {
                    ui_command(&mut c, &mut o.keys, ms, req);
                }
            } else if c.log_uarts {
                for ev in c.modem.take_events() {
                    eprintln!("radio event: {ev}");
                }
            }
            match c.run_ms(per_ms) {
                RunStop::Budget => {}
                RunStop::Sleeping => {
                    eprintln!("guest sleeping at {ms} ms");
                }
                RunStop::Unmapped(pa, w) => {
                    eprintln!("stopped: {} at unmapped 0x{pa:08x}, pc 0x{:08x}", if w { "write" } else { "read" }, c.machine.cpu.cur_pc);
                    break;
                }
            }
            ms += 1;
            if o.wav.is_some() {
                drain_audio(&mut c, &mut rs, &mut wav);
            } else {
                c.machine.soc.ac97.audio_out.clear();
            }
            if let Some(f) = frames.as_mut() {
                f.update(&c);
            }
            for (at, path) in &o.shots_at {
                if *at == ms {
                    let (px, w, h) = c.frame();
                    if w > 0 && write_png(path, px, w, h).is_ok() {
                        eprintln!("saved frame at {ms} ms to {path}");
                    }
                }
            }
            if o.realtime {
                let ahead = ms as f64 / 1000.0 - start.elapsed().as_secs_f64();
                if ahead > 0.002 {
                    std::thread::sleep(std::time::Duration::from_secs_f64(ahead));
                }
            }
        }
        if std::env::var_os("PALM_DUMP_GPIO").is_some() {
            // the pins the guest set up: inputs with edge detection are its interrupt lines
            for (n, out, lvl, afr, rise, fall) in c.machine.soc.gpio.describe() {
                if out || afr != 0 || rise || fall {
                    eprintln!("gpio {n:3}: {} {} af{afr}{}{}", if out { "out" } else { "in " }, lvl as u8, if rise { " rise" } else { "" }, if fall { " fall" } else { "" });
                }
            }
        }
        if let Ok(spec) = std::env::var("PALM_DUMP_RAM") {
            // PALM_DUMP_RAM=pa,len: hex dump of physical memory at the end
            let mut it = spec.split(',').map(|x| u32::from_str_radix(x.trim().trim_start_matches("0x"), 16).unwrap_or(0));
            let (pa, len) = (it.next().unwrap_or(0) & !15, it.next().unwrap_or(256));
            use palm_emu::Bus;
            for row in (0..len).step_by(16) {
                let words: Vec<String> = (0..4).map(|k| format!("{:08x}", c.machine.soc.read(pa + row + 4 * k, 4).unwrap_or(0xdeadbeef))).collect();
                eprintln!("{:08x}: {}", pa + row, words.join(" "));
            }
        }
        if std::env::var_os("PALM_DUMP_MMU").is_some() {
            eprint!("{}", c.machine.describe_mmu());
        }
        if let Some(n) = c.machine.soc.nand.as_mut() {
            n.save();
        }
        if let Some(d) = c.machine.soc.doch.as_mut() {
            d.save();
        }
        let el = start.elapsed().as_secs_f64();
        #[cfg(all(feature = "sampler", target_os = "linux", target_arch = "aarch64"))]
        sampler::finish();
        if let Some(p) = o.wav.as_deref() {
            match write_wav(p, &wav) {
                Ok(()) => eprintln!("wrote {:.1} s of sound to {p}", wav.len() as f64 / 48000.0),
                Err(e) => eprintln!("palm-emu: {p}: {e}"),
            }
        }
        eprintln!(
            "ran {} cycles in {:.2} s ({:.1} M/s), {:.0}% of them idle (skipped), pc 0x{:08x}, {} frames",
            c.machine.cycles,
            el,
            c.machine.cycles as f64 / el / 1e6,
            100.0 * c.machine.idle_cycles as f64 / c.machine.cycles.max(1) as f64,
            c.machine.cpu.cur_pc,
            c.machine.soc.lcd.frames_out
        );
        if let Some((built, run, clears)) = c.machine.cpu.block_stats() {
            eprintln!("blocks: {built} built, {run} run, {clears} clears, {:.1} instructions a block", (c.machine.cycles - c.machine.idle_cycles) as f64 / run.max(1) as f64);
            eprintln!("blocks: cleared by reset, MMU switch, page table, icache all, TLB: {:?}", c.machine.cpu.gen_causes);
            #[cfg(target_arch = "aarch64")]
            if let Some((compiled, native, interp)) = c.machine.cpu.jit_stats() {
                eprintln!("jit: {compiled} blocks compiled, {native} words native, {interp} through exec");
            }
        }
        if let Some(path) = &o.shot {
            let (px, w, h) = c.frame();
            if w == 0 {
                eprintln!("no frame to save: the LCD was never enabled");
            } else if let Err(e) = write_png(path, px, w, h) {
                eprintln!("{path}: {e}");
            } else {
                eprintln!("saved {w}x{h} frame to {path}");
            }
        }
        return;
    }

    #[cfg(feature = "window")]
    window::run(c, o.keys, per_ms, radio, o.mute, o.sd.or_else(|| std::env::var("PALM_SD").ok()));
    #[cfg(not(feature = "window"))]
    eprintln!("palm-emu: built without the window; use --headless");
}

// sound in the window: AudioToolbox on the Mac, cpal (ALSA, WASAPI) elsewhere
#[cfg(all(feature = "window", target_os = "macos"))]
#[path = "../host/mac_audio.rs"]
mod audio;
#[cfg(all(feature = "window", not(target_os = "macos")))]
#[path = "../host/cpal_audio.rs"]
mod audio;
#[cfg(feature = "window")]
#[path = "../host/keystrip.rs"]
mod keystrip;

#[cfg(feature = "window")]
mod window {
    use super::*;
    use std::time::Duration;
    use minifb::{Key as MK, MouseButton, MouseMode, Window, WindowOptions};

    fn map(k: MK) -> Option<Key> {
        Some(match k {
            MK::Escape => Key::Power,
            MK::F1 => Key::Phone,
            MK::F2 => Key::Calendar,
            MK::F3 => Key::Mail,
            MK::F4 => Key::Home,
            MK::F5 => Key::Call,
            MK::F6 => Key::SideActivate,
            MK::F7 => Key::HotSync,
            MK::PageUp => Key::SideUp,
            MK::PageDown => Key::SideDown,
            MK::Left => Key::Left,
            MK::Right => Key::Right,
            MK::Up => Key::Up,
            MK::Down => Key::Down,
            MK::Backslash => Key::Center,
            MK::LeftAlt => Key::Option,
            MK::RightAlt => Key::Alt,
            MK::LeftCtrl => Key::Menu,
            MK::LeftShift | MK::RightShift => Key::Shift,
            MK::Space => Key::Space,
            MK::Enter => Key::Enter,
            MK::Backspace => Key::Backspace,
            MK::Period => Key::Char('.'),
            MK::Key0 => Key::Char('0'),
            MK::A => Key::Char('a'),
            MK::B => Key::Char('b'),
            MK::C => Key::Char('c'),
            MK::D => Key::Char('d'),
            MK::E => Key::Char('e'),
            MK::F => Key::Char('f'),
            MK::G => Key::Char('g'),
            MK::H => Key::Char('h'),
            MK::I => Key::Char('i'),
            MK::J => Key::Char('j'),
            MK::K => Key::Char('k'),
            MK::L => Key::Char('l'),
            MK::M => Key::Char('m'),
            MK::N => Key::Char('n'),
            MK::O => Key::Char('o'),
            MK::P => Key::Char('p'),
            MK::Q => Key::Char('q'),
            MK::R => Key::Char('r'),
            MK::S => Key::Char('s'),
            MK::T => Key::Char('t'),
            MK::U => Key::Char('u'),
            MK::V => Key::Char('v'),
            MK::W => Key::Char('w'),
            MK::X => Key::Char('x'),
            MK::Y => Key::Char('y'),
            MK::Z => Key::Char('z'),
            _ => return None,
        })
    }

    /// F8 or the strip's SD button: the card out, or (with --sd) back in
    fn f8_toggle(c: &mut Palm, sd: Option<&str>) {
        if c.sd_inserted() {
            c.eject_sd();
            eprintln!("SD card out");
        } else if let Some(p) = sd {
            if let Err(e) = c.insert_sd(p) {
                eprintln!("palm-emu: SD card {p}: {e}");
            }
        } else {
            eprintln!("palm-emu: no SD card image (--sd FILE)");
        }
    }

    pub fn run(mut c: Palm, mut keys: Vec<TestKey>, per_ms: u64, mut radio: Option<RadioCtl>, mute: bool, sd: Option<String>) {
        let mut speaker = if mute { None } else { audio::Speaker::open() };
        if !mute && speaker.is_none() {
            eprintln!("palm-emu: no sound output");
        }
        let (mut rs, mut pcm) = (Resampler::new(), Vec::new());
        let (mut f8, mut f12) = (false, false);
        let (w, h) = (palm_emu::board::WIDTH as usize, palm_emu::board::HEIGHT as usize);
        let title = if c.model == Model::Centro { "Palm Centro" } else { "Palm Treo 755p" };
        // the window: the screen, and under it the function-key strip unless hidden (F12;
        // PALM_NO_STRIP=1 starts without it)
        let mut strip = std::env::var_os("PALM_NO_STRIP").is_none();
        let open = |strip: bool| {
            let total = h + if strip { keystrip::HEIGHT } else { 0 };
            Window::new(title, w, total, WindowOptions { scale: minifb::Scale::X2, ..Default::default() }).unwrap_or_else(|e| {
                eprintln!("palm-emu: window: {e}");
                std::process::exit(1);
            })
        };
        let mut win = open(strip);
        let buttons = keystrip::keys();
        // the strip's button the mouse holds down, if any
        let mut clicked: Option<usize> = None;
        let mut buf = vec![0u32; w * (h + keystrip::HEIGHT)];
        let mut held: Vec<MK> = Vec::new();
        let start = Instant::now();
        let mut guest_ms: u64 = 0;
        let mut pen = false;
        while win.is_open() {
            // input
            let now_down = win.get_keys();
            for k in now_down.iter().filter(|k| !held.contains(k)) {
                if let Some(ck) = map(*k) {
                    c.key(ck, true);
                }
            }
            for k in held.iter().filter(|k| !now_down.contains(k)) {
                if let Some(ck) = map(*k) {
                    c.key(ck, false);
                }
            }
            // F8 takes the SD card out or puts it back
            let f8_now = win.is_key_down(MK::F8);
            if f8_now && !f8 {
                f8_toggle(&mut c, sd.as_deref());
            }
            f8 = f8_now;
            // F12 hides and shows the function-key strip (the window reopened at its new height)
            let f12_now = win.is_key_down(MK::F12);
            let toggle = f12_now && !f12;
            f12 = f12_now;
            held = now_down;
            let down = win.get_mouse_down(MouseButton::Left);
            let at = win.get_mouse_pos(MouseMode::Discard).map(|(x, y)| (x as usize, y as usize));
            // a click on the strip presses its button for as long as it's held
            let on_strip = |(x, y): (usize, usize)| (strip && y >= h).then(|| keystrip::hit(x, y - h)).flatten();
            let hover = at.and_then(on_strip);
            if down && !pen && clicked.is_none() {
                if let Some(i) = hover {
                    clicked = Some(i);
                    c.key(buttons[i].key, true);
                }
            }
            if let (Some(i), false) = (clicked, down) {
                c.key(buttons[i].key, false);
                clicked = None;
            }
            if clicked.is_none() {
                match at {
                    Some((x, y)) if down && y < h => {
                        c.touch(Some((x as u32, y as u32)));
                        pen = true;
                    }
                    _ if pen && !down => {
                        c.touch(None);
                        pen = false;
                    }
                    _ => {}
                }
            }
            if toggle {
                strip = !strip;
                win = open(strip);
            }
            // run the guest up to real time
            let target = start.elapsed().as_millis() as u64;
            let mut n = 0;
            while guest_ms < target && n < 50 {
                apply_test_keys(&mut c, &mut keys, guest_ms);
                if let Some(r) = radio.as_mut() {
                    let _ = r.service(&mut c);
                }
                if let RunStop::Unmapped(pa, wr) = c.run_ms(per_ms) {
                    eprintln!("stopped: {} at unmapped 0x{pa:08x}", if wr { "write" } else { "read" });
                }
                guest_ms += 1;
                n += 1;
            }
            pcm.clear();
            drain_audio(&mut c, &mut rs, &mut pcm);
            if let Some(sp) = speaker.as_mut() {
                sp.push(&pcm);
            }
            if guest_ms < target {
                guest_ms = target; // can't keep up: let guest time slip rather than spiral
            }
            // draw
            let (px, fw, fh) = c.frame();
            if fw as usize == w && fh as usize == h {
                for (d, &p) in buf.iter_mut().zip(px) {
                    let (r, g, b) = ((p as u32 >> 11) & 31, (p as u32 >> 5) & 63, p as u32 & 31);
                    *d = ((r << 3 | r >> 2) << 16) | ((g << 2 | g >> 4) << 8) | (b << 3 | b >> 2);
                }
            }
            let total = h + if strip { keystrip::HEIGHT } else { 0 };
            if strip {
                // a button lights while its key or a click holds it
                let lit: Vec<bool> = buttons.iter().enumerate().map(|(i, b)| clicked == Some(i) || held.iter().any(|m| map(*m) == Some(b.key))).collect();
                keystrip::draw(&mut buf, w, h, &lit, hover);
            }
            let _ = win.update_with_buffer(&buf[..w * total], w, total);
            if guest_ms % 5000 < 20 {
                if let Some(n) = c.machine.soc.nand.as_mut() {
                    n.save();
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(n) = c.machine.soc.nand.as_mut() {
            n.save();
        }
        if let Some(d) = c.machine.soc.doch.as_mut() {
            d.save();
        }
    }
}
