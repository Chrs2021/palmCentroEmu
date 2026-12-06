// Palm Centro (685, GSM) for uARM: an Intel PXA270 with 64 MB of SDRAM, a 320x320 16-bit TFT, the
// Treo-style keyboard on the PXA27x keypad controller, and a Wolfson WM9712L on AC97 for touch,
// battery and sound.
//
// The pin facts come from Linux's board file for the Treo 680 and Centro 685
// (arch/arm/mach-pxa/palmtreo.c, palmtreo.h, by Tomas Cech, hackndev). What that file does not
// say is marked "unknown" below; each is meant to be settled from the guest itself once it runs
// (from the GPIO directions and edges its DAL programs).
//
// Not here yet: the flash. The Treo 680 boots from an M-Systems DiskOnChip G4 at chip select 0;
// whether the Centro does too is open (palmtreo.c: "REVISIT: does the centro have this device
// also?"). Until that is known, whatever -r names is mapped at 0 as plain ROM, which is enough
// for the smoke test in test/ and not enough for Palm OS.

#include "ac97dev_WM9712L.h"
#include "pxa270_KPC.h"
#include "SDL2/SDL.h"
#include "device.h"
#include "util.h"
#include "RAM.h"
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>

// GPIOs (palmtreo.h)
#define GPIO_POWER_DETECT	0		// external power, in
#define GPIO_USB_DETECT		1		// in
#define GPIO_BT_HOST_WAKE	11		// in
#define GPIO_GSM_HOST_WAKE	14		// in
#define GPIO_SILENT_SWITCH	15		// in, polarity unknown
#define GPIO_SD_DETECT_N	113		// in, low = card present
#define GPIO_EP_DETECT_N	116		// in, low = headset present

// The WM9712L's pen-down line: unknown on the Centro (Linux polls the codec instead).
#define GPIO_PEN_DOWN		(-1)

struct Device {
	struct WM9712L *wm9712L;
	struct PxaKpc *kpc;
};

// Host keys to the Centro's matrix: row = KP_MKIN, col = KP_MKOUT, as in palmtreo.c's
// centro_matrix_keys. Host keys are SDL keycodes; a phone's front end maps its own.
static const struct {
	uint32_t key;
	uint8_t row, col;
} mKeys[] = {
	{ SDLK_F4,		0, 0 },		// Home
	{ SDLK_LEFT,		0, 1 },
	{ SDLK_LALT,		0, 2 },		// Option (Linux: KEY_LEFTCTRL, "Alternate")
	{ SDLK_l,		0, 3 },
	{ SDLK_a,		0, 4 },
	{ SDLK_q,		0, 5 },
	{ SDLK_p,		0, 6 },
	{ SDLK_LCTRL,		1, 0 },		// Menu
	{ SDLK_RIGHT,		1, 1 },
	{ SDLK_LSHIFT,		1, 2 },
	{ SDLK_RSHIFT,		1, 2 },
	{ SDLK_z,		1, 3 },
	{ SDLK_s,		1, 4 },
	{ SDLK_w,		1, 5 },
	{ SDLK_F1,		2, 0 },		// Phone
	{ SDLK_UP,		2, 1 },
	{ SDLK_0,		2, 2 },
	{ SDLK_x,		2, 3 },
	{ SDLK_d,		2, 4 },
	{ SDLK_e,		2, 5 },
	{ SDLK_F2,		3, 0 },		// Calendar
	{ SDLK_DOWN,		3, 1 },
	{ SDLK_SPACE,		3, 2 },
	{ SDLK_c,		3, 3 },
	{ SDLK_f,		3, 4 },
	{ SDLK_r,		3, 5 },
	{ SDLK_F3,		4, 0 },		// Mail
	{ SDLK_BACKSLASH,	4, 1 },		// centre of the five-way (Linux: KEY_KPENTER)
	{ SDLK_KP_ENTER,	4, 1 },
	{ SDLK_RALT,		4, 2 },		// Alt
	{ SDLK_v,		4, 3 },
	{ SDLK_g,		4, 4 },
	{ SDLK_t,		4, 5 },
	{ SDLK_ESCAPE,		5, 0 },		// Red / Off / Power
	{ SDLK_PAGEUP,		5, 1 },		// side up
	{ SDLK_PERIOD,		5, 2 },
	{ SDLK_b,		5, 3 },
	{ SDLK_h,		5, 4 },
	{ SDLK_y,		5, 5 },
	{ SDLK_F6,		6, 0 },		// side activate
	{ SDLK_PAGEDOWN,	6, 1 },		// side down
	{ SDLK_RETURN,		6, 2 },
	{ SDLK_n,		6, 3 },
	{ SDLK_j,		6, 4 },
	{ SDLK_u,		6, 5 },
	{ SDLK_F5,		7, 0 },		// Green / Call
	{ SDLK_o,		7, 1 },
	{ SDLK_BACKSPACE,	7, 2 },
	{ SDLK_m,		7, 3 },
	{ SDLK_k,		7, 4 },
	{ SDLK_i,		7, 5 },
};

