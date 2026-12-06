@ Radio test, no Palm code in it: drives the FFUART like a phone library would, sends AT
@ commands to the emulated modem, and echoes everything the modem sends back to the host
@ through semihosting (SWI 0x123456), so a test can see both sides.
@ Build: make radio. Run: emu/target/release/palm-emu build/radio.bin --headless 3 --radio-control S

	.syntax unified
	.text
	.arm
	.global	_start

	.equ	FF, 0x40100000
	.equ	BUF, 0xA0001000

_start:
	ldr	r10, =FF
	mov	r0, #0x07
	str	r0, [r10, #0x08]		@ FCR: FIFOs on, both reset
	mov	r0, #0x03
	str	r0, [r10, #0x0c]		@ LCR: 8N1
	mov	r0, #0x40
	str	r0, [r10, #0x04]		@ IER: unit enable

	adr	r4, cmd1
	adr	lr, 9f
	b	send
9:
	adr	lr, 9f
	b	wait_ok
9:
	adr	r4, cmd2
	adr	lr, 9f
	b	send
9:
	adr	lr, 9f
	b	wait_ok
9:
	adr	r4, cmd3
	adr	lr, 9f
	b	send
9:

	@ from here on: echo what the modem says, and answer the first RING
	mov	r6, #0				@ 'R','I','N','G' matched so far
echo:
	ldr	r0, [r10, #0x14]		@ LSR
	tst	r0, #1
	beq	echo
	ldr	r1, [r10]
	and	r1, r1, #0xff
	adr	lr, 9f
	b	putc
9:
	adr	r2, ring
	ldrb	r3, [r2, r6]
	cmp	r1, r3
	addeq	r6, r6, #1
	movne	r6, #0
	cmp	r6, #4
	bne	echo
	mov	r6, #5				@ answer once
	adr	r4, cmd4
	adr	lr, 9f
	b	send
9:
	b	echo

@ send the zero-terminated string at r4
send:
	ldrb	r1, [r4], #1
	cmp	r1, #0
	bxeq	lr
1:	ldr	r0, [r10, #0x14]
	tst	r0, #0x20			@ TDRQ
	beq	1b
	str	r1, [r10]
	b	send

@ echo until "OK" (or "ERROR") has come in
wait_ok:
	mov	r7, lr
	mov	r5, #0
2:	ldr	r0, [r10, #0x14]
	tst	r0, #1
	beq	2b
	ldr	r1, [r10]
	and	r1, r1, #0xff
	adr	lr, 9f
	b	putc
9:
	cmp	r1, #'K'
	cmpeq	r5, #'O'
	bxeq	r7
	cmp	r1, #'R'
	cmpeq	r5, #'O'
	bxeq	r7
	mov	r5, r1
	b	2b

@ one character in r1 to the host
putc:
	ldr	r2, =BUF
	strb	r1, [r2]
	mov	r3, r0
	mov	r0, #3
	mov	r1, r2
	swi	0x123456
	ldrb	r1, [r2]
	mov	r0, r3
	bx	lr

cmd1:	.asciz	"ATE0\r"
cmd2:	.asciz	"AT+CLIP=1;+CSQ\r"
cmd3:	.asciz	"ATD5550100;\r"
cmd4:	.asciz	"ATA\r"
ring:	.ascii	"RING"
	.balign	4
	.ltorg
