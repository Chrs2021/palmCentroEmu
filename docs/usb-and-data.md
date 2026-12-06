# Packet data on the emulated Centro: USB host, radio data port, PPP and the gateway

How Blazer's page load gets from the guest to the host's network: the PXA270's USB host
(`emu/src/periph/ohci.rs`), the radio's USB function (`emu/src/radio_usb.rs`), PPP
(`emu/src/ppp.rs`) and a user-mode IP gateway (`emu/src/nat.rs`). The control channel that
reports the call (status bar, dormancy) is in [radio.md](radio.md) §7.

Verified end to end on 2026-12-01: Blazer loaded http://example.com/ through the emulated
radio, the session went dormant after 15 s idle and came back on a reload.

## 1. The path

```
Blazer / Prefs > Network > Connect
  NetLib, PPP (NetLib's own, 68K)
  VirtualModem 'FakM' (0x20a3d8a0)         the connection's "modem": runs the AT script, passes bytes
  ComChannelProvider 'HsCP' (0x214b0040)   CDMA.c: the data channel = Serial Manager port USR0
  UsbRadioSerialBulverde (0x20234620)      USR0 data, USR1 diagnostics; suspends the idle bus
  UsbHostCdc (0x20221d80)                  claims the radio's interfaces, opens the pipes
  UsbHostUsbd (0x2022f4e0), UsbHostHub (0x2022d4a0)
  UsbHostHcd (0x202236e0)                  OHCI driver, PXA specifics
  ----------------------------------------- emulator
  periph/ohci.rs                           OHCI controller, root hub, PXA registers
  radio_usb.rs                             the MSM6500's USB function: AT commands, then PPP
  ppp.rs                                   PPP's network side
  nat.rs                                   guest IP -> host sockets
```

Nothing on this path uses the HCI UART. The TIL hears about the call only from the radio's
call and packet-state events ([radio.md](radio.md) §7).

## 2. The PXA270 USB host (`periph/ohci.rs`)

An OHCI 1.0 controller at 0x4C000000, interrupt 3 (USBH1; 2 is USBH2, the PXA's own
UHCHIT sources; 7 is OS timers 4-11, a mistake that cost the first attempt).

| offset | register | model |
| --- | --- | --- |
| 0x00 | HcRevision | 0x10 |
| 0x04 | HcControl | CBSR, PLE, IE, CLE, BLE, HCFS (state), IR, RWC, RWE |
| 0x08 | HcCommandStatus | HCR (software reset), CLF, BLF (write 1 to set) |
| 0x0C-0x14 | HcInterruptStatus / Enable / Disable | SO, WDH, SF, RD, UE, FNO, RHSC, MIE; interrupt = status & enable, gated by MIE |
| 0x18 | HcHCCA | frame number at +0x80, done head at +0x84 |
| 0x1C-0x30 | period/control/bulk current, heads, done head | |
| 0x34-0x44 | FmInterval, FmRemaining, FmNumber, PeriodicStart, LSThreshold | |
| 0x48, 0x4C | HcRhDescriptorA/B | three ports (NDP 3); A writable except NDP |
| 0x50 | HcRhStatus | SetGlobalPower (bit 16), ClearGlobalPower (bit 0) |
| 0x54-0x5C | HcRhPortStatus[1-3] | CCS, PES, PSS, PRS, PPS and the change bits; resets finish at the next frame |
| 0x60 | UHCSTAT | write 1 to clear |
| 0x64 | UHCHR | FHR (bit 1) and FSBIR (bit 0) reset the whole core **and the root hub** |
| 0x68, 0x6C | UHCHIE, UHCHIT | stored |

Behaviour:

