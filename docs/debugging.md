# Running, driving and debugging the emulated Centro

The working methods behind [radio.md](radio.md) and [usb-and-data.md](usb-and-data.md): how to
run the guest without a window, drive it, watch it, and find out why it did something.

## 1. Running

```
cargo build --release --manifest-path emu/Cargo.toml
emu/target/release/palm-emu build/rom/centro-gsm.rom --lenient --headless 200 \
    --keys 'power:56000:59500' --shot out.png
```

* The ROM image and the flash images (`build/`) are the owner's and are never committed.
  `PALM_DOCH=FILE` picks the DiskOnChip image; **run on a copy**: a headless run writes the
  flash back when it ends (or on `SAVE`). Kept images: `build/doch.img` (the original),
  `build/doch-sprint-data.img` (hard reset with the Sprint carrier, Network service set up,
  auto-off 3 min).
* Speed: about 54 M guest instructions a second on an M-series Mac, so 26 MIPS guest time runs
  about twice real time. A boot to the launcher with the radio on is about 130 s of guest
  time, roughly 70-110 s on the host depending on logging.
* `--keys` and `--shot-at` script a run in guest milliseconds: `key:down:up`, `tap@X.Y:down:up`
  (screen pixels), `MS:FILE.png`.

## 2. Driving one instance live

Scripted runs cost a full boot per experiment. Instead, start one long headless run with a
control socket and drive it:

```
cd SCRATCH && palm-emu ROM --lenient --headless 9000 --radio-control p.sock 2>log &
```

The socket path must fit a Unix socket address (about 100 bytes), so start the emulator from
the directory that holds it. Each line gets one answer line (`OK <guest ms>`):

| command | effect |
| --- | --- |
| `KEY name [hold_ms]` | press a key now (names as for `--keys`; default hold 150 ms) |
| `TAP x y [hold_ms]` | stylus tap at screen pixel x,y |
| `SHOT file.png` | save the current frame |
| `SAVE` | write the flash image now |
| `TIME` | guest milliseconds |
| radio commands | `SET`, `GET`, `SMS`, `CALL`, `ANSWER`, `HANGUP`, `MWI`, `WATCH` ([radio.md](radio.md) §8) |

A three-line Python client is enough (connect a `AF_UNIX` socket, write lines, read one line
each).

Guest UI facts that cost time:

* **Auto-off.** A fresh install turns the display off after 30 s; while dark, only hard keys
  (Home, Phone, Power) act and screenshots show the last frame. Set Prefs > Power > Auto-off
  to 3 minutes. Wake with a short Power or Home press.
* **Keyguard.** After waking, the first key shows "Press Center button to unlock"; send
  Center first.
* **Launcher categories.** Home cycles Main, Multimedia, System, All. Prefs is in System;
  Web and Messaging in Main (second page: tap the scroll arrow at 312,300). Typing letters to
  find an application works only right after an unlock.
* **Touchscreen.** Taps near the edges are lost until the touchscreen is aligned (Prefs >
  Touchscreen, or first-boot setup): targets at 292,293, 25,27, 160,160.
* **Prefs reopens the last panel**, and the panel list keeps its scroll position.
* **The green Call key** does not dial from the dial pad here; tap Dial (60,300). After a few
  seconds idle the dial view closes and that spot is the Voicemail button.

## 3. Logs

