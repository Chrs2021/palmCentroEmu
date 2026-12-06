// The Treo 755p board for uARM's C original, mirroring palm-emu's board.rs, so the two can boot
// the same image and be compared (tools/build-ctrace.sh DEVICE=755p): 64 MB of RAM, the 64 MB
// small-page NAND (0xEC/0x36) on chip select 5 with its ready line on GPIO 36, plain registers
// standing in for the unknown devices on chip selects 2 and 4, the WM9712L, and the GPIOs at rest.
// The NAND is an 8-bit chip on D0-D7 of a 16-bit bus: one byte per 16-bit bus cycle, so a word
// access moves two bytes, in bits 0-7 and 16-23 (uARM's DirectNAND only takes byte accesses).

#include "ac97dev_WM9712L.h"
#include "pxa270_KPC.h"
#include "SDL2/SDL.h"
#include "device.h"
#include "util.h"
#include "RAM.h"
#include "nand.h"
#include <stdlib.h>

struct Device {
	struct WM9712L *wm9712L;
	struct PxaKpc *kpc;
	struct NAND *nand;
	struct SocGpio *gpio;
};

static struct Device *mDev;

bool deviceHasGrafArea(void)
{
	return false;
}

enum RomChipType deviceGetRomMemType(void)
{
	return RomWriteError;
}

uint32_t deviceGetRamSize(void)
{
	return 64UL << 20;
}

enum RamTermination deviceGetRamTerminationStyle(void)
{
	return RamTerminationMirror;
}

uint_fast8_t deviceGetSocRev(void)
{
	return 2;
}

static void prvNandReady(void *userData, bool ready)
{
	struct Device *dev = (struct Device*)userData;

	socGpioSetState(dev->gpio, 36, ready);
}

static bool prvNandAccess(void* userData, uint32_t pa, uint_fast8_t size, bool write, void* buf)
{
	struct Device *dev = (struct Device*)userData;
	bool cle = !!(pa & 0x01000000), ale = !!(pa & 0x00800000);
	uint8_t v = 0;

	if (write) {
		v = (size == 1) ? *(uint8_t*)buf : (size == 2) ? (uint8_t)*(uint16_t*)buf : (uint8_t)*(uint32_t*)buf;
		nandWrite(dev->nand, cle, ale, v);
		if (size == 4)
			nandWrite(dev->nand, cle, ale, (uint8_t)(*(uint32_t*)buf >> 16));
	}
	else {
		uint8_t v2 = 0;

		if (!nandRead(dev->nand, cle, ale, &v))
			v = 0xff;
		if (size == 1)
			*(uint8_t*)buf = v;
		else if (size == 2)
			*(uint16_t*)buf = v;
		else {
			if (!nandRead(dev->nand, cle, ale, &v2))
				v2 = 0xff;
			*(uint32_t*)buf = v | ((uint32_t)v2 << 16);
		}
	}
	return true;
}

struct Device* deviceSetup(struct SocPeriphs *sp, struct Keypad *kp, struct VSD *vsd, FILE* nandFile)
{
	static const struct NandSpecs nandSpecs = {
		.bytesPerPage = 528,
		.blocksPerDevice = 4096,
		.pagesPerBlockLg2 = 5,
		.flags = NAND_FLAG_SAMSUNG_ADDRESSED_VIA_AREAS,
		.devIdLen = 4,
		.devId = {0xec, 0x36, 0x00, 0x00},
	};
	struct Device *dev = (struct Device*)calloc(1, sizeof(*dev));

	(void)kp;
	if (!dev)
		ERR("cannot alloc device");
	mDev = dev;
	dev->gpio = sp->gpio;
	dev->kpc = (struct PxaKpc*)sp->kpc;
	dev->wm9712L = wm9712LInit(sp->ac97, sp->gpio, -1);
	wm9712LsetAuxVoltage(dev->wm9712L, WM9712LauxPinBmon, 4100 / 3);

	dev->nand = nandInit(nandFile, &nandSpecs, prvNandReady, dev);
	if (!dev->nand)
		ERR("Cannot init NAND");
	if (!memRegionAdd(sp->mem, 0x14000000, 0x04000000, prvNandAccess, dev))
		ERR("cannot add NAND");

	if (!ramInit(sp->mem, 0x08000000, 0x2000, (uint32_t*)calloc(1, 0x2000)))
		ERR("cannot add CS2 registers");
	if (!ramInit(sp->mem, 0x10000000, 0x1000, (uint32_t*)calloc(1, 0x1000)))
		ERR("cannot add CS4 registers");

	socGpioSetState(sp->gpio, 0, false);
	socGpioSetState(sp->gpio, 1, false);
	socGpioSetState(sp->gpio, 11, false);
	socGpioSetState(sp->gpio, 14, false);
	socGpioSetState(sp->gpio, 113, !vsd);
	socGpioSetState(sp->gpio, 116, true);
	return dev;
}

void devicePeriodic(struct Device *dev, uint32_t cycles)
{
	if (!(cycles & 0x000000FFUL))
		nandPeriodic(dev->nand);
	if (!(cycles & 0x000007FFUL))
		wm9712Lperiodic(dev->wm9712L);
}

void deviceTouch(struct Device *dev, int x, int y)
{
	wm9712LsetPen(dev->wm9712L, (x >= 0) ? 320 + 11 * x : -1, (y >= 0) ? 3800 - 11 * y : y, 1000);
}

void deviceKey(struct Device *dev, uint32_t key, bool down)
{
}
