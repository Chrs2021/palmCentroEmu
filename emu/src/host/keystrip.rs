//! The Centro's front keys under the screen in the window, laid out as on the device: the tall
//! green Send key, Phone over Calendar, the five-way navigator with its centre button, Home
//! (Applications) over Messaging, the tall red Power/End key; under them the left edge's
//! volume keys and Side button, and the keyboard's Menu key. A click presses a key (held while
//! the mouse is); a computer key held lights it; the line at the bottom names the key under
//! the mouse and the computer key that presses it. F12 hides and shows the panel. Drawn into
//! the window's own buffer (shapes, small icons and a 5×7 font of its own), so it looks the
//! same on every platform.

use palm_emu::Key;

/// the panel's height in the buffer's pixels (the window doubles them)
pub const HEIGHT: usize = 92;

#[derive(Clone, Copy, PartialEq)]
enum Look {
    /// a keycap with an icon
    Cap(&'static [&'static str]),
    /// a keycap with a label
    Label(&'static str),
    /// the tall Send and Power/End keys: a coloured bar
    Bar(u32),
    /// a direction of the five-way, or its centre
    Nav,
}

pub struct Button {
    pub name: &'static str,
    pub shortcut: &'static str,
    pub key: Key,
    look: Look,
    /// its box in the panel: x0, y0, x1, y1 (the five-way's parts share the oval's)
    rect: (usize, usize, usize, usize),
}

const PHONE_ICON: &[&str] = &["##.......", "###......", ".##......", ".##......", "..##..##.", "...######", "....####."];
const CAL_ICON: &[&str] = &["#########", "#.......#", "#########", "#.#.#.#.#", "#########", "#.#.#.#.#", "#########"];
const HOME_ICON: &[&str] = &["....#....", "...###...", "..#####..", ".#######.", "..#...#..", "..#.#.#..", "..#.#.#.."];
const MAIL_ICON: &[&str] = &["#########", "##.....##", "#.#...#.#", "#..#.#..#", "#...#...#", "#.......#", "#########"];

// the five-way's oval (centre, radii) and its centre button's radii
const NAV_X: usize = 160;
const NAV_Y: usize = 30;
const NAV_RX: usize = 62;
const NAV_RY: usize = 24;
const PILL_RX: usize = 24;
const PILL_RY: usize = 10;

/// the keys
pub fn keys() -> Vec<Button> {
    let b = |name, shortcut, key, look, rect| Button { name, shortcut, key, look, rect };
    let oval = (NAV_X - NAV_RX, NAV_Y - NAV_RY, NAV_X + NAV_RX, NAV_Y + NAV_RY);
    vec![
        b("SEND", "F5", Key::Call, Look::Bar(0x7cc242), (6, 6, 30, 54)),
        b("PHONE", "F1", Key::Phone, Look::Cap(PHONE_ICON), (36, 6, 88, 29)),
        b("CALENDAR", "F2", Key::Calendar, Look::Cap(CAL_ICON), (36, 31, 88, 54)),
        b("HOME", "F4", Key::Home, Look::Cap(HOME_ICON), (232, 6, 284, 29)),
        b("MESSAGING", "F3", Key::Mail, Look::Cap(MAIL_ICON), (232, 31, 284, 54)),
        b("POWER/END", "ESC", Key::Power, Look::Bar(0xd8342c), (290, 6, 314, 54)),
        b("VOLUME UP", "PAGE UP", Key::SideUp, Look::Label("VOL +"), (6, 62, 52, 76)),
        b("VOLUME DOWN", "PAGE DOWN", Key::SideDown, Look::Label("VOL -"), (56, 62, 102, 76)),
        b("SIDE BUTTON", "F6", Key::SideActivate, Look::Label("SIDE"), (106, 62, 152, 76)),
        b("MENU", "LEFT CTRL", Key::Menu, Look::Label("MENU"), (268, 62, 314, 76)),
        b("UP", "UP ARROW", Key::Up, Look::Nav, oval),
        b("DOWN", "DOWN ARROW", Key::Down, Look::Nav, oval),
        b("LEFT", "LEFT ARROW", Key::Left, Look::Nav, oval),
        b("RIGHT", "RIGHT ARROW", Key::Right, Look::Nav, oval),
        b("CENTER", "\\", Key::Center, Look::Nav, oval),
    ]
}

/// The part of the five-way at an offset from its centre, or None outside the oval.
fn nav_part(dx: f64, dy: f64) -> Option<&'static str> {
    if (dx / NAV_RX as f64).powi(2) + (dy / NAV_RY as f64).powi(2) > 1.0 {
        return None;
    }
    Some(if (dx / PILL_RX as f64).powi(2) + (dy / PILL_RY as f64).powi(2) <= 1.0 {
        "CENTER"
    } else if dx.abs() / NAV_RX as f64 > dy.abs() / NAV_RY as f64 {
        if dx < 0.0 { "LEFT" } else { "RIGHT" }
    } else if dy < 0.0 {
        "UP"
    } else {
        "DOWN"
    })
}

