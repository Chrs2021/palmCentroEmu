# palm-emu

An emulator of the **Palm Centro** (Palm OS 5.4.9 Garnet, Intel PXA270, 320×320, QWERTY), with
the **Treo 755p** as a second model, for macOS, Linux and Windows. It runs the phone's own ROM:
the screen in a window with the mouse as the stylus, the keyboard as the Centro's, its front
keys under the screen, sound, an SD card, the camera, GPS, and a cellular radio that places and
takes calls, sends and receives texts and browses the web on a pretend network (or, through a
bridge, on a real one).

No ROM comes with it: bring your own, read from your own device ([docs/roms.md](docs/roms.md)).

## What works

* Both ROMs boot from a blank flash through first-boot Setup (pen calibration, date and time) to
  the Launcher, and keep their data in a flash image between runs.
* The radio: voice calls both ways, hold, call waiting, three-way calls, caller ID, voicemail
  waiting, SMS both ways, and packet data (Blazer loads pages through the host's network).
  The pretend network is driven from a control socket ([docs/radio.md](docs/radio.md)).
* Sound out, the SD card (a FAT image), the camera (an image file or a live feed), GPS (a fixed
  position or the host's gpsd), the keyboard and five-way, sleep and Keyguard.
* A headless mode with screenshots, scripted keys and taps, for testing.

Known gaps and speed figures: [docs/debugging.md](docs/debugging.md).

## Getting it

Download the archive for your platform from [Releases](../../releases), unpack it and run

    PALM_DOCH=centro-flash.img palm-emu centro.rom --lenient

[docs/usage.md](docs/usage.md) covers the keys, the options and settings, the control socket and
building from source. palm-emu needs the sibling repository
[armCore](https://github.com/Chrs2021/armCore) (its CPU) cloned beside this one to build.

## How it's made

A Rust port of the PXA27x parts of Dmitry Grinberg's [uARM](https://github.com/uARM-Palm/uARM),
plus what uARM never had: the Treo and Centro boards (worked out from the ROMs and from Linux's
`palmtreo.c` by Tomas Cech and hackndev), the DiskOnChip and NAND flash, USB host, the camera
interface, and the radio, whose protocol was decoded from the phone's own code
([docs/radio.md](docs/radio.md)). Its CPU matches uARM's C original instruction for instruction
on random programs. [docs/engineering-log.md](docs/engineering-log.md) is the dated work log.

## Licence

GPL-3.0 ([LICENSE](LICENSE)), as a port of uARM (GPL v3). Palm, Centro and Treo are trademarks of
their owners; this project is not affiliated with them.
