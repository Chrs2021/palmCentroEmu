# palm-emu: using it

palm-emu runs a Palm Centro (or a Treo 755p) from its ROM on macOS, Linux and Windows: the
phone's screen in a window with the stylus on the mouse, the keyboard as the Centro's, its
front keys under the screen, sound, an SD card, the camera, GPS, and a cellular radio that
calls, texts and browses on a pretend network or, through a bridge, on a real one. It is a
Rust port and extension of uARM's PXA27x machine; the CPU is arm-core (a sibling repository).

No ROM comes with it. You need your own Centro (or 755p) ROM image, read from your own device:
docs/roms.md (roms.md in the archive's docs) explains how.

## Getting it

Each release has an archive per platform:

| Archive | Runs on |
|---|---|
| `palm-emu-VERSION-macos-arm64.tar.gz` | Macs with Apple silicon (macOS 11 and newer) |
| `palm-emu-VERSION-macos-x86_64.tar.gz` | Intel Macs (macOS 10.12 and newer) |
| `palm-emu-VERSION-linux-x86_64.tar.gz` | 64-bit PCs with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later) |
| `palm-emu-VERSION-linux-arm64.tar.gz` | 64-bit ARM Linux, the same glibc |
| `palm-emu-VERSION-windows-x86_64.zip` | Windows 10 and 11, 64-bit |

`SHA256SUMS` in the release lists their checksums. Unpack one anywhere; it holds the program,
this file, the licence and the reference docs.

- **macOS**: the program isn't signed by Apple, so the first start is refused. Clear the
  download flag once: `xattr -d com.apple.quarantine palm-emu` (or allow it in System
  Settings, Privacy & Security).
- **Linux**: the window needs X11 or Wayland (with XWayland) and sound needs ALSA (or PipeWire
  or PulseAudio through their ALSA plug-ins), as every desktop has.
- **Windows**: SmartScreen may ask the first time (More info, Run anyway).

## Running it

    palm-emu ROM --lenient

opens the Centro in a window at twice its 320×320 screen. Its flash (where Palm OS keeps
your data) is kept in a file of its own: set `PALM_DOCH=FILE` (a new file starts empty, and
the first boot sets the phone up, calibration included) and use the same file each time.

    PALM_DOCH=~/centro-flash.img palm-emu centro.rom --lenient   # macOS, Linux
    set PALM_DOCH=%USERPROFILE%\centro-flash.img               # Windows (cmd), then:
    palm-emu.exe centro.rom --lenient

The flash is written every few seconds and when the window closes. With `--model 755p` it runs
a Treo 755p ROM instead.

### Keys

