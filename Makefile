# The C reference: uARM (third_party/uARM, unmodified) with the Centro device in src/, which the
# Rust emulator in emu/ is compared against (tools/build-ctrace.sh, tools/cpu-fuzz.py).
#   make            build/centro-emu (the C reference)
#   make smoke      build/smoke.bin, the screen and keypad test ROM (no Palm code in it)
#   make radio      build/radio.bin, the radio test ROM (no Palm code in it)

UARM	= third_party/uARM
B	= build
CC	= clang
SDL_CFLAGS := $(shell sdl2-config --cflags | sed 's\#/SDL2\#\#g')
SDL_LIBS   := $(shell sdl2-config --libs)

CFLAGS	= -O2 -g -std=gnu11 -Wall -Wno-unused-function -Wno-unused-parameter -Wno-unused-variable \
	  -Wno-constant-conversion -D_FILE_OFFSET_BITS=64 -DGDB_STUB_ENABLED -DSDL_ENABLED \
	  -I$(UARM) $(SDL_CFLAGS)

CORE	= main_pc CPU MMU cp15 mem RAM ROM icache gdbstub vSD keys palmoscalls
PXA	= socPXA pxa_IC pxa_MMC pxa_TIMR pxa_RTC pxa_UART pxa_PwrClk pxa_I2S pxa_GPIO pxa_DMA \
	  pxa_LCD pxa_PWM pxa_AC97 pxa_MemCtrl pxa_I2C pxa_SSP pxa255_UDC pxa270_UDC pxa255_DSP \
	  pxa270_IMC pxa270_KPC pxa270_WMMX ac97dev_WM9712L
OBJS	= $(addprefix $(B)/u/,$(addsuffix .o,$(CORE) $(PXA))) $(B)/devicePalmCentro.o

$(B)/centro-emu: $(OBJS)
	$(CC) -o $@ $(OBJS) $(SDL_LIBS)

$(B)/u/%.o: $(UARM)/%.c $(wildcard $(UARM)/*.h) | $(B)/u
	$(CC) $(CFLAGS) -c -o $@ $<

$(B)/devicePalmCentro.o: src/devicePalmCentro.c $(wildcard $(UARM)/*.h) | $(B)
	$(CC) $(CFLAGS) -c -o $@ $<

$(B) $(B)/u:
	mkdir -p $@

radio: $(B)/radio.bin
$(B)/radio.bin: test/radio.S | $(B)
	clang --target=armv5te-none-eabi -c -o $(B)/radio.o $<
	$(shell brew --prefix llvm)/bin/llvm-objcopy -O binary -j .text $(B)/radio.o $@

smoke: $(B)/smoke.bin
$(B)/smoke.bin: test/smoke.S | $(B)
	clang --target=armv5te-none-eabi -c -o $(B)/smoke.o $<
	$(shell brew --prefix llvm)/bin/llvm-objcopy -O binary -j .text $(B)/smoke.o $@

clean:
	rm -rf $(B)

.PHONY: smoke radio clean
