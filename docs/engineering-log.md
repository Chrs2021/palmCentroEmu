# palm-emu: the engineering log

The dated work log behind palm-emu, kept as it was written; [README.md](../README.md) and
[usage.md](usage.md) are the starting points.

A Palm Centro (GSM; Palm OS 5.4.9 Garnet, Intel PXA270, 320x320, QWERTY keyboard) emulated well
enough to run its own ROM and make calls and texts: first on a Mac, then as a library inside a
Linux phone's front end. The ROMs are the user's own: never committed, published or uploaded.

The target is the Centro again (2026-12-01, the user's call), now that its ROM is in hand. The
Treo 755p, the target before, already boots to its Launcher here and is kept as a second model
(`--model 755p`): its sibling board explains much of the Centro's, and it stays working.

**Technical reference** (organized; the sections below are the dated work log):
[docs/radio.md](radio.md) (the radio's HCI protocol: framing, every message, calls, SMS,
data session and dormancy), [docs/usb-and-data.md](usb-and-data.md) (USB host, the
radio's data port, PPP, the gateway, the network service), [docs/debugging.md](debugging.md)
(running, driving a live instance, logs, the guest's own log hooks, finding things in the ROM).

State on 2026-12-01 (the 755p's progress first, then the Centro's, under
[The Centro GSM ROM](#the-centro-gsm-rom)):

* **Our own emulator, in Rust** (`emu/`, crate `palm-emu`): a port of the PXA27x parts of
  uARM, about 6,800 lines. Its CPU matches uARM's C original instruction for instruction on
  random programs (below). It builds and runs on the Mac and on arm64 Linux.
* **A cellular modem** in the machine, with a host-side line protocol
  ([radio.md](radio.md)). Tested end to end with a test program of ours.
* **The user's 755p ROM boots to the Launcher** (milestone 1). From a blank NAND it formats its
  storage, runs first-boot Setup (pen calibration, Date & Time, the five-way tutorial) with the
  stylus, opens the Phone app, and the Home key brings up the Launcher, about 140 guest seconds
  in (see [Booting it](#booting-it)). The real boot loader also runs and draws its screen. The
  ROM (`PALM/`, a Sprint updater) is never committed.


## Quick start

palm-emu runs on macOS (Apple silicon and Intel), Linux (x86_64, arm64) and Windows (x86_64).
Download a release archive (GitHub Releases), bring your own Centro ROM, and run

    PALM_DOCH=centro-flash.img palm-emu centro.rom

The screen opens with the Centro's front keys under it, laid out as on the device;
**[docs/usage.md](usage.md)** covers the keys, the options and settings, the control
socket, building from source and releasing. The reference docs: [radio.md](radio.md) (the
cellular radio and its control socket), [usb-and-data.md](usb-and-data.md) (packet data),
[debugging.md](debugging.md) (diagnostics, speed, known issues). The rest of this README
is the engineering log.

## Why our own, and from what

What exists, checked 2026-11-30:

| candidate | what it is | for a 755p |
| --- | --- | --- |
| **uARM** ([uARM-Palm/uARM](https://github.com/uARM-Palm/uARM)) | Dmitry Grinberg's emulator of Palm OS 5 hardware, GPL v3, C, SDL2 | **The source of the port.** Models the PXA25x/26x/27x, the PXA27x keypad controller and the WM9712L codec, and boots real ROMs of 15 devices. No Treo of any kind; its PXA27x devices (TX, Zire 72) are rated C, for touch, SD and Bluetooth. |
| CloudpilotEmu ([site](https://cloudpilot-emu.github.io), [cp-uarm](https://github.com/cloudpilot-emu/cp-uarm)) | POSE for OS 1-4 plus a uARM fork for OS 5 | OS 5 is the Tungsten E2 only. |
| QEMU's PXA machines | `mainstone`, `akita`, `spitz`, `z2`... | Removed in 9.2 ([commit](https://git.cs.tu-dortmund.de/SYS-OSS/FRET-qemu/commit/6e5a2d7714f310ce38c781299e301bbe5dc5c528)); winPhoneEmu builds 11.1.50. They never had AC97 or a DiskOnChip, and never booted Palm OS. |
| Mu ([libretro/Mu](https://github.com/libretro/Mu)) | m515 (68k), Tungsten T3 "experimental" | 68k-first, OS 5 parts from uARM, non-commercial licence. |
| PumpkinOS ([migueletto/PumpkinOS](https://github.com/migueletto/PumpkinOS)) | Palm OS reimplemented (GPL v3), runs 68k apps without a ROM | Not a device emulator: it can't boot a 755p ROM. |
| Palm OS Simulator | PalmSource's x86 Windows builds (650, 680 exist) | x86 Windows, no 755p. |

Nothing emulates a Treo 755p, and nothing public documents its board. No Linux port exists for it
or the 700p. Linux does have a board file for the Treo 680 and Centro 685
(`arch/arm/mach-pxa/palmtreo.c`, `palmtreo.h`, Tomas Cech, hackndev), and the 680 is the 755p's nearest documented relative. An owner of the 755p's
predecessor, the 700p, reports 64 MB of RAM.

So the emulator is ours: uARM's PXA270 ported to Rust (the
library can sit inside a phone's front end, with no second process), plus the boards and the
radio, which uARM never had. It stays GPL v3, as a port of uARM.

## What runs

```sh
cd emu && cargo build --release             # emu/target/release/palm-emu, with a Mac window
cargo build --release --no-default-features # headless, for the phone
cargo test --release --lib                  # the modem's tests
make smoke radio                            # the test ROMs (our own code, no Palm code)
emu/target/release/palm-emu build/smoke.bin
```

`palm-emu ROM [--model 755p|centro] [--headless SECS [--realtime] [--shot F.png]
[--shot-at MS:F.png]...] [--keys SPEC] [--radio-control SOCK] [--log-uarts] [--mips N] [--lenient]
[--stop-unmapped] [--trace N]`. `--keys` takes `key:down_ms:up_ms,...`, where a key is a name
(`home`, `center`, a letter...) or `tap@X.Y`, the stylus at screen pixel X,Y.
`--help` lists the Mac keys: Esc is Power, F1-F5 Phone, Calendar, Mail, Home, Call, `\` the
centre of the five-way, the mouse the stylus.

Bring-up aids, from the environment: `PALM_ABORT_TAIL=N` keeps the last N instructions and
prints them, with the fault address and status, at the first abort or undefined instruction;
`PALM_IO_LOG=0x48000000,...` logs every access to those 64 KB I/O blocks with its PC;
`PALM_RAM_WATCH=lo-hi` logs RAM writes in a physical range; `PALM_DUMP_MMU=1` prints the guest's
page table at the end of a headless run.

### The machine (`emu/src`)

* The CPU lives in the shared crate arm-core (the sibling repository armCore, shared
  with an ARMv6 emulator) and is re-exported as `cpu`, `mmu`, `icache` and `Bus`: XScale ARMv5TE, ARM and
  Thumb, banked modes, exceptions, cp15, the MMU with uARM's TLB, the virtually indexed
  instruction cache.
* `periph/`: interrupt controller (and its cp6 view), GPIO, OS timer, RTC, DMA, LCD,
  AC97 + WM9712L (touch, battery), keypad controller, three UARTs, I2C x2, SSP x3, I2S, the USB
  device controller's registers, memory, clock and power managers (cp14 idle and sleep), PWM,
  IMC, the NAND, and a 1-Wire master with a DS2761 battery gauge (`onewire.rs`). 64 MB SDRAM
  with its mirror, 256 KB SRAM, the ROM at 0. `soc.rs` adds the core's performance monitor
  (cp14: PMNC, CCNT, PMN0-3).
* `board.rs`: the Treo 755p (default) and Centro 685: keyboard matrices, GPIOs at rest, touch,
  and the modem on a UART. The 755p's values are the Treo 680's until its ROM says otherwise
  (marked provisional in the code): its keyboard is the 680's matrix with Power at (0,0) and Home
  at (5,0), the reverse of the Centro's.
* `radio.rs`: the modem (below).
* `soc.rs`: the memory map and the run loop, interleaving peripherals on uARM's instruction
  counts (OS timer every 8 instructions, DMA and UARTs every 256, LCD every 8192). The OS timer
  runs at 3.25 MHz when the guest gets 26 M instructions a second, uARM's rate and the default
  `--mips`.

Where uARM departs from the architecture and Palm OS can't depend on it, the port follows the
architecture: other exceptions than FIQ keep the F bit; MSR to the SPSR honours its field mask;
ADCS and QSUB/QDSUB set V and Q from the real overflow; a codec write reports "command done";
the touch digitiser waits for its result to be read; the RTC follows the host clock (from its local time, in Palm OS's 1904 count) and fires its
alarm when the counter reaches RTAR (uARM fires every second); SSP's transmit DMA request uses
its own line; GPIO's GAFR3_U is writable; UART DMA mode, a ROM write and an unmapped access
are logged instead of hanging. `--stop-unmapped` stops on the first unmapped access, and
`--lenient` reads them as zero. Found by the 755p's ROM: in a manual keypad scan the drive bits
are KPC's MS0-7 (bits 13-20) over every column, and the rows read are the matrix's (uARM read
bit 12 + c, skipped the last column and kept the wrong rows); the digitiser can stream into
slot 6, which the PXA takes as mic in. uARM-compat mode (`PALM_UARM_COMPAT=1`, for the
comparison) keeps uARM's behaviour in all of these.

### How it was checked

* **Against uARM, instruction by instruction.** `tools/build-ctrace.sh` builds uARM's C
  original with a trace of the CPU state before each instruction. `tools/cpu-fuzz.py`
  generates a random ARMv5TE program and runs it in both, comparing every line. Each program
  mixes ARM and Thumb data processing with every shifter form, multiplies, DSP ops, loads and
  stores (misaligned ones that abort included), block transfers, swaps, conditional branches,
  undefined instructions and SWIs. A third of the runs have the MMU and instruction cache on.
  49 seeds, 2,000-8,000 random instructions each plus their setup, about 5.4 M traced
  steps: **all identical.** Left out on purpose, where the port is right and uARM is not:
  ADCS, QSUB/QDSUB and MSR to the SPSR.
* **Screen and keypad:** `test/smoke.S` programs the LCD controller and the keypad by hand.
  Held keys light their matrix cells, the HotSync bar turns red, and released they clear. The
  same picture comes from the C build, from the Rust build headless, and from its Mac window at
  2x. Below, the 755p with Power (0,0) and A (0,4) held:

  ![smoke test, 755p, Power and A held](smoke-755p.png)

* **Speed:** about 70 M instructions a second on the Mac (M-series) running the smoke test, and
  60 M in the arm64 Linux build VM; not yet measured on the phone.

## Cellular

`emu/src/radio.rs` is the modem the guest's phone library talks to, on a UART of the board
(the FFUART by default). Guest side: 3GPP 27.007/27.005 AT commands with the common CDMA
queries. It covers dialling and answering voice calls, hanging up, `+CLCC`, `RING` with caller
ID (`+CLIP`/`+CRC`), registration and signal (`+CREG`, `+CSQ`, `+COPS`, `+CAD`, `+CSS`), SMS
both ways (`+CMGS` in PDU and text mode, `+CMT` delivery), USSD, DTMF (`+VTS`) and mute. Host
side: the lines of the radio control socket a Windows Mobile emulator of ours uses, so a bridge
written for that applies unchanged:

| host line | |
| --- | --- |
| `SET reg= rssi= ber= operator= number= imei= imsi= voice=` | what the guest sees |
| `CALL number=N`, `ANSWER`, `HANGUP` | the far end rings, picks up, hangs up |
| `SMS pdu=HEX` / `SMS sender=N&text=T` | a text arrives |
| `USSD text=T` | the network's answer |
| `GET` | the state |
| `WATCH` | then `EV call id= status= cause= dir= number=`, `EV sms-submit ref= pdu=`, `EV sms-submit-text ref= to= text=`, `EV dtmf digit=`, `EV mute on=`, `EV ussd code=`, `EV unknown cmd=` |

`--radio-control SOCK` serves them on a Unix socket; on the phone the front end calls
`Modem::host_command` and `take_events` directly. Identities default to zeros and are only ever
set by the host.

Tested end to end on the Mac and on arm64 Linux with `test/radio.S`, a guest program of ours
that drives the FFUART as a phone library would. With `--headless 6 --realtime
--radio-control` and a script on the socket, all of this passed:
- the guest's `ATE0`, `AT+CLIP=1;+CSQ` and `ATD5550100;` got their answers;
- the host's `ANSWER` and `HANGUP` reached the guest as a connected call and `NO CARRIER`;
- `CALL number=…` rang the guest with caller ID, and its `ATA` answered;
- `SMS sender=…&text=…` arrived as a `+CMT` PDU;
- every step appeared on the `WATCH` stream.

**What isn't known yet is what the 755p's phone library actually says.** The 680 and Centro,
GSM, reach their radio over the FFUART with power, reset and wake lines (GPIO 40, 87, 57, 14 in
palmtreo.h). The 755p's CDMA radio is a Qualcomm part whose link to the PXA270 nobody documents
publicly. It may be a UART too, or the PXA27x's USB host port, which the emulator does not model
yet. Its protocol may be plain AT, a Palm or Qualcomm mux, or Qualcomm's binary diagnostic
protocol. The first boot of a real ROM settles it: `--log-uarts` prints every byte on every
UART, and every command the modem doesn't know comes out as `EV unknown cmd=`. From there the
modem grows what the phone library uses, on the transport it uses. Data (`ATD#777`-style CDMA
packet calls, PPP) comes after voice and SMS, the way our Windows Mobile emulator's PPP did.

## The ROM

The user's own, in `PALM/` (ignored by git, as are `roms/` and every `*.bin`, `*.img`, `*.rom`,
`*.zip`, `*.pdb`, `*.prc`): Palm's Sprint updater for the Treo 755p,
`DeviceCustomizer/Treo755p.SPNT/`, build 15 of 2007-11-12. It stays on this Mac and the phone. What
it holds, from the database headers only (read 2026-11-30; nothing unpacked or run yet):

| databases | what | size |
| --- | --- | --- |
| `torino-ipl-{evt1,evt3,pvt}` | the initial program loader, one per board revision ("torino" is the 755p) | one 2 KB block each |
| `torino-spl` | the secondary program loader | 256 KB |
| `torino-bl`, `torino-bl2` | the boot loader, two copies | 256 KB each |
| `torino-rom.zip.{a..h}` (+ `.md5`) | the OS image, a zip split across eight databases | 15.5 MB |
| `CDMAFirmwareUpdater`, `defaultPRL` | the CDMA radio's own firmware updater, and its preferred roaming list | 4.7 MB |
| `RomUpdater`, `DeviceUpdateChecker`, `CheckDB` | the Palm OS apps that flash all this | |

Every record is an 8-byte `DBLK` header (and a big-endian length) and a payload of 4 KB (2 KB
for an IPL). `tools/palm-updater.py PALM/DeviceCustomizer/Treo755p.SPNT build/rom` joins them and
checks each against its `.md5` database: all match. The split zip has a 32-byte
`HACKSPLIT:<parts>:<size>` header, and holds one file, `TorinoMR-Release-SPCS-Dev-enUS.rom`
(30.4 MB, 2007-10-29). That file is a Palm OS 5 ROM card: a branch at 0, magic 0xFEEDBEEF,
"PalmCard", the DAL's entry table at 0x91500, linked to run at virtual 0x20000000.

### Booting it

```sh
python3 -I tools/palm-updater.py PALM/DeviceCustomizer/Treo755p.SPNT build/rom   # also writes nor.img
PALM_BOOT=os PALM_NAND=build/rom/nand.img emu/target/release/palm-emu build/rom/nor.img --model 755p
```

**The hardware, as the 755p's own code addresses it** (found 2026-11-30 by running it; tools
under [What runs](#what-runs)):

* **Chip select 0: a 64 MB NOR flash, the code.** IPL at 0 (2 KB), SPL at 0x80000, boot loader
  at 0x100000 (a second copy at 0x140000), the OS card at 0x200000, executed in place: the DAL
  maps its link address 0x20000000 straight to physical 0x00200000. The last 256 KB block
  (0x03FC0000) and 0x40000-0x7FFFF hold per-device data the updater doesn't write. The SPL's
  layout table (magic "TORI") names these offsets. `tools/palm-updater.py` builds `nor.img`
  this way.
* **Chip select 5: a 64 MB small-page NAND, the storage.** Command latch on A24 (0x15000000),
  address latch on A23 (0x14800000), data at 0x14000000-0x147FFFFF. It's an 8-bit chip on D0-D7
  of a 16-bit bus: a byte or halfword access moves one byte, a word access two, in bits 0-7 and
  16-23 (the OS's page copy reads LDM words and unpacks them that way). Ready
  and busy are on GPIO 36. The SPL and OS know three parts (Samsung 0xEC/0x35 and 0xEC/0x36, ST
  0x20/0x36); the emulator is the 0xEC/0x36 (512+16-byte pages, 32 to a block, 4,096 blocks), in
  a file (`PALM_NAND`). The "128 MB" of the specs is this NAND plus the NOR. The DiskOnChip
  code in the IPL is dead on this board: the production IPL is set to copy the SPL from NOR.
* **The board ID** is the IPL's header: "TORI", revision 3, at NOR 0x58. The DAL picks its
  memory map from it; without it, it leaves the crash-log area at virtual 0xE0000000 unmapped.
* **Chip select 2 is Palm's companion ASIC** ("Asic 6" in the DAL's sleep log: GPIOs, UART
  control), 16-bit registers at 0x08000020-0x080000D0, kept as plain registers except for its
  **1-Wire master at 0x080000B0**: DS1WM-style command, data, interrupt, interrupt-enable and
  clock-divisor registers two bytes apart. On its bus is the battery's **DS2761** gauge
  (`HALBatteryDS2761AcDc.c`), which the battery task reads at boot; without an answer it retries
  forever. The model answers as a resting cell (3.9 V, 0 mA, 25 C) with a blank EEPROM.
  Something on chip select 4 (written at 0x10000000) is still plain registers.
* **Touch**: the OS puts the WM9712L in continuous mode with the digitiser in AC97 slot 6 and
  reads samples from the mic-in FIFO (MCDR); GPIO 3 is armed for falling edges, taken as the
  pen-down line, active low. **Keys** come by manual matrix scan with the Treo 680's layout:
  Home at (5,0) works.
* **The boot loader runs with alignment checking off** and relies on ARMv5's rotated unaligned
  loads, which the port now implements (uARM always faults).

**The boot chain.** IPL → SPL → (`boot.conf`, read from a filesystem on the NAND, names an
image and an address, and whether to turn the MMU off) → that image. Without `boot.conf` the SPL
starts the boot loader: a Windows CE-style factory loader shared with the WinMo Treo 700w
("Ventura"). It has a command menu, tokens, a `bootflag`, SD backup and restore, keypad and LED
tests, a radio router and USB download. In the emulator it draws its screen and waits for USB.
The SPL also reads the factory `romtokens` partition; on a blank NAND that lookup reads past its
buffer, so the emulator stops the SPL from running off.

`PALM_BOOT=os` starts the OS card at 0x200000 as the SPL would, with the full NOR image in place;
`PALM_BOOT=bl` starts the boot loader from RAM as the SPL would; neither (the default) runs the
real chain from the reset vector.

**Where the OS gets to** (`PALM_BOOT=os`, blank NAND): it sets up its memory map, shows the
splash, scans every NAND block's spare area, finds the chip blank, and formats it: partition
headers with magics 0xBAADFACE, 0xCAFEDEAF and 0xCAFEBEEF, the same ones the SPL checks. Then the
Palm logo, the serial drivers, the battery, first-boot Setup at about 80 guest seconds, and after
Setup the Phone app ("Phone Off"); Home opens the Launcher. Headless, the whole walk is:

```sh
K='tap@291.292:82000:82200,tap@28.28:85000:85200,tap@160.161:88000:88200,tap@277.304:111000:111200'
for t in 116 120 124 128 132; do K="$K,tap@287.302:${t}000:${t}200"; done
PALM_BOOT=os emu/target/release/palm-emu build/rom/nor.img --model 755p --headless 144 --lenient \
    --keys "$K,home:138000:138300" --shot launcher.png
```

![the 755p's Launcher in palm-emu](launcher.png)

(The screenshots of the ROM's own screens stay local: `.gitignore` keeps them out.)

What it took, in boot order:

1. **The NAND's bus width** (above): with one byte per word read, every erased page read back
   as 0x00FF00FF, so the driver's per-block "is it erased" check failed for all 4,096 blocks,
   the free-block search returned -1 and a table write at index -1 corrupted the heap.
2. **A ROM quirk, patched in memory** (`board.rs`, `TREO755P_QUIRKS`; never the file; checked
   against the original words; `PALM_NO_QUIRKS=1` turns it off). The UART virtual driver
   (`vdrv` x37u, "UartBulverdeIntel") allocates its port object and starts a polling task on
   any call to its entry. The boot's driver catalogue loads every vdrv, asks only for the port
   count and port info, and unloads it, freeing the globals that task holds. A second later the
   task reads its object pointer from the freed block, where the Bluetooth vdrv has left 115200,
   and takes a data abort at 0x1C200. On a phone the freed block holds whatever the heap left
   (0, or a pointer without the 'Uar1' tag) and the task exits quietly. The patch sets the driver
   up only for command 1, the function table a real client asks for before opening a port.
3. **The performance monitor**: the kernel's CPU-load sampler divides CCNT by the event
   counters; reading zeros, it raised SIGFPE thousands of times (printed through uARM-style
   semihosting).
4. **The battery's 1-Wire gauge** (above): the battery task polled forever for a byte.
5. **Touch in slot 6 and the manual keypad scan** (above), for Setup and the Home key.

The first-boot NAND image is saved with `PALM_NAND=file`, so calibration and Setup are done once.
From a NAND past Setup (`build/rom/nand-setup.img`, made by the run above with `PALM_NAND` set),
a boot takes about 40 guest seconds to the Phone app. In the Mac window, on a copy of that NAND:

```sh
cp build/rom/nand-setup.img build/rom/nand-window.img
PALM_BOOT=os PALM_NAND=build/rom/nand-window.img emu/target/release/palm-emu build/rom/nor.img --model 755p \
    --lenient --mips 52
```

(`--mips 52` runs guest time at twice uARM's pace; the Mac keeps up. fn+F4 is Home.)

**Apps** (2026-12-01, headless, each from that NAND: Done, Home, tap the icon): every one tried
opens and draws. Calc computes (7 + 8 = 15); typing on the keyboard filters Contacts; Bejeweled
deals a board; Calendar's New opens Set Time; the Menu key opens the Launcher's App menu; the
Launcher pages through all its icons. Also opened: My Treo, Card Info, Documents To Go (licence),
Memos, Messaging, On Demand, Preferences, Sounds, Pictures & Videos, HotSync, Google Maps
(terms), Tasks, Voice Memo, World Clock. Web, IM and Sprint Store ask to turn the phone on.
Camera says there is no camera, and Card Info finds no card: the camera interface and the SD
controller are not modelled.

**The clock**: the DAL reads RCNR as Palm OS seconds (since 1904-01-01, local time) and resets
a counter it finds too small to 1 January 2006 (it writes 0xBFDCCC00). The RTC now starts at the
host's local time in that count (`PALM_TZ_OFFSET=secs` overrides the host's offset from UTC), so
the Treo shows the Mac's date and time, and the boot no longer stops at Date & Time.

Bring-up switches added on the way: `PALM_BREAK=pc[,n[,cycle]]` prints the CPU state each time
a PC is reached (from that cycle on), and `PALM_PEEK=r9-8,r12+6d0*4,...` adds guest words read
at that moment; `PALM_SWI_TAIL=1` dumps `PALM_ABORT_TAIL`'s history at the first semihosting
write (how a guest's C library reports a signal); `PALM_DUMP_GPIO=1` lists the pins the guest
set up (edge-armed inputs are its interrupt lines); `PALM_TIMER_DIV=128` ticks the OS timer
once per 128 instructions, as for a 416 MHz core (default 8, uARM's); `PALM_ROM_WATCH=lo-hi` logs NOR reads; `PALM_NAND_LOG=1` logs NAND commands, page
reads and programs; `PALM_DUMP_RAM=pa,len` hex-dumps physical memory at the end;
`PALM_SLEEP_TAIL=1` makes `PALM_ABORT_TAIL` also dump at a sleep request.

## The Centro GSM ROM

The user's `Palm CentroGSM.split` holds the Centro GSM's ROM as 490 databases (no boot
stages). `tools/palmcard.py` lays databases out as a Palm OS 5 ROM card: the card and storage
headers, one heap of chunks (data 32-byte aligned, free chunks linked by halfword offsets), the
directory sorted by type and creator. Checked by splitting the 755p's card and building it back:
**byte for byte identical**. The header words that name resources (the reset branch to the DAL's
`boot` code, its `amdd`/`amdi`, Boot's init code, the Palm OS Data blocks) are re-resolved by
database, type and id.

```sh
python3 -I tools/palmcard.py build build/rom/TorinoMR-Release-SPCS-Dev-enUS.rom "Palm CentroGSM.split" \
    build/rom/centro-gsm.rom --leave 'Getting Started.mp3' --leave 'Original.mp3' --leave 'AW Sudoku'
emu/target/release/palm-emu build/rom/centro-gsm.rom --lenient   # the Centro is the default model
```

The three left out (1.9 MB of demo content) bring the card under 32 MB, the most the DAL maps
at 0x20000000; how the real Centro fits all 490 is not known yet.

**What it shows**: the Centro is a 755p-family board. Its DAL wants the board ID "GAND"
(Gandalf) in the IPL header at NOR 0x58, as the 755p's wants "TORI", builds the same memory map
and runs the OS from wherever it was started (the emulator: NOR 0x200000, as on the 755p). It
boots through the DAL into its storage driver and stops there. The storage is an **mDOC H3**
(M-Systems/SanDisk DiskOnChip with an ATA interface), driven by `TFFS` (TrueFFS 7.1, "DOCH"):
an 8 KB window on chip select 0 with the 2 KB IPL, an ATA task file at 0x0800 (register n at
0x0800 + 2n, device control at 0x081C) and configuration registers from 0x1400 (chip ID
0x4833-0x4835 there, its complement at 0x1422). `periph/doch.rs` models that much: TFFS finds
the chip, resets it, and sends a vendor command (0xFC, feature 0: its "identify DiskOnChip
device") and IDENTIFY (0xEC). The H3's vendor command set (partitions, IPL, custom parameters)
is not public; it is being read out of TFFS. `PALM_DOCH_LOG=1` logs every command.

What TFFS shows so far (2026-12-01):

* Data moves through a window at 0x1000-0x13FF, one 512-byte sector at a time, in order.
* Every vendor command goes through one executor that routes it by (command, feature) to a
  data-in, data-out or no-data path; `doch.rs` has that table. 0x82/0x8A/0x8C read,
  0x83/0x84/0x8D write, 0x86/0x88/0x8B take no data; 0xFA (partitions), 0xFB (access
  control), 0xFC (device control) and 0xFD each by feature.
* 0xFC/0x00, "identify DiskOnChip device": TFFS wants halfword 2 = 0, word 0x80 nonzero and
  0x1F2E3D4C at 0x84. 0xFC/0x70 reads the disk user attributes, 0xFC/0x61 sets the data
  transfer mode. A device is mounted as TrueFFS 7.1 when its disk user attributes hold
  "Migration1" at 0x56 (`PALM_DOCH_PREFORMAT=1` supplies that); a blank one is left
  unformatted (TFFS's format, API 0x2D1, is only called from its slot driver's format path).
* With or without that, the boot stops at the same place, about 68 M instructions in: the
  system's colour tables (`aclt` 10001-10008, in Boot) aren't found, because the Boot database
  is not among the open resource databases (only the Latin Locale Module, its overlay and
  DeviceResources are), and a table pointer left at -1 takes a data abort. The 755p opens Boot
  by then. Why the Centro's doesn't is the open question; `PALM_TRACE_AT=pc,n` traces both
  boots from the same instruction to compare.

### The Centro's boot, 2026-12-01 (later)

Treated as its own board (`--model centro`, the default), the Centro gets much further:

* **Storage works.** The mDOC H3 model reports two partitions (`PALM_DOCH_PARTS`, default 2;
  sizes in the 0xFA/0x00 reply at +0x10: 4 MB, then the rest of 128 MB), comes TrueFFS-formatted
  as from the factory ("Migration1" in its disk attributes; `PALM_DOCH_BLANK=1` for a blank one)
  and keeps sectors per partition (partition in the feature register of 0x82/0x83, 28-bit LBA)
  in `PALM_DOCH=file`. On its first boot the Centro lays out its own FAT volume ("PALM 4.0": MBR,
  boot sector, FSInfo, FATs). Before that, a Centro with no volume reached its colour tables with
  no system locale and crashed; that is gone.
* **The 755p's UART-driver fault is in the Centro's ROM too** (same code, literal 4 bytes off);
  `ROM_QUIRKS` now carries both, found by their words wherever the code lies.
* **No ASIC on chip select 2.** The Centro's battery is on a bus bit-banged on **GPIO 23**
  (`HALOneWireSwIo.c`): open drain (pin made an output to pull low, an input to release), timed
  on the OS timer. `SwOneWire` answers it: 1-Wire (reset and presence, Read Net Address 0x33 or
  0x39, the DS2761 as before) and **TI HDQ** (1s of ~21 us, 0s of ~90 us; the gauge answers in
  190 us cells), where the DAL reads a bq27000's VOLT (0x08/0x09), TEMP (0x06/0x07) and AI
  (0x14/0x15). `PALM_1W_LOG=1` logs both.
* **It boots to the Launcher.** With a factory-formatted chip it shows the ACCESS splash about
  30 guest seconds in, the Phone app ("Phone Off", with the host's time) by about 50 s, and the
  Centro Launcher ("My Centro", Quick Tour, Bluetooth, Calc, ...) after Home:

  ```
  PALM_DOCH=build/doch.img emu/target/release/palm-emu build/rom/centro-gsm.rom --lenient
  ```

  The early "sleep" was the DAL shutting down, and five things got it past:
  * **The gauge's family code must be 0x32 (DS2780).** With any other family the DAL sets
    battery state 3 (shutdown), posts key event 0x114 and goes to sleep: that was the PXA sleep
    above. `SwOneWire` now carries a `Ds2761::with_family(0x32)`.
  * **The IPL's resume.** The Centro's DAL does write PSPR, a physical pointer to its save
    block, just before sleeping. On a sleep reset its own reset handler (in the card, not the
    IPL) checks RCSR's sleep bit and PSPR, validates the block (length at +4 up to 0x200, a
    checksum at +0) and resumes. With a bare card the emulator plays the IPL: a wake restarts
    the card entry with RCSR = 4 (`resume_from_pspr`, `card_entry`).
  * **XScale's MMU switch.** The resume code turns the MMU on and keeps fetching the next three
    instructions (the CPWAIT) at their physical addresses; uARM switched after 2 instructions,
    which faulted. `arm-core` now switches after 4 on XScale outside compat (`mmu_switch_cy`;
    the ARMv6 E72 keeps 2; cpu-fuzz unchanged).
  * **The RTC stopwatch.** The DAL's timed idle sleep wakes on stopwatch alarm 1 (SWCR, SWAR1/2
    in hh:mm:ss:hundredths, RTSR bits 0x100-0x1000), which the RTC now counts and which wakes a
    sleeping CPU when PWER bit 31 is set.
  * **The power button is GPIO 0** (the Centro's wake GPIO, PWER bit 0), so the Power key
    sends it and wakes the CPU.

  The HDQ replies now follow the bq27000's timing (first bit 250 us after the command, 210 us
  cells, low 40 us for a 1 and 110 us for a 0); register 0x76 must read 0 (0x5d makes the DAL
  loop). `PALM_HDQ_CHARGE` sets NAC/CACD/CACT. The frame buffer is in internal SRAM
  (0x5C000000-0x5C032000).

### Sound, the SD card and the camera (2026-12-01, later)

* **Sound.** The Centro plays through the WM9712L on AC97: the codec now takes samples from the
  PCM-out FIFO at its DAC rate (register 0x2C with VRA set, else 48 kHz) in guest time, where it
  used to take one every 2048 instructions (about 12.7 kHz at 26 MIPS). The window plays them
  through an AudioToolbox output queue (`emu/src/host/mac_audio.rs`, no crates) at 48 kHz,
  resampled; `--mute` turns that off and `--wav FILE` saves a headless run's sound. The boot
  chime comes out as a clean 660 Hz tone and taps click.
* **SD card.** The PXA27x MMC controller and an SD card, ported from uARM (`periph/mmc.rs`):
  `--sd FILE` (or `PALM_SD`) puts a raw image in the slot, card detect on GPIO 113 (active low),
  F8 in the window takes it out and puts it back. A blank image gets the Centro's "Unrecognized
  Format" question; it then writes its own MBR and FAT16 ("PALM 4.0"). Make one with
  `mkfile -n 64m sd.img`; on the Mac `hdiutil attach -imagekey diskimage-class=CRawDiskImage
  sd.img` mounts it. `PALM_SD_LOG=1` logs the commands.
* **Camera.** The QCI (`periph/qci.rs`) and the Centro's sensor, a Micron MT9M112 on I2C
  0x48: the Camera library (Intel's XLLP driver, "CameraMicron") wants chip version 0x148C or
  later on a GAND board. Frames are the size the QCI is set to, in the sensor's output format,
  from a test card (colour bars, a grey ramp, a moving square) or `PALM_CAMERA=picture.bmp`
  (24/32-bit BMP or binary PPM); `PALM_CAMERA_FPS` (15). The preview shows through the LCD's
  overlay 2 (planar YCbCr 4:2:2), now drawn over the base plane. A still (1280x1024, packed
  YCbCr) is encoded to JPEG and shown for saving: 43K for the test card.
  Fixes on the way:
  * **Opening the Camera reset the system**: it closes the IR port (opened at boot for beam
    receive) and the Serial Manager then unloads the UART driver whose event task still runs
    (data abort through a null globals pointer, then a reset by RTC alarm). A second ROM quirk
    keeps the driver loaded after a close.
  * **RCNR counts guest time** from the host's clock at start, so a sleep with an RTC alarm
    (`RTAR`, which the DAL arms with ALE clear) wakes, headless or not.
  * **DMA**: DRCMR64-74 (0x1100-) mapped onto request lines 0-10 (as in uARM); the camera's
    68-70 now map. Descriptors with WIDTH 0 (the camera's, as in Linux's pxa_camera) read words.
  * **QCI timing**: a frame nobody reads ends on time with its FIFOs overrun (IFO), as the
    driver syncs on an end of frame before starting DMA; IFO is write-1-to-clear.
  * **LCD**: overlay 2 (OVL2C1/2, channels 2-4 with branches), FBR4 and LCSR1.
  * **iWMMXt** in `arm-core` (`src/cpu/wmmx.rs`, off unless the board sets `cpu.wmmx`): the
    JPEG encoder uses it. Arithmetic after uARM's pxa270_WMMX.c, decode after the architecture
    (uARM's register transfers are unreachable and its unpack high/low swapped). Both CPU
    fuzzers unchanged.

### The keypad and the phone (2026-12-01, later)

* **The Centro's keypad** is a 7x8 manual scan whose table sits in the DAL (each cell gives a
  state word and bit: word 1 is the keyboard in Palm's q-to-space order, word 0 the hard keys
  and the 5-way, word 2 Alt, Menu, the side keys). The 755p matrix it borrowed is mostly wrong:
  Power is row 5 column 0 (vchrHardPower); GPIO 0 is only its wake line in sleep. `kp@R.C` in
  `--keys` presses a cell. **Still to do: the rest of the Centro's key map.**
* **The phone turns on** (hold Power): Sprint's "welcome" animation plays and the radio comes
  up on the FFUART, 115200, 32-bit FIFO writes (FCR BUS, now modelled, as is FOR at 0x24).
  The Centro here is Sprint's **CDMA** model (Qualcomm MSM6500), whatever the folder says:
  `TelephonyInterfaceLayer` (PalmCDMARadio, Palm6500*Handler) speaks Palm's "HCI" protocol to
  the radio in async-HDLC frames (CRC-16/X.25, 0x7E flag). Its first frame, repeated while
  unanswered, is `FA 00 00 08 14 00 D2 04` + CRC. It also starts the USB host controller
  (OHCI, 0x4C000000, not modelled) for `UsbRadioSerialBulverde` (the radio's diagnostic and
  data channels). **Next: an MSM6500 that answers HCI**, replacing the AT modem in
  `radio.rs` for this ROM.
* Touch near the top and bottom edges doesn't land (the format dialog's OK, a form's title):
  the raw mapping fits the 755p's calibration, not the Centro's.

### The radio answers, GPS and a live camera (2026-12-01, later still)

* **`emu/src/hci.rs`, the Centro's MSM6500** (the AT modem stays for the 755p; `PALM_RADIO=at`
  puts it back). Frames: async HDLC, `FA 00 00`, a code byte, a 16-bit sub-type, data;
  `PALM_HCI_LOG=1` logs them (never a position). Decoded from TelephonyInterfaceLayer
  (PalmCDMARadio, Palm6500*Handler) so far:

  | host asks | radio answers |
  | --- | --- |
  | `08/0014` test alive (1234) | `22/0001` + the cookie |
  | `02/0000` change operating mode (5 online, 0 off) | SYS event `0F/0000`, mode at byte 4 |
  | `08/0001` misc info | `22/0002`: HCI version 22 at byte 3, the TTY mode at 0x46 (0 full, 1 talk, 2 hear, else off: the Phone app's red "T" title icon is TTY/TDD on), the home operator's name (20 bytes) at 0x60 |
  | `02/0005` phone state | SYS event `0F/000C` (zeros) |
  | `0B/0000` network state | `18/0002`: at power-on no service (searching); `PALM_REG_DELAY` ms later (15 000) unsolicited full service, the signal (MISC `15/0000`: ecio 3, rssi 4-5, bars 8) and Sprint's ERI (MISC `15/0005`: 1X, home or roaming, the name). The TIL reads this one from the data, after code and sub-type: service 4 (2 = full), system mode 7 (2 = CDMA), roam indicator 8 (0/1 home, 2 roaming, 3+ enhanced), HDR service 0x28 (2), HDR roam 0x29, packet data 0x3D (6) |
  | `08/0010` NV item read (item u16) | READ NV ITEM ACK `22/0009`: the item, 128 data bytes (0x2328 = the carrier, see below; 0x2357 = operator name; the rest empty) |
  | `09/0003` set TTY mode (0 full, 1 talk, 2 hear, 3 off) | EN_DISABLE_TTY ACK `23/0001`, status 0 |
  | `08/0002` get network time | `22/0008`: CDMA system time (s since 1980-01-06, u32 at byte 3), leap seconds at 7, local offset (30-min units, bit 5 = west) at 8, DST at 9 |
  | `07/0000` start a location session | PDSM event `14/0000` with the fix (below) |
  | `07/0001` end it | — |

  **Data modes and roaming**: `PALM_DATA=none|1x|evdo` (default `evdo`) and `PALM_ROAM=1`,
  or at any time `SET data=… roam=0|1 bars=0-5 carrier=NAME` (and `GET`) on the
  `--radio-control` socket or in `PALM_RADIO_SCRIPT="ms:line;ms:line"` (guest ms). The phone
  state carries the mode preference "automatic" (byte 8 of the message), so the TIL runs hybrid
  1X/EV-DO. What the Centro shows (it redraws these 20-40 s after a change): EV-DO, the blue
  up/down arrows next to the signal bars; 1X or no data, no data icon (1X adds none while idle;
  after EV-DO the arrows stay until the next redraw); roaming, the title "Roaming", the
  roaming triangle and registration status 5. Not yet: a data session (connect, dormant,
  active; SYS event `0F/000D` with the packet state at byte 0x18 drives those once the phone
  has a data call), which needs the radio's data channel (PPP over the PXA's USB host to the
  radio, `UsbRadioSerialBulverde`, not modelled).

  Registration: the TIL only tells the phone library about changes, and the library starts
  listening after the radio is up, so the radio comes up searching and registers 15 s later,
  as a real one would. The Phone app's title is then the operator name: **`PALM_CARRIER`**
  (default `Sprint`; e.g. `PALM_CARRIER=pOSidian`), which the TIL takes from the misc info and
  NV item 0x2357 (shown at home) and from the ERI event (shown when roaming). Holding Power,
  the title goes "Phone Off" → (Sprint welcome) → "No Service" → the carrier, with signal bars,
  about 45 s after the press. Every 15 s the radio repeats signal and ERI. Still unanswered:
  `08/0000`, `07/0003` (location privacy), `05/0002` (SMS), `03/0003` (data), so the phone
  library waits out their timeouts. Other codes the TIL handles: 0x0D call events, 0x13 SMS,
  0x12 and 0x1D data, 0x1E, 0x23. Logging: `PALM_HCI_LOG=1` (guest ms).
* **GPS** (`emu/src/position.rs`): `PALM_GPS=lat,lon[,alt]` for a fixed position, or
  `PALM_GPS=gpsd[:host:port]` for the host's gpsd (on the Titan Pocket, titan-gnss feeds it).
  The gpsd client connects only while the guest has a location session open, reads TPV
  reports and disconnects at the end; it never turns a receiver on, and positions are never
  logged. The fix goes out as PDSM event `14/0000` in the layout PalmLocationTelephonyHandler
  reads: latitude and longitude at bytes 12 and 16 in IS-801 units (180/2^25, 360/2^26 deg),
  GPS time at 20, uncertainty codes at 0x18-0x1A, altitude at 0x1C, heading and speed at
  0x22/0x24, fix type at 0x26. The units are IS-801's and not yet checked against a Palm app; nor are the offsets (the network state turned out to be read from the data, three bytes in, not from the message start).
* **A live camera**: `PALM_CAMERA=exec:WxH:command` runs a command that writes raw RGB24
  frames of that size to stdout, only while the guest captures (started by its first real
  frame, stopped 3 s after its last). On the Mac, any generator; tested with a Python one, the
  preview shows its moving band. On the Titan Pocket, libcamera through GStreamer (the camera
  is free while the Linux camera app isn't using it):

  ```
  PALM_CAMERA='exec:640x480:gst-launch-1.0 -q libcamerasrc ! video/x-raw,format=YUY2,width=640,height=480 ! videoconvert ! video/x-raw,format=RGB ! fdsink fd=1'
  ```

### Packet data: USB host, PPP and a gateway (2026-12-01, evening)

The Centro's radio carries packet data over USB, not the HCI UART: the PXA270's USB host
(OHCI at 0x4C000000, interrupt 3) talks to the MSM6500 through Palm's own stack (UsbHostHcd,
UsbHostUsbd, UsbHostCdc, UsbRadioSerialBulverde, ports `USR0` data and `USR1` diagnostics).

* **`emu/src/periph/ohci.rs`**: an OHCI 1.0 controller (control, bulk and interrupt lists, the
  done queue, frame counter, a three-port root hub) plus the PXA's UHCSTAT/UHCHR/UHCHIE/UHCHIT.
  General TDs move in one go per frame, not packet by packet; no isochronous TDs. Only an
  operational controller touches memory: suspended, the radio driver frees the reads it had
  queued, and an earlier version that kept servicing them while suspended corrupted the
  guest's heap ("Free list length and free chunk count don't match", then a silent reset).
  **Remote wakeup**: a connect, or the radio having bytes for the phone, on a suspended bus
  raises Resume Detected; Palm's handler ORs USBOPERATIONAL (0x80) into HcControl after the
  resume time, so the state reads 0 meanwhile and the driver brings the bus up itself. Sleep
  mode powers the USB host down (a full reset at the wake); a USB reset leaves the radio's
  call up. `PALM_USB_LOG=1`.
* **`emu/src/radio_usb.rs`**: the radio's USB function, Qualcomm 05C6:3197 (the IDs
  UsbRadioSerialBulverde registers for the GAND board), two vendor interfaces of interrupt IN +
  bulk IN + bulk OUT. The guest enumerates it when the radio powers on (address 2, configuration 1). The data
  interface is a Hayes modem: AT commands, then `ATD…` (Sprint's `#777`) answers `CONNECT` and
  the port carries PPP.
* **`emu/src/ppp.rs`** and **`emu/src/nat.rs`**: PPP's network side (async HDLC, LCP, PAP
  accepted, IPCP: the phone 10.64.0.2, DNS 10.64.0.3, the gateway 10.64.0.1) and a slirp-like
  user-mode gateway: guest TCP becomes host sockets, UDP is relayed (DNS to the host's first
  resolver), ICMP echo to the gateway is answered. No root, tun or routes. `PALM_NET_LOG=1`
  logs hosts and ports, never payloads.
* **The carrier**: NV item 0x2328 is the carrier, not the TTY mode (the TTY "T" is the misc
  info byte 0x46). The TIL maps its value 0/1/2 to Palm carrier IDs 4/2/1 and stores that as
  preference `TIL!` 1; the phone library checks it ("Carrier ID check") before Sprint-only
  services. `PALM_CARRIER_ID` (default 2, Sprint).
* **IOTA reads** (`04/0003`, item u16) answer `1E/0002`: status, the item, 128 bytes, item
  status 5 (not set) at 0x86. readPDP (`03/0002`) answers `1D/0002` with a Mobile IP profile.
* **The data path, end to end** (verified 2026-12-01: Blazer loaded http://example.com/):
  NetLib's PPP runs over the **Virtual Modem** ('FakM'), which hands its bytes to
  **ComChannelProvider** ('HsCP', CDMA.c), which writes them with SrmSend to the radio's USB data
  port `USR0` (UsbRadioSerialBulverde, logical port 0x8201 in the DAL's table). The connection
  script sends `AT$QCMIP=1;$QCMIPP=0;` then `ATDT#777`; the emulated radio answers `OK`,
  `CONNECT`, and PPP negotiates (LCP, IPCP: the phone gets 10.64.0.2). DNS and TCP then leave
  through the gateway. No HCI message is involved in placing the call.
* What it took, besides the models above:
  * **The radio is on the bus only while powered** (`hci.powered()`, operating mode online):
    a real MSM6500 connects its USB after it boots, and the stack ("sending USB Power On")
    expects the connect then.
  * **UHCHR full host reset** (FHR/FSBIR) resets the whole core, root hub included: on resume
    the host driver re-initializes the controller and waits to enumerate the radio again.
  * **A Sprint network service.** The image's service is created at first boot from the
    carrier, so an image first booted with the wrong carrier has a blank one. Fix: hard reset
    (hold Power from boot, answer Up to "Erase all data?") with the carrier right, then in
    Prefs > Network tap Modify and fill in Phone `#777` (any digits work) and a user name.
    The provisioned values would come over the air (IOTA, not modelled). Without them the
    panel says "Incomplete setup (0x121A)"; Blazer just gives up silently.
  * Fresh installs dim after 30 s and drop input while dark (only hard keys wake): set
    Prefs > Power > Auto-off to 3 minutes for interactive tests.
* **The data session on the status bar, and dormancy** (verified 2026-12-01): when the PPP
  call comes up the radio sends call manager ORIG then CONNECT (code `0D`, sub-type the
  event, call ID at byte 7 of the message, call type 2 = packet data at 9) and packet state
  connected (SYS `0F/000D`, state at byte 0x18: 0 null, 1 connected, 2 dormant). The TIL logs
  "Data call traffic channel up" and turns the packet state into the session state the phone
  library reports (1 idle, 2 connected, 0x20 dormant): blue up/down arrows by the signal bars
  while connected, grey while dormant. After `PALM_DORMANT_S` (default 15, 0 never) seconds
  without IP the session goes dormant (the traffic channel is released, PPP stays up); IP
  brings it back (seen: reload in Blazer, grey to blue, TCP to the site). The hang-up sends
  packet null then call END (`0D/0003`, end status at 0xBF). Call manager commands (`01/xxxx`;
  Blazer's error beep sends `01/0000` with a tone, and a bare `01/0000` follows) are answered
  with `1A/xxxx`, which the TIL only logs.
* Not yet: Mobile IP (`$QCMIP` is accepted and ignored); the diag port answers nothing. A
  silent guest reset after Blazer's "Cannot Find Requested Page" alert was seen several times
  while the controller still serviced lists during suspend (the heap corruption above) and
  once more after that fix; it did not recur in a later 30-minute session (two page loads,
  dormancy both ways, the alert, screen off and on), so it may still be there.
* Debug aids: `PALM_LOGFN=addr:reg,...` prints the C string a register points to when the PC
  reaches addr (the TIL logs through 0x214ed350/0x214ed36c, the phone library through
  0x214ccd18/0x214ccd34); headless `--radio-control SOCK` also takes `KEY name [ms]`,
  `TAP x y [ms]`, `SHOT file.png`, `SAVE` (write the flash image now) and `TIME`, to drive
  one booted instance step by step (a Unix socket path must be short: run from its directory).

### SMS and voice calls (2026-12-01, later)

Verified in the emulated phone: an SMS from the host shows in Messaging (sender, date,
text) and a reply goes out and is marked sent; an incoming call rings with caller ID, is
answered and hung up from the phone; an outgoing call from the dial pad goes Dialing, then
Active when the far end "answers". On the radio control socket (`--radio-control`, also
headless), in the Titan bridge's line format: `SMS sender=N&text=T` (or `pdu=HEX`),
`CALL number=N`, `ANSWER` (the far end of an outgoing call picks up now; otherwise after
`PALM_CALL_ANSWER_MS`, default 3000), `HANGUP [number=N]`, `MWI count=N`; `WATCH` streams
`EV call id= status= ...`, `EV sms-submit-text ...`, `EV dtmf digit=`, `EV conference on=`.
No call audio yet.

Also verified: **hold** (the Phone app's local mute, `09/0002`), **call waiting** (a second
`CALL` during a call; Answer and Swap are CDMA flashes, each confirmed with a SUPS event),
**DTMF** reporting and the **voicemail notification** ("You have 3 new voicemail.", envelope in
the status bar). **Three-way**: Add Call sends an empty flash (hold, dial tone) and one with
the number, each confirmed with SUPS; the phone shows the first party on hold, the third
active and a Conf button, which joins them ("Group Conference"). This needs the misc info's
flash-confirmation byte (0x146) set. A party hanging up while another stays is reported to the
host only: a CDMA network can't tell the phone, whose END ends every call. `SMS pdu=` (a
GSM SMS-DELIVER, as titan-ims's bridge sends) arrives as a normal text. All of these were run
in the guest on 2026-12-01.
The party model is `emu/src/voice.rs`; the details and the mapping to titan-ims are in
[docs/radio.md](radio.md) §5, §8 and §9.

* **Incoming SMS**: WMS event "message read" `12/0002` with a CDMA client message as
  Palm6500SmsTelephonyHandler::handleNewSMS reads it (offsets from the code byte): message
  mode 0x13 and format 0x15 (0 = CDMA), teleservice 0x20 (u32; 4098 text; 4100 WAP and 4101
  enhanced messaging take the same path, 4099 voicemail notification another), sender digit
  mode 0x24 (1 = ASCII), digit count 0x34, digits from 0x35; bearer data from 0x8D8: mask
  (1 message ID, 2 user data, 8 timestamp), type +4 (1 deliver), message ID +8, UDH flag
  +0xC, encoding +0x67B (8 Latin is copied as is; 2/3/9 are unpacked), text +0x685, count
  +0x76A, timestamp +0x76C (BCD). The TIL acknowledges with `05/0001`.
* **Outgoing SMS**: WMS submit `05/0000`, a shorter client message: teleservice 0x03 (4101),
  destination count 0x17 and 4-bit DTMF digits from 0x18; bearer data from 0x70 (type +4 = 2
  submit, encoding +0x67B, text +0x686, count +0x76A). The radio answers WMS_RSP `1F/0000`
  (tag at byte 7) and a submit report `12/0010` with status 0 at byte 0xB (delivered; 6 is no
  ack, 7 an error). Other WMS requests (`05/0001`, `05/0002` start deliveries) get `1F/sub`.
* **Calls**: call manager commands are code `00` with the command as sub-type (0 originate,
  the number in ASCII at 0x75 of the message; 1 answer, call ID at 3; 2 end, count at 3 and
  call ID at 4), answered with CM_CALL_RSP `1A/command`; the radio then sends call events
  `0D/event` (0 ORIG, 5 INCOM, 6 CONNECT, 3 END, 10 CALLER_ID; call ID at byte 7, type at 9 =
  0 voice, the other party's number at 0x0A with its count at 0x5B, presentation at 0x5F).
  Command 3 is a flash (call waiting, three-way); event 4 SUPS confirms it.
  Code `01` is in-band (DTMF and the key and alert tones, `1A` too); `09/0001`
  setAudioProfile must be acknowledged (`23/0000`) or the phone app stops taking input when a
  call comes in.

## Plan

**Milestone 1: boot to the Launcher on the Mac.**

1. ~~Choose; machine with screen and keyboard; smoke test.~~ ~~Port to Rust, checked against
   uARM.~~ ~~Modem and host bridge.~~ Done.
2. ~~Get the ROM, unpack it, identify the flash chip and the boot path.~~ Done (above).
3. ~~Flash models (NOR image, NAND); the real IPL → SPL → boot loader chain runs; the OS shows
   its splash.~~ Done.
4. ~~Past the NAND manager's crash on a blank NAND, to the welcome screen and Launcher; touch.~~
   Done 2026-12-01 (above).
5. ~~Apps from the Launcher; the clock.~~ Done (above). ~~The Centro to its Launcher.~~ Done
   2026-12-01. Next: the Centro's apps and Phone app; then the radio's UART
   and protocol (the phone is "off": `--log-uarts` once the Phone app turns it on); fill in
   what the DAL still waits for (the SD controller, USB host, camera interface and the
   power-management I2C parts are not modelled), and replace the provisional 755p board values
   with the ROM's own. The guest doesn't idle into cp14 sleep on the Launcher yet (the CPU runs
   flat out), which matters on the phone.
6. Not ported from uARM yet: the gdb stub. (WMMX, the SD controller and card: done.)

**Milestone 2: the phone.** The emulator is a Rust library with no SDL, so a phone's front end
links it directly.

1. Measure speed on the Titan Pocket's A73 cores; idle (cp14) should stop the CPU until an
   interrupt, so the phone sleeps when Palm OS does.
2. Sound: the AC97 output is already collected (`Ac97::audio_out`); play it through PipeWire.
3. Cellular: once the 755p's radio protocol is known (above), bridge the modem to the phone's own calls and texts.

## Risks

* **No public documentation of the 755p's board**: keyboard, GPIOs and radio link come from the
  ROM. The flash is now known (NOR for code, a small-page NAND for storage).
* **The radio link**: the boot loader's "RadioRouter" talks of a "RadioUart", so the CDMA radio
  is on a UART (which one, and its protocol, still to find).
* **Touch** on PXA27x with the WM9712L, where uARM's ports stop, works on the 755p (slot 6).
* **Speed on the phone**: an interpreter at 26 M instructions a second (uARM's pacing) needs
  about a third of what the Mac achieves; measured only in the build VM so far.

## Layout

| path | what |
| --- | --- |
| `emu/` | the emulator, Rust (`palm-emu`) |
| `test/smoke.S`, `test/radio.S` | test ROMs, our own code |
| `tools/build-ctrace.sh`, `tools/cpu-fuzz.py` | the comparison against uARM's C original |
| `tools/palm-updater.py` | unpacks a Treo updater into its boot stages and OS image (into `build/rom/`) |
| `src/devicePalmCentro.c`, `Makefile` | the C reference build (uARM + a Centro device) |
| `third_party/uARM` | uARM, unmodified (GPL v3), revision `5b881c0` |
| `docs/` | the technical reference (`radio.md`, `usb-and-data.md`, `debugging.md`); screenshots (those of the ROM's own screens are local only) |
| `roms/` | the user's ROM, never committed |