| Computer | Centro |
|---|---|
| letters, Space, `.`, `0`, Return, Backspace | the same keys |
| Shift | Shift |
| Left Alt (Option on a Mac keyboard) | Option (the orange numbers and symbols) |
| Right Alt | Alt (the symbol list) |
| Left Control | Menu |
| arrow keys, `\` | the five-way navigator and its centre |
| Esc | Power/End |
| F1, F2, F3, F4 | Phone, Calendar, Messaging, Home |
| F5 | Send (the green key: dial, answer) |
| F6 | the Side button |
| Page Up, Page Down | volume up, volume down |
| F7 | HotSync |
| F8 | take the SD card out, or put it back (with `--sd`) |
| F12 | hide or show the front keys |

The mouse is the stylus.

### The front keys

Under the screen are the Centro's front keys, laid out as on the device: the tall green Send
key, Phone over Calendar, the five-way navigator with its centre button, Home over Messaging,
the tall red Power/End key, and under them the side's volume keys and Side button and the
keyboard's Menu key. Click one to press it (it stays pressed while the mouse button is down);
a computer key held lights its button; the line at the bottom names the key under the mouse
and the computer key that presses it. F12 hides them (`PALM_NO_STRIP=1` starts without).

### Power, sleep and the lock

As on the phone: after its Auto-off time (Prefs, Power) the Centro turns its screen off, and
with Keyguard on it locks. Press Power (Esc), then Center (`\`) to unlock. While idle the
emulator skips the time the phone would sleep, so it uses little CPU at rest.

## Options

    palm-emu ROM [options]

| Option | |
|---|---|
| `--model centro\|755p` | the device (default centro) |
| `--sd FILE` | an SD card: a raw image file (FAT, as a card would be); also `PALM_SD=FILE` |
| `--mute` | no sound |
| `--headless SECS` | no window: run SECS seconds of guest time and exit (`inf`: until stopped; Ctrl-C or SIGTERM saves the flash first) |
| `--realtime` | headless at the phone's own speed (otherwise as fast as it goes) |
| `--shot FILE.png` | headless: save the last screen |
| `--shot-at MS:FILE.png` | headless: save the screen at guest time MS (repeatable) |
| `--keys SPEC` | press keys at set guest times: `key:down_ms:up_ms,...` (key names below, or `tap@X.Y` for the stylus at screen pixel X,Y) |
| `--radio-control ADDR` | the control socket (below) |
| `--frame-file FILE` | headless: each new frame written to FILE for another program to show |
| `--wav FILE` | headless: save the sound played (48 kHz stereo) |
| `--mips N` | guest instructions per second of real time (default 26 million) |
| `--lenient` | accesses to unmapped addresses read 0 and are otherwise ignored (needed by the Centro ROM) |
| `--log-uarts`, `--trace N`, `--stop-unmapped`, `--every N` | for debugging (docs/debugging.md) |

Key names for `--keys` and the control socket: a letter, `0`, `.`, `home power phone calendar
mail call left right up down center option shift alt menu space enter backspace sideup
sidedown sideactivate hotsync`, or `kp@R.C` for keypad matrix cell R,C.

## Settings (environment)

| Variable | |
|---|---|
| `PALM_DOCH=FILE` | the Centro's flash image (its data) |
| `PALM_SD=FILE` | an SD card image (as `--sd`) |
| `PALM_GPS=lat,lon[,alt]` or `PALM_GPS=gpsd[:HOST:PORT]` | where the phone's GPS says it is: a fixed position, or the host's gpsd |
| `PALM_CAMERA=FILE.bmp\|FILE.ppm` | what the camera sees (a test card otherwise); `PALM_CAMERA_FPS=N` its frame rate (15) |
| `PALM_CARRIER=NAME` | the network's name on the phone (Sprint); `PALM_ROAM=1` roaming |
| `PALM_DATA=evdo\|1x\|none` | the packet data the network offers (evdo) |
| `PALM_CALL_ANSWER_MS=N\|never` | a dialled call is answered after N ms (3000); `never` waits for the control socket's ANSWER |
| `PALM_TZ_OFFSET=SECS` | the phone's offset from UTC (the computer's otherwise); `PALM_RTC_START=SECS` a fixed clock at start (Palm OS seconds, for reproducible runs) |
| `PALM_JIT=1` | the JIT (arm64 hosts: Apple silicon, ARM Linux): faster, the same results |
| `PALM_IDLE_SKIP=0` | run the idle time instead of skipping it |
| `PALM_NO_STRIP=1` | start with the front keys hidden |

docs/debugging.md lists the rest, which are for development.

## The control socket

`--radio-control ADDR` opens a socket other programs talk to, a line at a time:

- `ADDR` a path: a Unix socket (macOS, Linux);
- `tcp:PORT` or `HOST:PORT`: TCP, on 127.0.0.1 unless a host is named (every platform; the only
  form on Windows).

Its lines drive the radio's network side (`SET`, `CALL`, `ANSWER`, `HANGUP`, `SMS`, `MWI`;
`WATCH` streams what the phone does: calls, texts, data), and, headless, the phone itself:
`KEY name [ms]`, `TAP x y [ms]`, `KEYDOWN name`, `KEYUP name`, `TOUCH x y 1|0`,
`SHOT file.png`, `SAVE` (the flash), `TIME`. docs/radio.md is the reference. For example, with
`--radio-control tcp:5000`:

    printf 'CALL number=5551234\n' | nc 127.0.0.1 5000      # an incoming call

## Building it

You need Rust (rustup.rs) and the two repositories side by side:

    git clone git@github.com:Chrs2021/palmCentroEmu.git
    git clone git@github.com:Chrs2021/armCore.git
    cd palmCentroEmu/emu
    cargo build --release          # target/release/palm-emu

- Linux also needs the window's and sound's development files:
  `sudo apt install pkg-config libasound2-dev libx11-dev libxkbcommon-dev libwayland-dev libxcursor-dev`
  (or your distribution's names for them).
- `cargo build --release --no-default-features` builds it without the window and sound
  (headless only, as a phone's front end runs it).
- `cargo test --release` runs the tests (and in armCore, its CPU's).

### Releases

`.github/workflows/release.yml` builds every platform on GitHub's own runners and, given a tag,
puts the archives in a draft release:

    gh workflow run release.yml -f tag=v0.2.0

## Licence

GPL-3.0 (LICENSE), as emu/Cargo.toml declares. The PXA27x machine began as a port of Dmitry
Grinberg's uARM.
