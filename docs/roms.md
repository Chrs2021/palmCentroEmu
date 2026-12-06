# Getting a ROM

palm-emu comes with no ROM, and none will be provided. You need your own device's software, read
from your own device or from the updater for your own device. Please don't ask for or share
ROMs in this project's issues.

palm-emu runs a **Palm OS 5 ROM card**: one file, little-endian, starting with a branch and the
magic `0xFEEDBEEF` "PalmCard", linked to run at 0x20000000. Two tools in `tools/` make one;
neither sends anything anywhere, and their output belongs under `build/` (ignored by git).

## Treo 755p, from Palm's updater

Palm's ROM updater for the Treo 755p is a set of Palm OS databases (`torino-ipl-*`,
`torino-spl`, `torino-bl`, `torino-rom.zip.a` to `.h` with their `.md5` databases, and the
updater apps). Put them in one folder and run

    python3 tools/palm-updater.py UPDATER_DIR build/rom

It joins the split OS image, checks every part against its `.md5` database, and writes the boot
stages, the ROM card (`TorinoMR-*.rom`) and a NOR flash image (`nor.img`). Then

    PALM_BOOT=os PALM_NAND=build/rom/nand.img palm-emu build/rom/nor.img --model 755p

(`PALM_NAND` is the 755p's storage, kept between runs; a new file starts blank.)

## Centro, from its ROM's databases

The Centro's ROM is about 490 Palm OS databases (the DAL, Boot, the system, the apps). A HotSync
backup does not include them, as it copies only what is in RAM; you need them as `.prc` and
`.pdb` files in one folder, copied from your own Centro. `tools/palmcard.py` lays them out as a
ROM card, taking the card's header fields from a card of the same family, the 755p's above:

    python3 tools/palmcard.py build build/rom/TorinoMR-Release-SPCS-Dev-enUS.rom CENTRO_DIR \
        build/rom/centro.rom --leave 'Getting Started.mp3' --leave 'Original.mp3' --leave 'AW Sudoku'
    PALM_DOCH=build/centro-flash.img palm-emu build/rom/centro.rom --lenient

The `--leave` options drop 1.9 MB of demo content so the card fits in the 32 MB the DAL maps;
other ROM versions may need other databases left out (`palmcard.py info` lists a card's
contents). The same tool checks itself: splitting the 755p's card (`palmcard.py split`) and
building it back gives the same bytes.