/// The key (its index in keys()) at panel pixel (x, y), y from the panel's top.
pub fn hit(x: usize, y: usize) -> Option<usize> {
    let keys = keys();
    if let Some(part) = nav_part(x as f64 - NAV_X as f64, y as f64 - NAV_Y as f64) {
        return keys.iter().position(|k| k.name == part);
    }
    keys.iter().position(|k| k.look != Look::Nav && x >= k.rect.0 && x < k.rect.2 && y >= k.rect.1 && y < k.rect.3)
}

const BODY: u32 = 0xe8e8e5;
const CAP: u32 = 0xd6d6d2;
const LIT: u32 = 0xa3b4d6;
const EDGE: u32 = 0xa9a9a5;
const INK: u32 = 0x4b4b4b;
const RING: u32 = 0xc4c4c0;
const PILL: u32 = 0xf4f4f2;
const NOTE: u32 = 0x6e6e6a;

/// Draw the panel into `buf` (the window's pixels, `width` wide, at least 320) from row `top`:
/// the keys in `lit` (by index in keys()) lit, the bottom line naming key `hover`.
pub fn draw(buf: &mut [u32], width: usize, top: usize, lit: &[bool], hover: Option<usize>) {
    for p in &mut buf[top * width..(top + HEIGHT) * width] {
        *p = BODY;
    }
    let keys = keys();
    let mut put = |x: usize, y: usize, c: u32| {
        let i = (top + y) * width + x;
        if x < width && i < buf.len() {
            buf[i] = c;
        }
    };
    let is_lit = |name: &str| keys.iter().position(|k| k.name == name).is_some_and(|i| lit.get(i).copied().unwrap_or(false));
    // the five-way: an oval ring (its pressed part darker), the centre button, arrow marks
    for y in NAV_Y - NAV_RY..=NAV_Y + NAV_RY {
        for x in NAV_X - NAV_RX..=NAV_X + NAV_RX {
            let (dx, dy) = (x as f64 - NAV_X as f64, y as f64 - NAV_Y as f64);
            let Some(part) = nav_part(dx, dy) else { continue };
            let r = (dx / NAV_RX as f64).powi(2) + (dy / NAV_RY as f64).powi(2);
            let p = (dx / PILL_RX as f64).powi(2) + (dy / PILL_RY as f64).powi(2);
            let c = if r > 0.86 {
                EDGE
            } else if is_lit(part) {
                LIT
            } else if part == "CENTER" {
                if p > 0.8 { EDGE } else { PILL }
            } else {
                RING
            };
            put(x, y, c);
        }
    }
    for (x, y, d) in [(NAV_X, NAV_Y - NAV_RY + 6, 0), (NAV_X, NAV_Y + NAV_RY - 6, 1), (NAV_X - NAV_RX + 9, NAV_Y, 2), (NAV_X + NAV_RX - 9, NAV_Y, 3)] {
        // a small triangle pointing out of the oval
        for k in 0..4isize {
            for o in -k..=k {
                let (px, py) = match d {
                    0 => (x as isize + o, y as isize + k - 2),
                    1 => (x as isize + o, y as isize - k + 2),
                    2 => (x as isize + k - 2, y as isize + o),
                    _ => (x as isize - k + 2, y as isize + o),
                };
                put(px as usize, py as usize, INK);
            }
        }
    }
    // the keycaps
    for (i, k) in keys.iter().enumerate() {
        if k.look == Look::Nav {
            continue;
        }
        let (x0, y0, x1, y1) = k.rect;
        let face = if lit.get(i).copied().unwrap_or(false) { LIT } else { CAP };
        for y in y0..y1 {
            for x in x0..x1 {
                // rounded corners: the corner and its neighbours left as the body
                let (cx, cy) = ((x - x0).min(x1 - 1 - x), (y - y0).min(y1 - 1 - y));
                if cx + cy < 2 {
                    continue;
                }
                let edge = cx == 0 || cy == 0 || cx + cy == 2;
                put(x, y, if edge { EDGE } else { face });
            }
        }
        let (mx, my) = ((x0 + x1) / 2, (y0 + y1) / 2);
        match k.look {
            Look::Cap(icon) => {
                let (w, h) = (icon[0].len(), icon.len());
                for (dy, row) in icon.iter().enumerate() {
                    for (dx, ch) in row.chars().enumerate() {
                        if ch == '#' {
                            put(mx - w / 2 + dx, my - h / 2 + dy, INK);
                        }
                    }
                }
            }
            Look::Bar(color) => {
                for y in my - 10..my + 10 {
                    for x in mx - 2..mx + 2 {
                        put(x, y, color);
                    }
                }
            }
            Look::Label(s) => text(&mut put, mx, my - 3, s, INK),
            Look::Nav => {}
        }
    }
    // the bottom line: the key under the mouse and its computer key
    let line = match hover.and_then(|i| keys.get(i)) {
        Some(k) => format!("{}  -  {}", k.name, k.shortcut),
        None => "F12 HIDE    F8 SD CARD    F7 HOTSYNC".to_string(),
    };
    text(&mut put, width.min(320) / 2, 82, &line, NOTE);
}