#define KEY_HOTSYNC		SDLK_F7	// KP_DKIN<0> on GPIO93

static void prvTestKeysInit(void);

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
	return 2;	// PXA27x
}

struct Device* deviceSetup(struct SocPeriphs *sp, struct Keypad *kp, struct VSD *vsd, FILE* nandFile)
{
	struct Device *dev;

	(void)kp;
	(void)nandFile;

	dev = (struct Device*)calloc(1, sizeof(*dev));
	if (!dev)
		ERR("cannot alloc device");

	dev->kpc = (struct PxaKpc*)sp->kpc;

	dev->wm9712L = wm9712LInit(sp->ac97, sp->gpio, GPIO_PEN_DOWN);
	if (!dev->wm9712L)
		ERR("Cannot init WM9712L");
	wm9712LsetAuxVoltage(dev->wm9712L, WM9712LauxPinBmon, 4100 / 3);	// a charged battery

	socGpioSetState(sp->gpio, GPIO_POWER_DETECT, false);
	socGpioSetState(sp->gpio, GPIO_USB_DETECT, false);
	socGpioSetState(sp->gpio, GPIO_BT_HOST_WAKE, false);
	socGpioSetState(sp->gpio, GPIO_GSM_HOST_WAKE, false);
	socGpioSetState(sp->gpio, GPIO_SD_DETECT_N, !vsd);
	socGpioSetState(sp->gpio, GPIO_EP_DETECT_N, true);

	prvTestKeysInit();
	return dev;
}

// CENTRO_TEST_KEYS="key:down_ms:up_ms,...": press host keys (SDL keycodes, e.g. 0x61 for A,
// 0x40000040 for F7) at fixed times after start, for headless tests where the host can't type.
static struct TestKey {
	uint32_t key, downMs, upMs;
	uint8_t state;		// 0 waiting, 1 down, 2 done
} mTestKeys[16];
static unsigned mNumTestKeys;
static uint64_t mStartMs;

static uint64_t prvNowMs(void)
{
	struct timeval tv;

	gettimeofday(&tv, NULL);
	return (uint64_t)tv.tv_sec * 1000 + tv.tv_usec / 1000;
}

static void prvTestKeysInit(void)
{
	const char *s = getenv("CENTRO_TEST_KEYS");
	char *end;

	mStartMs = prvNowMs();
	while (s && *s && mNumTestKeys < sizeof(mTestKeys) / sizeof(*mTestKeys)) {
		struct TestKey *t = &mTestKeys[mNumTestKeys++];

		t->key = strtoul(s, &end, 0);
		t->downMs = (*end == ':') ? strtoul(end + 1, &end, 0) : 0;
		t->upMs = (*end == ':') ? strtoul(end + 1, &end, 0) : t->downMs + 100;
		s = (*end == ',') ? end + 1 : NULL;
	}
}

static void prvTestKeysRun(struct Device *dev)
{
	uint64_t ms = prvNowMs() - mStartMs;
	unsigned i;

	for (i = 0; i < mNumTestKeys; i++) {
		struct TestKey *t = &mTestKeys[i];

		if (t->state == 0 && ms >= t->downMs) {
			deviceKey(dev, t->key, true);
			t->state = 1;
		}
		if (t->state == 1 && ms >= t->upMs) {
			deviceKey(dev, t->key, false);
			t->state = 2;
		}
	}
}

void devicePeriodic(struct Device *dev, uint32_t cycles)
{
	if (!(cycles & 0x000007FFUL))
		wm9712Lperiodic(dev->wm9712L);
	if (mNumTestKeys && !(cycles & 0x0003FFFFUL))
		prvTestKeysRun(dev);
}

void deviceTouch(struct Device *dev, int x, int y)
{
	// raw codec values; Palm OS calibrates the digitizer itself
	wm9712LsetPen(dev->wm9712L, (x >= 0) ? 320 + 11 * x : -1, (y >= 0) ? 3800 - 11 * y : y, 1000);
}

void deviceKey(struct Device *dev, uint32_t key, bool down)
{
	static int trace = -1;
	unsigned i;

	if (trace < 0)
		trace = !!getenv("CENTRO_TRACE_KEYS");
	if (trace)
		fprintf(stderr, "key 0x%x %s\n", (unsigned)key, down ? "down" : "up");
	if (key == KEY_HOTSYNC) {
		pxaKpcDirectKeyChange(dev->kpc, 0, down);
		return;
	}
	for (i = 0; i < sizeof(mKeys) / sizeof(*mKeys); i++) {
		if (mKeys[i].key == key)
			pxaKpcMatrixKeyChange(dev->kpc, mKeys[i].row, mKeys[i].col, down);
	}
}
