//! Where the emulated phone is: the fix the radio's GPS (gpsOne, PDSM) reports. `PALM_GPS`:
//! - `lat,lon[,alt]`: a fixed position (degrees, metres);
//! - `gpsd` or `gpsd:HOST:PORT`: the host's gpsd (127.0.0.1:2947), as on the Titan Pocket, where
//!   titan-gnss feeds it. The client connects only while the guest has a location session open
//!   and closes when it ends; it never switches the GPS on itself (gpsd powers the receiver for
//!   watching clients, and with Location off there is no fix to read).
//!
//! Positions are never logged.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    /// metres above the ellipsoid (or MSL, as gpsd gives it)
    pub alt: Option<f64>,
    /// metres a second, degrees from true north
    pub speed: Option<f64>,
    pub track: Option<f64>,
    /// estimated horizontal error, metres
    pub eph: Option<f64>,
    /// Unix seconds of the fix
    pub time: u64,
}

pub enum PositionSource {
    None,
    Fixed(Fix),
    Gpsd { addr: String, last: Arc<Mutex<Option<Fix>>>, conn: Option<TcpStream> },
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl PositionSource {
    pub fn from_env() -> PositionSource {
        match std::env::var("PALM_GPS") {
            Ok(v) => Self::parse(&v),
            Err(_) => PositionSource::None,
        }
    }

    pub fn parse(v: &str) -> PositionSource {
        if let Some(rest) = v.strip_prefix("gpsd") {
            let addr = rest.strip_prefix(':').filter(|r| !r.is_empty()).unwrap_or("127.0.0.1:2947").to_string();
            return PositionSource::Gpsd { addr, last: Arc::new(Mutex::new(None)), conn: None };
        }
        let n: Vec<f64> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        if n.len() >= 2 {
            return PositionSource::Fixed(Fix { lat: n[0], lon: n[1], alt: n.get(2).copied(), speed: None, track: None, eph: Some(10.0), time: 0 });
        }
        eprintln!("palm-emu: PALM_GPS: expected lat,lon[,alt] or gpsd[:host:port]");
        PositionSource::None
    }

    /// A location session opened: start listening.
    pub fn start(&mut self) {
        if let PositionSource::Gpsd { addr, last, conn } = self {
            if conn.is_some() {
                return;
            }
            match TcpStream::connect(addr.as_str()) {
                Ok(mut s) => {
                    let _ = s.write_all(b"?WATCH={\"enable\":true,\"json\":true};\n");
                    let reader = s.try_clone();
                    *conn = Some(s);
                    let last = last.clone();
                    if let Ok(r) = reader {
                        std::thread::spawn(move || {
                            for line in BufReader::new(r).lines() {
                                let Ok(line) = line else { break };
                                if let Some(f) = parse_tpv(&line) {
                                    *last.lock().unwrap() = Some(f);
                                }
                            }
                        });
                    }
                }
                Err(e) => eprintln!("palm-emu: gpsd at {addr}: {e}"),
            }
        }
    }

    /// The session ended: stop listening (gpsd may then power the receiver down).
    pub fn stop(&mut self) {
        if let PositionSource::Gpsd { conn, last, .. } = self {
            if let Some(s) = conn.take() {
                let _ = s.shutdown(Shutdown::Both);
            }
            *last.lock().unwrap() = None;
        }
    }

    /// The latest fix, if any (a fixed position is always fresh).
    pub fn fix(&self) -> Option<Fix> {
        match self {
            PositionSource::None => None,
            PositionSource::Fixed(f) => Some(Fix { time: now(), ..*f }),
            PositionSource::Gpsd { last, .. } => *last.lock().unwrap(),
        }
    }

    pub fn is_some(&self) -> bool {
        !matches!(self, PositionSource::None)
    }
}

/// A number after `"key":` in a JSON object line (gpsd's one-object lines need no more).
fn num(line: &str, key: &str) -> Option<f64> {
    let k = format!("\"{key}\":");
    let i = line.find(&k)? + k.len();
    let rest = &line[i..];
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    rest[..end].trim().parse().ok()
}

fn string<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let k = format!("\"{key}\":\"");
    let i = line.find(&k)? + k.len();
    let rest = &line[i..];
    Some(&rest[..rest.find('"')?])
}

/// ISO 8601 UTC ("2026-12-01T04:13:00.000Z") to Unix seconds.
fn iso_time(s: &str) -> Option<u64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>());
    let (y, m, dd) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let mut t = time.trim_end_matches('Z').split(':');
    let (hh, mm) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let ss = t.next()?.parse::<f64>().ok()? as i64;
    // days from the civil date (Howard Hinnant's algorithm)
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + hh * 3600 + mm * 60 + ss) as u64)
}

/// A gpsd TPV report with a 2D or 3D fix.
pub fn parse_tpv(line: &str) -> Option<Fix> {
    if string(line, "class")? != "TPV" || num(line, "mode")? < 2.0 {
        return None;
    }
    Some(Fix {
        lat: num(line, "lat")?,
        lon: num(line, "lon")?,
        alt: num(line, "altHAE").or_else(|| num(line, "alt")),
        speed: num(line, "speed"),
        track: num(line, "track"),
        eph: num(line, "eph"),
        time: string(line, "time").and_then(iso_time).unwrap_or_else(now),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tpv_lines() {
        // made-up numbers, not a place anyone is
        let l = r#"{"class":"TPV","device":"/dev/x","mode":3,"time":"2026-12-01T04:13:00.000Z","lat":10.5,"lon":-20.25,"altHAE":30.0,"speed":1.5,"track":90.0,"eph":8.0}"#;
        let f = parse_tpv(l).unwrap();
        assert_eq!((f.lat, f.lon, f.alt, f.speed, f.track, f.eph), (10.5, -20.25, Some(30.0), Some(1.5), Some(90.0), Some(8.0)));
        assert_eq!(f.time, 1796098380);
        assert!(parse_tpv(r#"{"class":"TPV","mode":1}"#).is_none());
        assert!(parse_tpv(r#"{"class":"SKY","mode":3,"lat":1,"lon":2}"#).is_none());
    }

    #[test]
    fn fixed_and_gpsd_specs() {
        assert!(matches!(PositionSource::parse("1.5,2.5,3"), PositionSource::Fixed(Fix { alt: Some(_), .. })));
        match PositionSource::parse("gpsd") {
            PositionSource::Gpsd { addr, .. } => assert_eq!(addr, "127.0.0.1:2947"),
            _ => panic!(),
        }
    }

    #[test]
    fn gpsd_session() {
        // a one-shot gpsd on a free port
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 64];
            let _ = std::io::Read::read(&mut s, &mut buf);
            let _ = s.write_all(b"{\"class\":\"VERSION\"}\n{\"class\":\"TPV\",\"mode\":2,\"lat\":1.25,\"lon\":2.5}\n");
            std::thread::sleep(std::time::Duration::from_millis(300));
        });
        let mut src = PositionSource::parse(&format!("gpsd:127.0.0.1:{port}"));
        src.start();
        let mut got = None;
        for _ in 0..50 {
            got = src.fix();
            if got.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(got.map(|f| (f.lat, f.lon)), Some((1.25, 2.5)));
        src.stop();
        assert!(src.fix().is_none());
    }
}
