# The Centro's radio: HCI protocol and telephony

This is the reference for how the emulated Palm Centro (Sprint, CDMA) talks to its radio, as
decoded from the ROM's TelephonyInterfaceLayer and checked against the running guest. The
emulator's side is `emu/src/hci.rs` (control channel) and `emu/src/radio_usb.rs` (data
channel); the packet-data path is in [usb-and-data.md](usb-and-data.md) and the tools in
[debugging.md](debugging.md).

Status words used below: **verified** means seen working in the emulated phone (screens and
logs); **decoded** means read from the code and used, but not every field exercised;
**unknown** means not worked out.

## 1. Hardware and software layers

The Centro pairs a PXA270 application processor with a Qualcomm MSM6500 baseband. They are
joined twice:

| link | PXA270 side | carries |
| --- | --- | --- |
| FFUART, 115200 baud, 32-bit FIFO mode (FCR bus bit, FOR register, 4-byte RBR/THR) | Serial Manager port for the TIL | Palm's HCI control protocol (this document) |
| USB, PXA OHCI host port 1, device 05C6:3197 | UsbRadioSerialBulverde ports `USR0`, `USR1` | packet data (PPP) on `USR0`, diagnostics on `USR1` |

The phone software stack, top to bottom:

```
Phone app, Messaging, Blazer, NetMaster, Prefs (68K and ARM apps)
  PhoneInterfaceLibrary 'PIL!'        PhnLib* calls, carrier checks, notifications to apps
  TelephonyInterfaceLayer 'TIL!'      Palm6500*TelephonyHandler classes, one per subsystem;
                                      system interface layers (Ace, Gandalf, Hendrix)
  HCI over the FFUART                 this document
```

ROM addresses (Centro GSM ROM image as dumped; ARM code):

| module | code | notes |
| --- | --- | --- |
| TelephonyInterfaceLayer | 0x214ce120, 0x22dec bytes | handlers, HCI dispatch, logging through 0x214ed350 (name in r1) and 0x214ed36c (format in r2) |
| PhoneInterfaceLibrary | 0x214b6a00 | carrier check at 0x214b6e28, logging through 0x214ccd18 / 0x214ccd34 |
| ComChannelProvider 'HsCP' | 0x214b0040 | channel layer for the data port (CDMA.c) |
| VirtualModem 'FakM' | 0x20a3d8a0 | NetLib's modem: AT script and PPP into ComChannelProvider |

## 2. Framing

Each HCI packet travels as an asynchronous HDLC frame:

* bytes `0x7E` and `0x7D` inside the frame are sent as `0x7D, byte ^ 0x20`;
* a CRC-16/X.25 (the PPP FCS: reflected 0x1021, init 0xFFFF, final complement) follows the
  packet, low byte first;
* `0x7E` ends the frame.

The packet itself:

| byte | field |
| --- | --- |
| 0 | `0xFA` |
| 1-2 | session (u16 LE; responses echo the request's) |
| 3 | code (subsystem and direction) |
| 4-5 | sub-type (u16 LE; the message ID within the subsystem) |
| 6- | data |

**Offsets in this document are "message offsets": counted from the code byte (packet byte
3)**, which is how the TIL indexes its buffers. So "byte 7" is packet byte 10 and the first
data byte is message offset 3. Where the TIL indexes from the data instead (the network state)
this is said.

### Codes

| code | direction | meaning |
| --- | --- | --- |
| 0x00 | host → radio | call manager call commands (sub-type = command) |
| 0x01 | host → radio | in-band commands: DTMF and tones |
| 0x02 | host → radio | system: operating mode, phone state, service/roam preference |
| 0x03 | host → radio | data services: PDP profiles, tethering |
| 0x04 | host → radio | IOTA (over-the-air provisioning) |
| 0x05 | host → radio | WMS (SMS) |
| 0x07 | host → radio | PDSM (location) |
| 0x08 | host → radio | misc: test alive, misc info, NV items, network time |
| 0x09 | host → radio | audio: profile, TTY, DTMF |
| 0x0B | host → radio | network state query |
| 0x0D | radio → host | call manager call events |
| 0x0F | radio → host | system events (operating mode, phone state, packet data state) |
| 0x12 | radio → host | WMS events (SMS received, submit report) |
| 0x13 | radio → host | OTASP events (not used here) |
| 0x14 | radio → host | PDSM events (position, parameters) |
| 0x15 | radio → host | misc events (signal, Sprint ERI) |
| 0x18 | radio → host | network state |
| 0x1A | radio → host | CM call command response |
| 0x1D | radio → host | data services responses |
| 0x1E | radio → host | IOTA responses |
| 0x1F | radio → host | WMS response |
| 0x22 | radio → host | misc acknowledgements |
| 0x23 | radio → host | audio acknowledgements |

## 3. Requests and their answers

What the guest sends and what the emulated radio answers. "TIL name" is the handler that
sends it (from the TIL's own log strings).

| request | TIL name | answer | status |
| --- | --- | --- | --- |
| `08/0014` | sendTestAliveMessage (cookie 1234 in the data) | `22/0001` echoing the cookie | verified |
| `02/0000` | changeOperationMode (mode at message 3: 5 online, 0 off) | SYS event `0F/0000`, mode at message 4 | verified |
| `08/0001` | getMiscPrefInfo | `22/0002` misc info, see §4.1 | verified |
| `02/0005` | getPhoneStateInfo | SYS event `0F/000C`, data length 0x240; mode preference at message 8 = 2 (automatic, hybrid 1X/EV-DO) | verified |
| `0B/0000` | getNetworkStateInfo | `18/0002` network state, §4.2 | verified |
| `08/0010` | NV item read (item u16 at message 3) | `22/0009`: the item, 128 data bytes, §4.4 | verified |
| `08/0002` | getNetworkTime | `22/0008`, §4.5 | verified |
| `09/0003` | sendTTYCmd (0 full, 1 talk, 2 hear, 3 off) | `23/0001`, status 0 | verified |
| `09/0001`, other `09/x` | setAudioProfile and other audio settings | `23/0000`, status 0 | verified: without it the Phone app stops taking input when a call comes in |
| `09/0002` | the Phone app's Hold (1 hold, 0 off hold, at message 3): a local mute on CDMA | `23/0000`; the party is reported held or active to the host | verified |
| `07/0003`, `07/0002` | get/setLocationPrivPref | PDSM parameter event `14/0001`: parameter type u32 at 11 (3 = privacy), value u32 at 15 | verified (answers unblock the UI after power-on) |
| `07/0000` | startLocationInformationSession | position event `14/0000` when a fix is available, §4.8 | decoded |
| `07/0001` | endLocationInformationSession | none | decoded |
| `03/0003` | getPDPList | `1D/0003`: six status bytes from 3 (0 = exists), six 4-byte entries from 9; one profile | verified |
| `03/0002` | readPDP (index at 3) | `1D/0002`: status 3, index 8, NAI length 9 and text from 10 (`user@posidian`), rest empty | decoded |
| `04/0003` | handleNVItemReadCmd (IOTA item u16) | `1E/0002`: status 3, item 4-5, 128 bytes from 6, item status at 0x86 = 5 ("not set") | verified |
| `00/xxxx` | call commands, §5 | `1A/xxxx`, then call events | verified |
| `01/0000` | in-band DTMF burst: call ID at 3 (0 = a key click outside a call), digit count at 6, ASCII digits from 7 | `1A/0000`; with a party talking, each digit to the host as `dtmf digit=` | verified |
| `05/0000` | WMS submit (send SMS), §6 | `1F/0000` and submit report `12/0010` | verified |
| `05/0001`, `05/0002`, other `05/x` | SMS delivery ack, start deliveries | `1F/x`, status 0 | verified |
| `08/0011` | NV item write (item at 3) | `22/000A`: status 3-4, item 5-6 | decoded (sent after calls) |
| `08/0000` | (unknown) | none | unknown |

Unanswered requests time out inside the TIL ("Expired message ... opCode", then "Message
timeout out too long, cleaning up"). Some timeouts are harmless; others leave an application
blocked (the location privacy and PDP list requests froze the launcher after power-on until
answered; setAudioProfile froze the incoming-call screen).

## 4. Radio state the phone reads

### 4.1 Misc info (`22/0002`)

The TIL reads up to message offset 0x147; the emulator sends 0x150 bytes, zeros except:

| offset | field |
| --- | --- |
| 3 | HCI interface version: 22 |
| 0x46 | TTY mode: 0 full, 1 talk, 2 hear, 3 off. 0 shows the Phone app's red "T" (TTY/TDD on) |
| 0x60 | home operator name, 20 bytes (`PALM_CARRIER`, default `Sprint`) |
| 0x146 | 1: the network confirms flashes (the TIL's flag at state +0xE3E, 1 by default until this message). A call dialled while one is up then goes as two flashes, each waiting for SUPS (§5). With 0 the TIL sends one flash with the number and gives the third party the first call's ID: the Phone app shows it "Dialing" for good and offers no Conf. Set to 1 |
| 0x147 | stored at the TIL's +0x210; meaning unknown, 0 |

### 4.2 Network state (`18/0002`)

Sent in answer to `0B/0000` and unsolicited on every change. **The TIL indexes this one from
the data** (message offset minus 3):

| data offset | field | emulator |
| --- | --- | --- |
| 4 | service status: 2 full service, 0 none | 2 when registered |
| 7 | system mode: 2 CDMA | 2 |
| 8 | roam indicator: 0/1 home, 2 roaming, 3+ enhanced | 2 with `roam=1` |
| 0x28 | HDR (EV-DO) service: 2 full | 2 in EV-DO mode |
| 0x29 | HDR roam indicator | 2 when roaming in EV-DO mode |
| 0x3D | packet data capability: 6 | 6 unless data is off |

The TIL derives its data mode from these: 0x3D = 6 gives 1X; with the automatic mode
preference (phone state) and HDR in service it is EV-DO. It notifies the phone library only
of changes, and the library listens only once it is up, so the emulated radio powers on
searching and registers `PALM_REG_DELAY` ms later (15 000). Status bar: EV-DO shows blue
up/down arrows beside the bars, 1X shows none while idle, roaming shows a triangle and the
title "Roaming".

### 4.3 Signal and Sprint ERI (`15/0000`, `15/0005`)

* `15/0000` signal: ecio (-dB/2) at message 3, rssi (-dBm, u16) at 4, bars 0-5 at 8.
* `15/0005` Sprint ERI: technology at 3 (0 = 1X), home (1) or roaming (0) at 5, name length at 9,
  name from 10.

Both follow registration and repeat every 15 s.

### 4.4 NV items (`22/0009`)

| item | meaning | emulator |
| --- | --- | --- |
| 0x2328 | **the carrier**, not the TTY mode | value 1 (Sprint), see §4.6 |
| 0x2357 | operator name | `PALM_CARRIER` |
| 0x2332 | three 16-byte length-prefixed strings copied to the TIL's state at +0x31/+0x41/+0x51 | empty |
| other | | 128 zero bytes |

### 4.5 Network time (`22/0008`)

CDMA system time from the host clock: seconds since 1980-01-06 (GPS epoch, u32) at message 3,
leap seconds at 7, local offset in 30-minute units at 8 (bit 5 = west of UTC), daylight saving
at 9.

### 4.6 The carrier ID

The TIL turns NV item 0x2328 into Palm's carrier ID: value 0 → 4, 1 → 2, 2 → 1, anything else
→ 0. It raises system interface event 56, whose handler stores the ID as application
preference `'TIL!'` ID 1 (two bytes). The phone library's "Carrier ID check" (0x214b6e28)
compares it before Sprint-only services: the data connection path, WAP push, network
provisioning. **2 is Sprint.** With 0, Blazer's connect is refused silently. A Sprint image's
network service is created at first boot from this ID, so an image first booted with the
wrong carrier has a blank service (see [usb-and-data.md](usb-and-data.md) §6).
`PALM_CARRIER_ID` (default 2) sets it; the emulator encodes it back into the NV value.

### 4.7 Packet data state (`0F/000D`)

| message offset | field |
| --- | --- |
| 0x18 | packet state: 0 null, 1 connected, 2 dormant |

The TIL applies it to the data call in its call table (so a call manager CONNECT for a data
call must come first, §5) and turns it into the data session state the phone library reports
through PhnLibGetDataSessionInfo: 1 idle, 2 connected, 0x20 dormant. The status bar shows blue
arrows when connected, grey when dormant (verified). Dormancy: §7.

### 4.8 Location (`14/0000`)

The position event as PalmLocationTelephonyHandler reads it: latitude and longitude at 12 and
16 in IS-801 units (180/2^25 and 360/2^26 degrees), GPS time at 20, uncertainty codes at
0x18-0x1A, altitude at 0x1C, heading and speed at 0x22/0x24, fix type at 0x26. Fed from
`PALM_GPS` (a fixed position or the host's gpsd). Decoded; the units and offsets are not
checked against a Palm application.

## 5. Calls

### Commands (host → radio, code 0x00)

The sub-type is the command. Answer each with `1A/command` (CM_CALL_RSP, logged by the TIL).

| command | data | meaning |
| --- | --- | --- |
| 0 | number in ASCII at message offset 0x75 | originate |
| 1 | call ID at message 3 | answer |
| 2 | count at message 3, call ID at 4 | end (also sent for the data call, ID 1) |
| 3 | flash type at message 3 (12), call ID at 5, a number in ASCII from 6 for a third party; 119 bytes | flash (SUPS): call waiting, three-way |

### Events (radio → host, `0D/event`)

| event | name | used for |
| --- | --- | --- |
| 0 | ORIG | a call is dialing (the TIL marks it dialing and tells the phone library) |
| 3 | END | the call ended; end status u16 at 0xBF |
| 4 | SUPS | the network took a flash: completes the phone's pending flash request (without it the Call Waiting screen never closes) |
| 5 | INCOM | an incoming call |
| 6 | CONNECT | traffic channel up: the call is active |
| 9 | PRIVACY_PREF | (not sent) |
| 10 | CALLER_ID | caller ID: for a new incoming call, or, with a call up, call waiting |
| 0x13 | EXT_DISP | (not sent) |

Event layout (message offsets):

| offset | field |
| --- | --- |
| 7 | call ID (the emulator uses 1 for the data call, 2 for voice) |
| 9 | call type: 0 voice, 1 circuit data, 2 packet data, 3 SMS, 4 position, 5 test, 6 OTAPA, 7/8 OTASP, 9 emergency |
| 0x0A | the other party's number, ASCII |
| 0x5B | number length |
| 0x5F | presentation: 0 allowed, 1 restricted, 2 unavailable |
| 0xBF | end status (END) |

The TIL maps the call type to a class mask (0x214da9bc): 0, 5 and 9 give 0x01 (voice), 1
gives 0x04 and 2 gives 0x02 (data), 4 gives 0x20, 6 gives 0x40 (OTAPA), 7 and 8 give 0x10
(OTASP), 3 gives 0. The voice paths test `mask & 0x51`, the data paths `mask & 6`.

### Sequences (verified)

* **Incoming**: radio sends INCOM (type 0, number) and CALLER_ID; the Phone app shows
  "Phone Call", the number, Answer / Ignore; the TIL sends in-band tones and
  `09/0001` setAudioProfile (must be acknowledged). Answer → `00/0001` → radio CONNECT → the
  call shows "Active" with a timer. Hang Up → `00/0002` → radio END → back to the dial pad.
* **Outgoing**: dial pad, Dial → `00/0000` with the number → radio ORIG ("Dialing") → after
  `PALM_CALL_ANSWER_MS` (3000; `never`: only `ANSWER`, as a bridge sets it) or the control command `ANSWER`, CONNECT ("Active").
* **Remote hang-up**: control command `HANGUP` → END.

### Hold, call waiting, three-way (CDMA)

CDMA has one traffic channel; the network changes the parties on it when the phone sends a
**flash**, and does not report them back. The phone keeps its own view of the calls; the
radio model (`emu/src/voice.rs`) follows the parties so the host knows who is talking:

* **Hold** (verified): local. The Phone app mutes the call (`09/0002` 1; Off Hold `09/0002`
  0) and shows "On Hold", "Add Call", "Off Hold". The radio reports the party held / active.
* **Call waiting** (verified): a second caller arrives as CALLER_ID on the call that is up;
  the phone shows "Call Waiting", the number, Answer / Ignore. Answer sends a flash (type 12,
  no number) → radio SUPS; the first party is held, the second active; the phone shows both
  ("On Hold" with its timer) and a Swap button. Swap sends a flash → the two exchange
  (verified). Hang Up All ends the channel; a caller still waiting would ring anew.
* **Three-way** (verified 2026-12-01): with a call up, Add Call or the in-call dial pad, a
  number, Dial and "Dial another call?" Yes. The TIL (dialVoiceCall, 0x214dbc90) makes a
  call object for the third party in state 0x40 and sends an **empty flash** → radio SUPS:
  the TIL gives the object a new call ID (0x214df6e0, its own counter: the event's call ID
  is not used) and state 4; the first party is held. It then sends a **flash with the
  number** → radio SUPS: the TIL counts the third party connected (silEventCallConnected,
  pnmNotify_ConnectConf for the phone library's second call). The phone shows the first
  party "On Hold", the third active, and a **Conf** button. No event says when the third
  party answers (a CONNECT then is ignored: no call object is waiting for one). Conf sends a
  flash → SUPS → "Group Conference, Active"; the radio reports `conference on=1`. A further
  flash would drop the last party (`conference on=0`); the Phone app offers none after Conf.
  This needs misc info byte 0x146 = 1 (§4.1).
* **Call states in the TIL's call objects** (word 1 of the object): 2 connected, 4
  originating / dialing, 8 incoming, 0x40 waiting for a flash's SUPS, 0x80 held or waiting;
  word 0 is the TIL's own call ID.
* **A far end hanging up** (`HANGUP number=N`) while another party stays: reported to the
  host (`call ... status=0`), and nothing goes to the phone. The TIL's END handler
  (0x214dce28) ends every voice call it has whatever the call ID, as a real CDMA network
  would end the channel; the network does not tell a CDMA phone that one party left, so the
  phone keeps showing it until Hang Up All. When the last party hangs up, END.

### Voicemail notification (verified)

An SMS with teleservice 4099 (voice mail notification), handled by the TIL's VMN path
(0x214e6b04): bearer-data mask 0x800 (number of messages) and 1 (message ID), the count at
bearer offset +0x79A (0-99; 0 clears). The phone shows "Voicemail: You have 3 new voicemail."
with OK / Listen and an envelope in the status bar. Listen dials the voicemail number like any
call.

No call audio is carried.

## 6. SMS (WMS)

### Incoming (radio → host, `12/0002` "message read")

A CDMA client message, about 0x1050 bytes, as Palm6500SmsTelephonyHandler::handleNewSMS
reads it (message offsets):

| offset | field |
| --- | --- |
| 0x13 | message mode, u16: 0 CDMA ("Incoming SMS is not for CDMA" otherwise) |
| 0x15 | format, u16: not 0x100 (templated SMS is refused) |
| 0x20 | teleservice, u32: 4098 CMT-95 text (4097 paging, 4100 WAP and 4101 enhanced messaging take the same path; 4099 voicemail notification and 0x20000/0x40000 another) |
| 0x24 | sender digit mode, u32: 0 four-bit DTMF digits, else ASCII |
| 0x34 | sender digit count |
| 0x35 | sender digits |
| 0x8D8 | bearer data: mask, u32 (1 message ID, 2 user data, 8 timestamp, 0x100 priority, 0x4000 callback) |
| +4 | message type, u32: 1 deliver (4 and 5 are acknowledgements) |
| +8 | message ID |
| +0xC | UDH present |
| +0x67B | user data encoding, u32: 0 octet and 8 Latin are copied; 2 ASCII, 3 IA5 and 9 GSM 7-bit are unpacked |
| +0x685 | text |
| +0x76A | character count |
| +0x76C | timestamp, BCD: yy mm dd hh mm ss (year + 2000) |
| +0x78F | priority (mask 0x100) |
| +0x7A3, +0x7B3, +0x7B4 | callback digit mode, count, digits (mask 0x4000) |

The emulator sends encoding 8 (Latin-1), teleservice 4098, mask 1|2|8 and the host's local
time. The TIL acknowledges with `05/0001`. Verified: Messaging shows sender, date and text; the
new-message alert's body is blank (not investigated).

### Outgoing (host → radio, `05/0000` submit)

A shorter client message (about 0x864 bytes):

| offset | field |
| --- | --- |
| 0x03 | teleservice, u32 (4101 seen) |
| 0x17 | destination digit count |
| 0x18 | destination digits, four-bit DTMF (1-9, 10 = 0, 11 = *, 12 = #) |
| 0x70 | bearer data: mask (0x103 seen) |
| +4 | message type: 2 submit |
| +8 | message ID |
| +0x67B | encoding (2 ASCII seen, characters unpacked) |
| +0x686 | text |
| +0x76A | character count |

The radio answers WMS_RSP `1F/0000` (the TIL compares a tag at message 7 with its pending
request; a mismatch is only logged) and a submit report `12/0010` with the report status at
message 0xB: 0 delivered (the chat line turns from grey to blue), 6 no acknowledgement, 7 an
error (cause at 0x15). Verified.

### Not done

MMS. On Sprint it starts as a WAP push SMS (teleservice 4100) carrying an MMS notification;
the phone then fetches the message over the data connection from the MMSC named in it, and
sends with an HTTP POST to its configured MMSC. Neither the push nor an MMSC is modelled.

## 7. Data calls and dormancy

The data call itself is placed over USB (AT commands then PPP, see
[usb-and-data.md](usb-and-data.md)); no HCI request places it. The control channel only
reports it, which drives the status bar:

1. PPP comes up on the data port → radio sends CM ORIG then CONNECT for call 1, type 2, and
   packet state 1 (connected). The TIL logs "Data call origination", "Data call traffic
   channel up", "HCI_CM_PACKET_STATE_CONNECT".
2. No IP for `PALM_DORMANT_S` seconds (15; 0 never) → packet state 2 (dormant). PPP stays up;
   the traffic channel is released. Grey arrows.
3. IP again → packet state 1. Blue arrows. (Verified: a reload in Blazer.)
4. Hang-up (LCP terminate or DTR drop on the data port) → packet state 0 (null) and CM END
   for call 1.

Only IP packets count as traffic, not PPP's own LCP and IPCP. A USB reset of the radio (the
host waking from sleep) keeps the call. Sending CONNECT without ORIG first left the phone
library with a call it never saw dialing; it is always ORIG, CONNECT now.

## 8. Emulator controls

Environment: `PALM_RADIO=at` (the 755p's AT modem instead), `PALM_CARRIER`,
`PALM_CARRIER_ID`, `PALM_DATA=none|1x|evdo` (evdo), `PALM_ROAM=1`, `PALM_REG_DELAY` (ms),
`PALM_DORMANT_S`, `PALM_CALL_ANSWER_MS`, `PALM_GPS`, `PALM_RADIO_SCRIPT="ms:line;..."`,
`PALM_HCI_LOG=1` (every packet both ways, guest ms; positions are never logged).

Control socket (`--radio-control PATH`), one line per command, one line back:

| command | effect |
| --- | --- |
| `SET data=… roam=0/1 bars=0-5 carrier=NAME` | change the network; reaches the phone at once |
| `GET` | online, registered, data mode, roaming, bars, carrier |
| `SMS sender=N&text=T` | deliver an SMS (also `from=N text=T`, and `pdu=HEX`: a GSM SMS-DELIVER with the SMSC first, decoded to sender and text; verified with a UCS-2 PDU). Text goes to the phone as Latin-1: other characters show as "?" |
| `CALL number=N` | ring the phone; with a call up, call waiting (also `from=N`) |
| `ANSWER` | the far end of the party being dialled picks up now |
| `HANGUP [number=N]` | the far end hangs up: one party, or all |
| `MWI count=N` | voicemail notification, N messages (also `new=N`; 0 clears) |
| `WATCH` | keep the connection: answered `OK watching`, then `EV ...` lines, §9 |

Values may be percent-encoded (`number=%2B15551234`), as a bridge may send them.

The same socket takes UI commands (`KEY`, `TAP`, `SHOT`, `SAVE`, `TIME`), see
[debugging.md](debugging.md).

## 9. Bridging to a real phone

The control socket speaks the same line protocol as the 755p's `radio.rs` and a Windows Mobile
emulator of ours, so one bridge can connect any of them to a real phone's calls and texts (an
IMS client, for example). Events (`EV ` lines on a `WATCH`
connection):

| event | when | the bridge would ask the phone for |
| --- | --- | --- |
| `call id=K status=S cause=C dir=in/out number=N` | every change of a party; S: 1 dialing, 3 active, 4 held, 5 waiting, 6 incoming, 0 released (cause 16) | new `dir=out status=1`: `dial`; 6/5 → 3: `answer`; 3 → 4 / 4 → 3: `hold` on/off; 0: `hangup` |
| `conference on=1` / `on=0` | the phone joined a three-way call / dropped its last party | `merge` / `hangup` of that party |
| `dtmf digit=D` | a key pressed while talking | `dtmf` |
| `sms-submit-text ref=R to=N text=T` | the phone sent a text | `sms` |
| `unknown hci=…` | a request the radio does not answer | (log) |

And the phone's events map to host lines: `call` incoming or waiting → `CALL number=`;
`active` on a dialled call → `ANSWER`; `ended` → `HANGUP number=` (one party) or `HANGUP`;
`sms` → `SMS sender=&text=` (or the bridge's `SMS pdu=`); `voicemail` (`waiting`, `new`) →
`MWI new=`; `held` / `remote-held` from the network need no line (CDMA's phone does not show
them).

What differs from Windows Mobile, for a bridge:

* the Palm reports texts as `sms-submit-text` (CDMA), not GSM `sms-submit` PDUs; the Windows
  Mobile bridge only reads the latter;
* `HANGUP number=` ends one party (the Windows Mobile modem's `HANGUP` ends them all);
* three-way joins are reported as `conference`; an IMS `merge` makes a conference of the
  calls, so the two parties a Palm bridge sees map to two calls on the phone;
* a flash answering a waiting call shows as the first party going to 4 and the waiting one to
  3: `hold` then `answer` on the phone;
* voice audio stays with the phone (its earpiece).

The line protocol above is what such a bridge uses.