| variable | logs |
| --- | --- |
| `PALM_HCI_LOG=1` | every HCI packet both ways (`hci<` from the guest, `hci>` to it) with guest ms, and radio decisions |
| `PALM_USB_LOG=1` | OHCI register writes, root hub changes, setups, every TD, remote wakeups |
| `PALM_NET_LOG=1` | modem AT command names, data call up/down and why, PPP phases, gateway connects |
| `PALM_SLEEP_LOG=1` | each sleep (PWER, RTC alarm, PC) and wake (PSPR) |
| `--log-uarts` | every byte on every UART |
| `PALM_IO_LOG=0x4c000000,...` | accesses to these 64 KB I/O blocks |
| `PALM_CAM_LOG`, `PALM_SD_LOG`, `PALM_1W_LOG`, `PALM_DOCH_LOG`, `PALM_NAND_LOG` | the camera, SD, one-wire gauge, DiskOnChip and NAND models |
| `PALM_DUMP_GPIO`, `PALM_DUMP_MMU`, `PALM_DUMP_RAM=pa,len` | state at the end of a headless run |
| `PALM_BLOCKS=0` | without arm-core's block cache (on by default; off in uARM compat mode and while a debugging hook needs each instruction); `PALM_BLOCK_ENTRIES` sizes it (2048). The summary line prints blocks built, run, and what emptied the cache |
| `PALM_JIT=1` | arm-core's JIT over the blocks (aarch64 hosts: the phone, Apple silicon); `JIT_LINK=0` / `JIT_REGS=0` turn its block linking and register caching off for comparisons. The summary line adds blocks compiled and words translated |
| `PALM_CHAIN=N` | the most instructions one run_block runs before the devices catch up (64, arm-core's CHAIN_MAX); longer is faster with the JIT but delays interrupts (at 256 a first boot slept from 43 s on) |
| `PALM_STATE_EVERY=N` | print a hash of the registers every N cycles (`state CYCLE PC HASH`), for diffing two runs, as the JIT against the interpreter; pin `PALM_RTC_START` for it (the clock otherwise comes from the host) |
| `PALM_PROF=FILE` | with the `sampler` feature (`--features sampler`, Linux on aarch64): the program counter about 250 times a second of CPU time, with the load address, for llvm-nm or addr2line; the phone has no perf |
| `PALM_IDLE_SKIP=0` | run the guest's idle time (CP14 idle) instead of skipping it, the default since 2026-12-01 (below); `PALM_IDLE_MAX` caps a skipped stretch (2.6 M cycles, 0.1 s), `PALM_IDLE_LOG=N` prints what ends idle the first N times |

Positions and payloads are never logged; phone numbers and message text from tests go only to
the local log.

## 4. Reading the guest's own logs: `PALM_LOGFN`

Palm's telephony code is full of logging calls whose output goes nowhere in a release build.
`PALM_LOGFN=addr:reg,...` prints the C string register `reg` points to (and r3) whenever the
PC reaches `addr`:

| addr | reg | prints |
| --- | --- | --- |
| 0x214ed350 | 1 | TIL function entry names (very frequent) |
| 0x214ed36c | 2 | TIL messages ("HCI_CM_CALL_CONNECT_EVT received", ...) |
| 0x214ccd18 | 1 | phone library function names (PhnLibGetDataSessionInfo, pnmNotify_ConnectConf, ...) |
| 0x214ccd34 | 2 | phone library messages ("Carrier ID check - %d", ...) |
| 0x202380ac | 1 | UsbRadioSerialBulverde ("USR0 Open", "Suspended...", "USBVDrvWrite Resume", write errors) |
| 0x214b61a4, 0x214b6150 | 1 | ComChannelProvider |
| 0x20a3deec | 1 | Virtual Modem bytes from the channel (the AT script's echo, then PPP) |

Any address works as a hit marker (point it at a function entry with any register). Example:
`PALM_LOGFN=214ed36c:2,214ccd34:2,202380ac:1`. `addr:rN@K` prints K words at rN instead of a
string: `214ded18:r0@12` dumps the TIL call object its SUPS handler found (word 0 the call
ID, word 1 the state), which is how the three-way fix was found.

## 5. Breakpoints and memory

* `PALM_BREAK=pc[,count[,cycle]]` prints the CPU state when the PC reaches `pc` (`count` times,
  only after instruction `cycle`); `PALM_PEEK=item,...` prints memory at each break: `rN+hex`,
  `rN-hex`, `hex`, with `*count` words, or `s:rN` for a C string.
* `PALM_TRACE_AT=pc,n`, `PALM_TRACE_FROM=a-b`, `PALM_SAMPLE=N` trace instructions;
  `PALM_ABORT_TAIL=N` keeps a flight recorder dumped at aborts; `PALM_RAM_WATCH=lo-hi` (and
  `PALM_RAM_WATCH_VAL`) log RAM writes; `PALM_POKE=pc,va,value` writes once.

### Finding why the guest reset

A Palm OS soft reset on this DAL is a sleep with PSPR 0 and an RTC alarm two seconds out, then
a cold boot (`PALM_SLEEP_LOG` shows `sleep ... pc 200ef054` and `wake ... pspr 00000000`). Break
there and dump the stack: `PALM_BREAK=200ef054,3 PALM_PEEK='r13*160'`, then look for ASCII in
the words. The heap corruption in [usb-and-data.md](usb-and-data.md) §2 was found this way
("Free list length and free chunk count don't match").

## 6. Finding things in the ROM

The method used throughout (scratch scripts, not kept in the repository):

* Split the ROM's databases into files and map each resource back to its ROM address by
  searching for its first bytes; the ARM code resource of a library is its `amdc` resource.
* Disassemble with llvm-objdump (`--triple=armv5te`, or thumbv5te) over a raw slice of the ROM,
  rebasing addresses.
* Find a function by its log string: search the code for `add rX, pc, #imm` that points at
  the string. Palm's TIL and phone library name their functions in these logs, and the TIL's
  radio-data dispatchers compare the code byte (`ldrb r0,[rMsg]; cmp r0,#code`) and switch
  on the 16-bit sub-type, which gives the message map in [radio.md](radio.md).
* Library calls go through stubs (`ldr r12,[r9]; ldr r12,[r12,#lib]; ... add pc,r12,#n`):
  the library is named by the creator string right after the stub block.

ROM module addresses used:

| module | ARM code |
| --- | --- |
| TelephonyInterfaceLayer | 0x214ce120 |
| PhoneInterfaceLibrary | 0x214b6a00 |
| ComChannelProvider | 0x214b0040 |
| VirtualModem | 0x20a3d8a0 |
| UsbRadioSerialBulverde | 0x20234620 |
| UsbHostCdc | 0x20221d80 |
| UsbHostUsbd | 0x2022f4e0 |
| UsbHostHcd | 0x202236e0 |
| UsbHostHub | 0x2022d4a0 |
| UsbHostAoe | 0x2021ebe0 |

## 7. Known issues

* Speed on the Titan Pocket (2026-12-01): the interpreter runs about 11.6 M guest
  instructions a second on one of its 2.1 GHz Cortex-A73s with the block cache (9.9 without,
  9.0 before the debugging hooks left the per-instruction path), against the 26 M the
  Centro's timing assumes, so the guest runs at about 0.45 of real time there. The Mac: 84 M/s
  with the blocks, 49 without. On the phone the time is in decoding and executing (`exec`,
  `data_processing`: about a third), the run loop and Thumb code (which the blocks don't
  cover); measured with the sampler on a 40 s boot.

* Idle (2026-12-01): Palm OS asks the core to idle (CP14) whenever it has nothing to do;
  palm-emu skips that time (256 cycles a step, the timer and devices kept up) until an
  interrupt would wake the core. At rest on the dialer that is 56% of guest time (measured
  between 40 and 55 s of a configured flash). It used to be off as "a short first tap at rest
  is lost"; that was the Centro's own Auto-off: with its idle time real, it turns the display
  off after the Auto-off time and arms Keyguard, and then ignores the touch screen until Power
  (then Center unlocks), as the phone does. With the idle loop run at full speed it never got
  there. A Power press with the display off takes about 3 s to light it, skipped or not (not
  looked into). The LCD controller's disable now blanks the frame (the panel goes dark), so
  that state shows. On the phone (paced, a configured flash, 60-150 s at rest): before, the
  interpreter ran at half real time with a core pinned; with the skip it keeps real time, at
  90% of an A73, and 79% once the LCD drew at most 60 frames a guest second (its frame
  machine runs several hundred: drawing them was 15% of the core). Of the rest, about half is
  the guest's own work (a third of its time at rest is not idle: timers, DMA, the digitiser
  every 20 ms), a fifth the devices' 256-cycle steps and the loop. With the JIT (`PALM_JIT=1`)
  the same rest takes 65% (80% without, measured back to back), and a 120 s run from a fresh
  flash ends in the same state as the interpreter's (12649 register hashes, the flash and a
  screenshot identical).

* A silent reset after Blazer's "Cannot Find Requested Page" alert may remain
  ([usb-and-data.md](usb-and-data.md) §9).
* The new-SMS alert's body is blank (the message itself is fine).
* No call audio; MMS, Mobile IP and the diagnostics port are not modelled.
* `tools/cpu-fuzz.py` without `--mmu` differs from uARM (seed 1 at step 92757 of 112000, a
  Thumb load at 0x800); the same with the committed palm-emu and the arm-core from before the
  block cache, so older than it; not looked into. With `--mmu`, and arm-core's v6-fuzz.py, all
  identical (2026-12-01).
