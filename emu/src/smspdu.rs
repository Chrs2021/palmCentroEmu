//! Reading a GSM SMS-DELIVER PDU (3GPP 23.040), as titan-ims's bridge sends a received text to
//! the Windows Mobile modem (`SMS pdu=HEX`, the SMSC's address first). The Centro's CDMA radio
//! delivers texts as WMS client messages, so the same line is read here and re-sent that way:
//! the sender and the text (GSM 7-bit default alphabet or UCS-2; 8-bit data as Latin-1). Parts
//! of long texts arrive as separate texts.

/// The GSM 7-bit default alphabet (basic set), as Unicode.
const GSM7: [char; 128] = [
    '@', '£', '$', '¥', 'è', 'é', 'ù', 'ì', 'ò', 'Ç', '\n', 'Ø', 'ø', '\r', 'Å', 'å', //
    'Δ', '_', 'Φ', 'Γ', 'Λ', 'Ω', 'Π', 'Ψ', 'Σ', 'Θ', 'Ξ', '\u{1b}', 'Æ', 'æ', 'ß', 'É', //
    ' ', '!', '"', '#', '¤', '%', '&', '\'', '(', ')', '*', '+', ',', '-', '.', '/', //
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ':', ';', '<', '=', '>', '?', //
    '¡', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', //
    'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', 'Ä', 'Ö', 'Ñ', 'Ü', '§', //
    '¿', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', //
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', 'ä', 'ö', 'ñ', 'ü', 'à', //
];

/// The escape table's common characters (after 0x1B).
fn gsm7_ext(c: u8) -> Option<char> {
    Some(match c {
        0x0a => '\u{c}',
        0x14 => '^',
        0x28 => '{',
        0x29 => '}',
        0x2f => '\\',
        0x3c => '[',
        0x3d => '~',
        0x3e => ']',
        0x40 => '|',
        0x65 => '€',
        _ => return None,
    })
}

fn unhex(h: &str) -> Option<Vec<u8>> {
    let h = h.trim();
    if h.len() % 2 != 0 {
        return None;
    }
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok()).collect()
}

/// Semi-octet digits of an address (`n` digits).
fn semi_octets(b: &[u8], n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        let byte = b.get(i / 2).copied().unwrap_or(0xff);
        let d = if i % 2 == 0 { byte & 15 } else { byte >> 4 };
        s.push(match d {
            0..=9 => (b'0' + d) as char,
            10 => '*',
            11 => '#',
            12..=14 => (b'a' + d - 12) as char,
            _ => break,
        });
    }
    s
}

/// `septets` 7-bit characters packed from bit `skip` (after a user data header) of `ud`.
fn unpack7(ud: &[u8], septets: usize, skip_bits: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..septets {
        let bit = skip_bits + i * 7;
        let (byte, shift) = (bit / 8, bit % 8);
        let lo = ud.get(byte).copied().unwrap_or(0) as u16;
        let hi = ud.get(byte + 1).copied().unwrap_or(0) as u16;
        out.push((((hi << 8 | lo) >> shift) & 0x7f) as u8);
    }
    out
}

/// The sender and the text of an SMS-DELIVER PDU in hex, the SMSC's address first.
pub fn read_deliver(hex: &str) -> Option<(String, String)> {
    let pdu = unhex(hex)?;
    let smsc = *pdu.first()? as usize;
    let t = pdu.get(1 + smsc..)?;
    let first = *t.first()?;
    if first & 3 != 0 {
        return None; // not an SMS-DELIVER
    }
    let udhi = first & 0x40 != 0;
    let digits = *t.get(1)? as usize;
    let toa = *t.get(2)?;
    let alen = digits.div_ceil(2);
    let addr = t.get(3..3 + alen)?;
    let mut sender = if toa & 0x70 == 0x50 {
        // alphanumeric sender: GSM 7-bit packed
        unpack7(addr, digits * 4 / 7, 0).into_iter().map(|c| GSM7[c as usize]).collect()
    } else {
        semi_octets(addr, digits)
    };
    if toa & 0x70 == 0x10 && !sender.starts_with('+') {
        sender.insert(0, '+');
    }
    let mut i = 3 + alen;
    let _pid = *t.get(i)?;
    let dcs = *t.get(i + 1)?;
    i += 2 + 7; // the service centre time stamp
    let udl = *t.get(i)? as usize;
    let ud = t.get(i + 1..)?;
    let hlen = if udhi { *ud.first()? as usize + 1 } else { 0 };
    let alphabet = if dcs & 0xc0 == 0 { (dcs >> 2) & 3 } else if dcs & 0xf0 == 0xf0 { (dcs >> 2) & 1 } else { 0 };
    let text = match alphabet {
        // UCS-2
        2 => {
            let body = ud.get(hlen..udl.min(ud.len()))?;
            let units: Vec<u16> = body.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        // 8-bit data
        1 => ud.get(hlen..udl.min(ud.len()))?.iter().map(|&b| b as char).collect(),
        // GSM 7-bit, after the header and its fill bits
        _ => {
            let skip_septets = (hlen * 8).div_ceil(7);
            let septets = udl.saturating_sub(skip_septets);
            let raw = unpack7(ud, septets, skip_septets * 7);
            let mut s = String::new();
            let mut esc = false;
            for c in raw {
                if esc {
                    s.extend(gsm7_ext(c));
                    esc = false;
                } else if c == 0x1b {
                    esc = true;
                } else {
                    s.push(GSM7[c as usize]);
                }
            }
            s
        }
    };
    Some((sender, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_7bit_and_ucs2() {
        // made with the 755p modem's encoder: sender +15551234567, "hello"
        let pdu = crate::radio::sms_deliver_pdu("+15551234567", "hello", [0, 1, 1, 0, 0, 0, 0]);
        assert_eq!(read_deliver(&pdu), Some(("+15551234567".into(), "hello".into())));
        // UCS-2: "Hi ☺" from 5551234: no SMSC, SMS-DELIVER, 7 digits (TOA 0x81), PID 0, DCS 8,
        // a time stamp, 8 octets of text
        let pdu = concat!("00", "04", "07", "81", "551532F4", "00", "08", "62101021000000", "08", "004800690020263A");
        assert_eq!(read_deliver(pdu), Some(("5551234".into(), "Hi \u{263a}".into())));
    }
}
