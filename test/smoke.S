@ Smoke test for the Centro machine, no Palm code in it: put at the reset vector with -r, it
@ drives the PXA27x LCD controller at 320x320 16 bpp and shows the keypad controller's matrix as
@ an 8x7 grid (rows KP_MKIN 0-7 down, columns KP_MKOUT 0-6 across): a cell turns white while its
@ key is down. The bar at the bottom shows direct key 0 (HotSync) from KPDK.
@ Build: make smoke. Run: build/centro-emu -r build/smoke.bin

	.text
	.arm
	.global	_start

	.equ	LCD, 0x44000000
	.equ	KPC, 0x41500000
	.equ	DESC, 0xA0010000
	.equ	FB, 0xA0100000

_start:
	ldr	sp, =0xA0008000

	@ the frame: one descriptor that points at itself
	ldr	r2, =DESC
	ldr	r3, =FB
	str	r2, [r2]			@ FDADR: next = this one
	str	r3, [r2, #4]			@ FSADR
	mov	r4, #0
	str	r4, [r2, #8]			@ FIDR
	ldr	r4, =320 * 320 * 2
	str	r4, [r2, #12]			@ LDCMD: length

	ldr	r0, =LCD
	ldr	r1, =319
	str	r1, [r0, #0x04]			@ LCCR1: 320 pixels per line
	str	r1, [r0, #0x08]			@ LCCR2: 320 lines
	mov	r1, #(4 << 24)
	str	r1, [r0, #0x0c]			@ LCCR3: 16 bpp
	str	r2, [r0, #0x200]		@ FDADR0
	ldr	r1, =0x81
	str	r1, [r0]			@ LCCR0: active panel, enable

	@ background and a strip of colour bars
	mov	r0, #0
	mov	r1, #0
	ldr	r2, =320
	ldr	r3, =320
	ldr	r4, =0x0010
	adr	lr, 9f
	b	.Lfill_rect
9:
	mov	r11, #0
	adr	r10, bars
1:	mov	r0, r11, lsl #5
	add	r0, r0, r11, lsl #3		@ x = i * 40
	mov	r1, #0
	mov	r2, #40
	mov	r3, #32
	mov	r4, r11, lsl #1
	ldrh	r4, [r10, r4]
	adr	lr, 9f
	b	.Lfill_rect
9:
	add	r11, r11, #1
	cmp	r11, #8
	blt	1b

	@ keypad: 8 rows, 7 columns, matrix on, automatic scan on activity, direct keys on
	ldr	r10, =KPC
	ldr	r1, =((7 << 26) | (6 << 23) | (1 << 29) | (1 << 12) | (1 << 1))
	str	r1, [r10]

loop:
	mov	r11, #0				@ column
col_loop:
	mov	r0, r11, lsr #1
	add	r0, r10, r0, lsl #3
	ldr	r0, [r0, #0x28]			@ KPASMKPn: two columns per word
	tst	r11, #1
	movne	r0, r0, lsr #16
	and	r12, r0, #0xff			@ rows down in this column
	mov	r5, #0				@ row
row_loop:
	mov	r0, #44
	mul	r0, r11, r0
	add	r0, r0, #12			@ x = 12 + col * 44
	mov	r1, #30
	mul	r1, r5, r1
	add	r1, r1, #40			@ y = 40 + row * 30
	mov	r2, #38
	mov	r3, #24
	mov	r4, r12, lsr r5
	tst	r4, #1
	ldrne	r4, =0xffff
	ldreq	r4, =0x4208
	adr	lr, 9f
	b	.Lfill_rect
9:
	add	r5, r5, #1
	cmp	r5, #8
	blt	row_loop
	add	r11, r11, #1
	cmp	r11, #7
	blt	col_loop

	ldr	r0, [r10, #0x08]		@ KPDK
	tst	r0, #1
	ldrne	r4, =0x07e0
	ldreq	r4, =0xf800
	mov	r0, #12
	ldr	r1, =290
	ldr	r2, =296
	mov	r3, #20
	adr	lr, 9f
	b	.Lfill_rect
9:
	b	loop

@ r0 x, r1 y, r2 w, r3 h, r4 colour (RGB565); keeps r5, r10-r12
.Lfill_rect:
	push	{r6-r9, lr}
	ldr	r6, =FB
	mov	r7, #640
	mla	r6, r1, r7, r6
	add	r6, r6, r0, lsl #1
2:	mov	r8, r6
	mov	r9, r2
3:	strh	r4, [r8], #2
	subs	r9, r9, #1
	bne	3b
	add	r6, r6, #640
	subs	r3, r3, #1
	bne	2b
	pop	{r6-r9, pc}

bars:
	.hword	0xffff, 0xffe0, 0x07ff, 0x07e0, 0xf81f, 0xf800, 0x001f, 0x0000

	.ltorg