* **Frames** run on the OS timer, one per 3250 ticks (1 ms at 3.25 MHz), called every 256
  instructions. Each frame bumps the frame number, writes it to the HCCA, sets SF, walks the
  periodic list for this frame, then the control and bulk lists while their filled bits are
  set, and writes the done queue back when WDH is clear (honouring the TDs' delay interrupt).
* **Transfers**: general TDs move whole (not packet by packet), up to 16 per ED per frame, one
  per periodic ED. Buffers may cross one 4 KB page as OHCI allows. IN data shorter than the
  buffer without the rounding bit retires with DATAUNDERRUN and halts the ED. A device NAK
  leaves the TD in place for a later frame. Isochronous TDs are skipped.
* **Only an operational controller touches memory.** Palm's radio driver suspends the idle bus
  and then frees the reads it had queued. An earlier version kept servicing lists while
  suspended, wrote incoming data into the freed (reused) memory, and the guest's memory
  manager stopped with "Free list length and free chunk count don't match" followed by a
  silent reset.
* **Remote wakeup**: on a suspended bus, a device connecting, or the radio having bytes for the
  phone (`UsbDevice::wants_wakeup`), raises Resume Detected and leaves USBSUSPEND. Palm's
  handler (UsbHostHcd 0x20226e4c) waits the resume time and ORs USBOPERATIONAL (0x80) into
  HcControl, which only gives operational if the state reads 0, so it is left at 0 (no frames
  run meanwhile, as in USBRESUME).
* **Sleep**: the PXA's sleep mode powers the USB host down; the emulator does a full reset of
  the controller at the wake, and the driver sets it up again.
* `PALM_USB_LOG=1` logs register writes (but not 0x08/0x0C), root hub changes, setups, every
  TD (ED, device, endpoint, direction, length, condition code) and remote wakeups.

## 3. Palm's USB stack, as it uses the radio

* UsbRadioSerialBulverde registers the radio by vendor and product ID per board, from the
  board's four-character ID: TNEV, TORI and GAND (the Centro) use 05C6:3197; another board uses
  a second pair. It opens `USR0` (data) and `USR1` (diagnostics) when the radio is powered
  ("USR0 Open", "USR1 Open"), then suspends the idle bus ("Suspended...").
* The host driver initializes the controller with a full host reset (UHCHR FHR), powers port 1
  and suspends; on the radio's power-up ("sending USB Power On" from the TIL's system
  interface layer) it re-initializes and expects the radio to (re)connect.
* A write resumes the bus ("USBVDrvWrite Resume", "Resume begin", "Resume Read0"): USBD's
  resume sets HCFS to USBRESUME (state 1) then operational.
* The CDC class driver walks each claimed interface's endpoints: interrupt IN, bulk IN, bulk
  OUT.

## 4. The radio's USB function (`radio_usb.rs`)

On the bus only while the radio is powered (operating mode online), as a real MSM6500
connects after it boots.

* Device: USB 1.1, class 0 (per interface), endpoint 0 max packet 64, 05C6:3197, strings
  "Qualcomm, Incorporated" / "Qualcomm CDMA Technologies MSM", one configuration (self
  powered, 0 mA), two interfaces of vendor class 0xFF:

| interface | interrupt IN | bulk IN | bulk OUT | use |
| --- | --- | --- | --- | --- |
| 0 | 0x81, 16 bytes, interval 10 | 0x82, 64 | 0x02, 64 | data (`USR0`) |
| 1 | 0x83 | 0x84 | 0x04 | diagnostics (`USR1`): accepts writes, sends nothing |

* Standard requests: descriptors, set/get configuration, get status, set interface, clear and
  set feature; set address is handled by the root hub port. CDC requests: set and get line
  coding, set control line state (a DTR drop hangs up the call). The serial-state interrupt
  endpoint never has anything to send.
* The data port is a Hayes modem: echo on (`ATE0` off), `ATI` and `AT+GMR` answer `MSM6500`,
  every other command `OK`; `ATD…` answers `CONNECT 3100000` and the port carries PPP from then
  on (`NO CARRIER` if no service). The call ends on PPP's LCP terminate or a DTR drop. A USB
  reset (the host waking) keeps the call. `PALM_NET_LOG=1` logs command names (not dial
  strings), call up/down and why.

## 5. The connection script and PPP (`ppp.rs`)

The Sprint connection sends `AT$QCMIP=1;$QCMIPP=0;` (Mobile IP preferences, accepted and
ignored) and then `ATDT` with the service's phone number (`#777` on a provisioned phone). PPP:

* async HDLC framing with the FCS; frames to the guest escape all control characters for LCP
  and before LCP is open, ACCM 0 after; address/control and protocol-field compression are
  accepted from the guest (the emulator always sends the full form);
* **LCP**: accepts options 1 (MRU), 2 (ACCM), 3 (authentication), 5 (magic number), 7 and 8
  (field compression), rejects others; asks for ACCM 0 and no authentication; answers echo
  requests; a terminate request ends the call;
* **PAP**: any request is acknowledged; CHAP is ignored;
* **IPCP**: the phone gets 10.64.0.2 (option 3), DNS 10.64.0.3 (options 129 and 131), the
  emulator's address is 10.64.0.1; other options (VJ compression) are rejected;
* any other protocol gets a Protocol-Reject (logged with `PALM_NET_LOG`).

Counted IP packets drive dormancy ([radio.md](radio.md) §7).

## 6. The network service on the phone

Prefs > Network holds the service NetLib dials. On a Sprint Centro it is created at first
boot from the carrier ID and filled in over the air (IOTA, not modelled):

* An image first booted with a carrier ID other than Sprint has a blank service; Connect then
  does nothing and Blazer gives up silently. Fix: a hard reset with the carrier right: hold
  Power from power-on, answer **Up** to "Erase all data?", go through setup (touchscreen
  targets, Next, Center through the tour).
* The fresh service is "Untitled", connection **Virtual Modem**, locked, with no phone number
  or user name: Connect then fails with "Error: Incomplete setup (0x121A)". Tap **Modify**
  (unlocks), set Phone to `#777` (any digits work for the emulator; in a number field X is 7)
  and any user name. Password stays `-Prompt-`.
* Blazer asks "Connect to the Internet?" (Yes); with the phone off it offers to turn it on.

The configured image is kept locally as `build/doch-sprint-data.img` (not committed: it is made
from the ROM owner's image).

## 7. The gateway (`nat.rs`)

A user-mode gateway in the manner of QEMU's slirp; no root, tun device or host routes.

| guest address | means |
| --- | --- |
| 10.64.0.2 | the phone |
| 10.64.0.1 | the gateway; connections to it reach the host's 127.0.0.1 |
| 10.64.0.3 | DNS; relayed to the first `nameserver` in the host's /etc/resolv.conf |
| anything else | itself, through the host's own sockets |

* **TCP**: a guest SYN starts a host connect (15 s timeout, on a thread); SYN-ACK when it
  lands, RST if it fails. MSS 1360 (or the guest's, if smaller), window 16384. Guest data is
  accepted in order (duplicates re-acknowledged); host data is sent within the guest's window
  and retransmitted after 1.5 s without an acknowledgement; FIN both ways.
* **UDP**: one host socket per guest flow, dropped after 60 s idle.
* **ICMP**: echo to the gateway or the DNS address is answered; nothing else.
* At most 16 KB of framed output waits for the guest at a time.
* `PALM_NET_LOG=1` logs connects and UDP flows (host and port, never payloads).

## 8. What was learned the hard way

* The wrong interrupt line (7 instead of 3): enumeration never started.
* The radio attached from power-up: the host had suspended the empty bus first; the connect
  must come while the radio powers up, with remote wakeup on a suspended bus.
* UHCHR's full host reset must reset the root hub too: after the resume re-initialization the
  stack waits to enumerate the radio again, and stale pipes made every write fail ("Write
  non-Timeout Error").
* NV item 0x2328 is the carrier: answering it as the TTY mode made the carrier ID 0, and the
  phone library refused data.
* Servicing lists while suspended corrupted the guest heap (§2).
* setAudioProfile and the location privacy requests must be answered, or applications block.

## 9. Open questions

* A silent reset after Blazer's "Cannot Find Requested Page" alert was seen several times while
  the controller serviced lists during suspend, and once after that fix; it did not recur in a
  later 30-minute session.
* Mobile IP is not modelled; the diagnostics port answers nothing; MMS is not done.
* TDs move whole, so timing is coarser than real USB.