/// `s` centred on x, from row y, in the 5×7 font (6 pixels a character)
fn text(put: &mut impl FnMut(usize, usize, u32), cx: usize, y: usize, s: &str, color: u32) {
    let n = s.chars().count();
    let mut x = cx.saturating_sub(n * 6 / 2);
    for c in s.chars() {
        if let Some(g) = glyph(c) {
            for (dy, row) in g.iter().enumerate() {
                for dx in 0..5 {
                    if row & (0x10 >> dx) != 0 {
                        put(x + dx, y + dy, color);
                    }
                }
            }
        }
        x += 6;
    }
}

/// a character's 5×7 bitmap, a row a byte (bit 4 the left column)
fn glyph(c: char) -> Option<[u8; 7]> {
    Some(match c.to_ascii_uppercase() {
        ' ' => [0, 0, 0, 0, 0, 0, 0],
        'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'B' => [0x1e, 0x11, 0x11, 0x1e, 0x11, 0x11, 0x1e],
        'C' => [0x0e, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0e],
        'D' => [0x1e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1e],
        'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        'F' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x10],
        'G' => [0x0e, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0f],
        'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'I' => [0x0e, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0c],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1f],
        'M' => [0x11, 0x1b, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
        'Q' => [0x0e, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0d],
        'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        'S' => [0x0f, 0x10, 0x10, 0x0e, 0x01, 0x01, 0x1e],
        'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0a, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0a],
        'X' => [0x11, 0x11, 0x0a, 0x04, 0x0a, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0a, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1f],
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1f, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        '+' => [0x00, 0x04, 0x04, 0x1f, 0x04, 0x04, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1f, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x0c],
        '/' => [0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x00],
        '\\' => [0x00, 0x10, 0x08, 0x04, 0x02, 0x01, 0x00],
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_label_has_its_glyphs() {
        for b in keys() {
            for c in b.name.chars().chain(b.shortcut.chars()) {
                assert!(glyph(c).is_some(), "no glyph for {c:?} in {}", b.name);
            }
            if let Look::Label(s) = b.look {
                assert!(s.chars().all(|c| glyph(c).is_some()), "{s}");
            }
        }
    }

    #[test]
    fn hits_land_on_their_keys() {
        let name = |x, y| hit(x, y).map(|i| keys()[i].name);
        assert_eq!(name(18, 30), Some("SEND"));
        assert_eq!(name(60, 15), Some("PHONE"));
        assert_eq!(name(60, 45), Some("CALENDAR"));
        assert_eq!(name(NAV_X, NAV_Y), Some("CENTER"));
        assert_eq!(name(NAV_X, NAV_Y - NAV_RY + 3), Some("UP"));
        assert_eq!(name(NAV_X, NAV_Y + NAV_RY - 3), Some("DOWN"));
        assert_eq!(name(NAV_X - NAV_RX + 6, NAV_Y), Some("LEFT"));
        assert_eq!(name(NAV_X + NAV_RX - 6, NAV_Y), Some("RIGHT"));
        assert_eq!(name(258, 15), Some("HOME"));
        assert_eq!(name(258, 45), Some("MESSAGING"));
        assert_eq!(name(302, 30), Some("POWER/END"));
        assert_eq!(name(20, 70), Some("VOLUME UP"));
        assert_eq!(name(290, 70), Some("MENU"));
        assert_eq!(name(200, 70), None);
        assert!(keys().iter().all(|k| k.rect.3 <= HEIGHT));
    }

    /// STRIP_PPM=FILE: the panel drawn (Phone and the five-way's right lit, the mouse on
    /// Calendar) into a PPM, for a look
    #[test]
    fn draw_to_ppm() {
        let w = 320;
        let mut buf = vec![0u32; w * HEIGHT];
        let k = keys();
        let lit: Vec<bool> = k.iter().map(|k| k.name == "PHONE" || k.name == "RIGHT").collect();
        draw(&mut buf, w, 0, &lit, k.iter().position(|k| k.name == "CALENDAR"));
        if let Some(path) = std::env::var_os("STRIP_PPM") {
            let mut out = format!("P6 {w} {HEIGHT} 255\n").into_bytes();
            for p in &buf {
                out.extend([(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
            }
            std::fs::write(path, out).unwrap();
        }
    }
}
