//! OBD-II: SAE J1979 / ISO 15031-5 over ISO 14230-4 (K-line, 10400 baud,
//! fast init, functional address 0x33).
//!
//! The PID formulas and the DTC encoding below were written from the public
//! standard as summarised on Wikipedia ("OBD-II PIDs", "On-board diagnostics",
//! "Diagnostic trouble code"). No data of any car maker file is used.
//!
//! ASSUMED, not verified on a car:
//! - The E87 engine ECU answers OBD-II on the K-line (pin 7) with fast init
//!   and the 3 byte header. If it only speaks ISO 9141-2 (5 baud init, no
//!   length in the header) or only CAN, [`Obd2::start`] gets no answer; the
//!   5 baud init is not implemented here (`crates/obd` only has it for
//!   physical KWP2000 addressing).
//! - Modes 03 and 07 answer `43`/`47` followed by DTC pairs, zero padded to
//!   3 pairs, no count byte (K-line). A count byte, as on CAN, is detected by
//!   an odd payload length.
//! - Mode 09 PID 02 answers 5 telegrams `49 02 n b b b b` (message number,
//!   4 bytes of VIN, first one zero padded).

use std::fmt;

use obd::tlog::hex;

use crate::kline::{Error, KLine, OBD2_FUNCTIONAL, Telegram};

/// One standard mode 01 PID: name, unit and the formula from the data bytes.
#[derive(Clone, Copy)]
pub struct PidDef {
    pub id: u8,
    pub name: &'static str,
    pub unit: &'static str,
    /// Data bytes of the answer.
    pub len: usize,
    decode: fn(&[u8]) -> f64,
}

impl PidDef {
    /// Value of the data bytes, `None` when there are fewer than `len`.
    pub fn value(&self, data: &[u8]) -> Option<f64> {
        (data.len() >= self.len).then(|| (self.decode)(data))
    }
}

impl fmt::Debug for PidDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PidDef({:#04X} {})", self.id, self.name)
    }
}

fn a(d: &[u8]) -> f64 {
    d[0] as f64
}

fn ab(d: &[u8]) -> f64 {
    (d[0] as f64) * 256.0 + d[1] as f64
}

macro_rules! pid {
    ($id:expr, $name:expr, $unit:expr, $len:expr, $f:expr) => {
        PidDef {
            id: $id,
            name: $name,
            unit: $unit,
            len: $len,
            decode: $f,
        }
    };
}

/// Standard PIDs of mode 01 (formulas: Wikipedia "OBD-II PIDs").
/// A is the first data byte, B the second.
pub static PIDS: &[PidDef] = &[
    pid!(0x04, "Engine load", "%", 1, |d| a(d) * 100.0 / 255.0),
    pid!(0x05, "Coolant temperature", "°C", 1, |d| a(d) - 40.0),
    pid!(0x06, "Short term fuel trim, bank 1", "%", 1, |d| a(d)
        * 100.0
        / 128.0
        - 100.0),
    pid!(0x07, "Long term fuel trim, bank 1", "%", 1, |d| a(d)
        * 100.0
        / 128.0
        - 100.0),
    pid!(0x08, "Short term fuel trim, bank 2", "%", 1, |d| a(d)
        * 100.0
        / 128.0
        - 100.0),
    pid!(0x09, "Long term fuel trim, bank 2", "%", 1, |d| a(d)
        * 100.0
        / 128.0
        - 100.0),
    pid!(0x0A, "Fuel pressure", "kPa", 1, |d| a(d) * 3.0),
    pid!(0x0B, "Intake manifold pressure", "kPa", 1, a),
    pid!(0x0C, "Engine speed", "rpm", 2, |d| ab(d) / 4.0),
    pid!(0x0D, "Vehicle speed", "km/h", 1, a),
    pid!(0x0E, "Ignition timing advance", "°", 1, |d| a(d) / 2.0
        - 64.0),
    pid!(0x0F, "Intake air temperature", "°C", 1, |d| a(d) - 40.0),
    pid!(0x10, "Air mass flow", "g/s", 2, |d| ab(d) / 100.0),
    pid!(0x11, "Throttle position", "%", 1, |d| a(d) * 100.0 / 255.0),
    pid!(0x1F, "Run time since engine start", "s", 2, ab),
    pid!(
        0x21,
        "Distance driven with the warning light on",
        "km",
        2,
        ab
    ),
    pid!(0x2F, "Fuel tank level", "%", 1, |d| a(d) * 100.0 / 255.0),
    pid!(0x33, "Barometric pressure", "kPa", 1, a),
    pid!(0x42, "Control module voltage", "V", 2, |d| ab(d) / 1000.0),
    pid!(0x43, "Absolute engine load", "%", 2, |d| ab(d) * 100.0
        / 255.0),
    pid!(0x44, "Commanded air-fuel ratio (lambda)", "", 2, |d| ab(d)
        / 32768.0),
    pid!(0x45, "Relative throttle position", "%", 1, |d| a(d) * 100.0
        / 255.0),
    pid!(0x46, "Ambient air temperature", "°C", 1, |d| a(d) - 40.0),
    pid!(0x5C, "Engine oil temperature", "°C", 1, |d| a(d) - 40.0),
    pid!(0x5E, "Fuel consumption rate", "L/h", 2, |d| ab(d) / 20.0),
];

/// Engine values shown by `probe live`.
pub const LIVE_PIDS: &[u8] = &[
    0x0C, 0x0D, 0x05, 0x04, 0x11, 0x0F, 0x10, 0x0B, 0x0E, 0x06, 0x07, 0x42, 0x46, 0x1F,
];

/// The table entry of a PID.
pub fn pid_def(id: u8) -> Option<&'static PidDef> {
    PIDS.iter().find(|p| p.id == id)
}

/// A decoded PID.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub pid: u8,
    pub name: &'static str,
    pub unit: &'static str,
    pub value: f64,
    pub raw: Vec<u8>,
}

impl fmt::Display for Reading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut num = format!("{:.2}", self.value);
        if num.contains('.') {
            num = num.trim_end_matches('0').trim_end_matches('.').to_string();
        }
        if self.unit.is_empty() {
            write!(f, "{}: {num}", self.name)
        } else {
            write!(f, "{}: {num} {}", self.name, self.unit)
        }
    }
}

/// Decodes the data bytes (after `41 pid`) of a PID in the table.
pub fn decode_pid(pid: u8, data: &[u8]) -> Option<Reading> {
    let def = pid_def(pid)?;
    Some(Reading {
        pid,
        name: def.name,
        unit: def.unit,
        value: def.value(data)?,
        raw: data.to_vec(),
    })
}

/// PIDs flagged in a supported-PIDs bitmap (PID 0x00, 0x20, 0x40, ...).
/// `base` is the PID that was asked, bit 31 (first byte, top bit) is
/// `base + 1`, bit 0 is `base + 0x20`. `None` when `data` has fewer than 4 bytes.
pub fn parse_supported(base: u8, data: &[u8]) -> Option<Vec<u8>> {
    let word = u32::from_be_bytes(data.get(..4)?.try_into().ok()?);
    Some(
        (0..32u32)
            .filter(|i| word & (1 << (31 - i)) != 0)
            .filter_map(|i| u8::try_from(base as u32 + 1 + i).ok())
            .collect(),
    )
}

/// PID 0x01: warning light and number of stored faults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MilStatus {
    pub mil_on: bool,
    pub dtc_count: u8,
    /// All four data bytes (monitor status in B, C and D is not decoded).
    pub raw: Vec<u8>,
}

pub fn parse_mil_status(data: &[u8]) -> Option<MilStatus> {
    let first = *data.first()?;
    (data.len() >= 4).then(|| MilStatus {
        mil_on: first & 0x80 != 0,
        dtc_count: first & 0x7F,
        raw: data[..4].to_vec(),
    })
}

/// A diagnostic trouble code as OBD-II encodes it in two bytes: two bits
/// system (P powertrain, C chassis, B body, U network), two bits for the
/// first digit, then three hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Dtc(pub u16);

impl Dtc {
    pub fn from_bytes(hi: u8, lo: u8) -> Dtc {
        Dtc(u16::from_be_bytes([hi, lo]))
    }

    pub fn to_bytes(self) -> [u8; 2] {
        self.0.to_be_bytes()
    }

    /// `P0301`, `U0100`, ...
    pub fn code(self) -> String {
        let [hi, lo] = self.to_bytes();
        let system = ['P', 'C', 'B', 'U'][(hi >> 6) as usize];
        format!(
            "{system}{}{:X}{:X}{:X}",
            (hi >> 4) & 3,
            hi & 0xF,
            lo >> 4,
            lo & 0xF
        )
    }

    /// Inverse of [`Dtc::code`]. `None` unless the text is a letter P, C, B
    /// or U, a digit 0 to 3 and three hex digits.
    pub fn parse(code: &str) -> Option<Dtc> {
        let c: Vec<char> = code.trim().to_ascii_uppercase().chars().collect();
        if c.len() != 5 {
            return None;
        }
        let system = "PCBU".find(c[0])? as u16;
        let first = c[1].to_digit(4)? as u16;
        if !c[2..].iter().all(char::is_ascii_hexdigit) {
            return None;
        }
        let rest = u16::from_str_radix(&c[2..].iter().collect::<String>(), 16).ok()?;
        Some(Dtc((system << 14) | (first << 12) | rest))
    }
}

impl fmt::Display for Dtc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code())
    }
}

/// Fault codes of the answers to mode 03 (`43`) or 07 (`47`). Pairs `00 00`
/// are padding and skipped, repeated codes are listed once. Answers of
/// another mode are ignored.
pub fn parse_dtc_answers(mode: u8, answers: &[Telegram]) -> Vec<Dtc> {
    let mut out: Vec<Dtc> = Vec::new();
    for t in answers {
        let [sid, payload @ ..] = t.data.as_slice() else {
            continue;
        };
        if *sid != mode + 0x40 {
            continue;
        }
        // An odd payload has a count byte in front (CAN style).
        let payload = if payload.len() % 2 == 1 {
            &payload[1..]
        } else {
            payload
        };
        for pair in payload.chunks_exact(2) {
            let dtc = Dtc::from_bytes(pair[0], pair[1]);
            if dtc.0 != 0 && !out.contains(&dtc) {
                out.push(dtc);
            }
        }
    }
    out
}

/// A vehicle identification number. The VIN is personal data: `Display` and
/// `Debug` mask all but the last four characters, [`Vin::reveal`] gives the
/// real one.
#[derive(Clone, PartialEq, Eq)]
pub struct Vin(String);

impl Vin {
    pub fn new(vin: &str) -> Vin {
        Vin(vin.to_string())
    }

    /// The VIN as the car sent it.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    /// All but the last four characters replaced by `*`.
    pub fn masked(&self) -> String {
        mask_vin(&self.0)
    }
}

impl fmt::Display for Vin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.masked())
    }
}

impl fmt::Debug for Vin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Vin({})", self.masked())
    }
}

/// All but the last four characters replaced by `*`. A text of four
/// characters or fewer is masked completely.
pub fn mask_vin(vin: &str) -> String {
    let n = vin.chars().count();
    let keep = if n > 4 { 4 } else { 0 };
    vin.chars()
        .enumerate()
        .map(|(i, c)| if i + keep >= n { c } else { '*' })
        .collect()
}

/// VIN from the answers to mode 09 PID 02. Standard K-line layout: messages
/// `49 02 n b b b b` ordered by `n`, zero bytes are padding. A single answer
/// with 17 or more characters and no message numbers is taken as is.
pub fn parse_vin_answers(answers: &[Telegram]) -> Option<Vin> {
    let mut parts: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut whole: Option<Vec<u8>> = None;
    for t in answers {
        let rest = match t.data.as_slice() {
            [0x49, 0x02, rest @ ..] => rest,
            _ => continue,
        };
        if rest.len() == 5 {
            parts.push((rest[0], rest[1..].to_vec()));
        } else if rest.len() >= 17 {
            whole = Some(rest.to_vec());
        }
    }
    parts.sort_by_key(|(n, _)| *n);
    let bytes: Vec<u8> = if !parts.is_empty() {
        parts.into_iter().flat_map(|(_, b)| b).collect()
    } else {
        whole?
    };
    let text: String = bytes
        .iter()
        .filter(|b| (0x20..0x7F).contains(*b))
        .map(|b| *b as char)
        .collect();
    (!text.is_empty()).then_some(Vin(text))
}

/// One OBD-II session with the engine ECU. Stops communication when dropped.
pub struct Obd2<'l> {
    line: &'l mut KLine,
    /// Address of the ECU that answered the start communication.
    pub ecu: u8,
    /// Key bytes of the start communication answer.
    pub key_bytes: Vec<u8>,
    stopped: bool,
}

impl<'l> Obd2<'l> {
    /// Fast init and start communication with the functional address 0x33.
    pub fn start(line: &'l mut KLine) -> Result<Obd2<'l>, Error> {
        line.log_meta("obd2: start communication");
        let answer = line.start_communication(OBD2_FUNCTIONAL, true)?;
        Ok(Obd2 {
            ecu: answer.source,
            key_bytes: answer.data[1..].to_vec(),
            line,
            stopped: false,
        })
    }

    pub fn line(&mut self) -> &mut KLine {
        self.line
    }

    /// Mode 01 for one PID: the data bytes after `41 pid`.
    pub fn read_pid_raw(&mut self, pid: u8) -> Result<Vec<u8>, Error> {
        let a = self.line.request(OBD2_FUNCTIONAL, true, &[0x01, pid])?;
        match a.data.as_slice() {
            [0x41, p, rest @ ..] if *p == pid => Ok(rest.to_vec()),
            _ => Err(Error::Unexpected(format!(
                "answer to mode 01 PID {pid:02X}: {}",
                hex(&a.data)
            ))),
        }
    }

    /// Mode 01 for a PID of the table, decoded.
    pub fn read(&mut self, pid: u8) -> Result<Reading, Error> {
        let def = pid_def(pid)
            .ok_or_else(|| Error::Unexpected(format!("PID {pid:02X} is not in the table")))?;
        let data = self.read_pid_raw(pid)?;
        decode_pid(pid, &data).ok_or_else(|| {
            Error::Unexpected(format!(
                "{}: {} data bytes, expected {}",
                def.name,
                data.len(),
                def.len
            ))
        })
    }

    /// One reading per PID; a failing PID does not stop the others.
    pub fn snapshot(&mut self, pids: &[u8]) -> Vec<(u8, Result<Reading, Error>)> {
        pids.iter().map(|p| (*p, self.read(*p))).collect()
    }

    /// Supported PIDs: walks the bitmaps 0x00, 0x20, 0x40, ... while the
    /// last bit says that the next bitmap exists.
    pub fn supported_pids(&mut self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        let mut base = 0u8;
        loop {
            let data = match self.read_pid_raw(base) {
                Ok(d) => d,
                // A later bitmap that does not answer ends the walk.
                Err(Error::NoAnswer | Error::Negative { .. }) if base != 0 => break,
                Err(e) => return Err(e),
            };
            let pids = parse_supported(base, &data).ok_or_else(|| {
                Error::Unexpected(format!("supported PIDs {base:02X}: {}", hex(&data)))
            })?;
            let next = base.checked_add(0x20);
            out.extend(&pids);
            match next {
                Some(n) if pids.contains(&n) => base = n,
                _ => break,
            }
        }
        Ok(out)
    }

    /// PID 0x01.
    pub fn mil_status(&mut self) -> Result<MilStatus, Error> {
        let data = self.read_pid_raw(0x01)?;
        parse_mil_status(&data)
            .ok_or_else(|| Error::Unexpected(format!("mode 01 PID 01: {}", hex(&data))))
    }

    fn dtcs(&mut self, mode: u8) -> Result<Vec<Dtc>, Error> {
        let first = self.line.request(OBD2_FUNCTIONAL, true, &[mode])?;
        let mut answers = vec![first];
        answers.extend(self.line.more_answers(100));
        if !answers
            .iter()
            .any(|t| t.data.first() == Some(&(mode + 0x40)))
        {
            return Err(Error::Unexpected(format!(
                "answer to mode {mode:02X}: {}",
                hex(&answers[0].data)
            )));
        }
        Ok(parse_dtc_answers(mode, &answers))
    }

    /// Mode 03: stored fault codes.
    pub fn stored_dtcs(&mut self) -> Result<Vec<Dtc>, Error> {
        self.dtcs(0x03)
    }

    /// Mode 07: pending fault codes.
    pub fn pending_dtcs(&mut self) -> Result<Vec<Dtc>, Error> {
        self.dtcs(0x07)
    }

    /// Mode 09 PID 02: the VIN.
    pub fn vin(&mut self) -> Result<Vin, Error> {
        let first = self.line.request(OBD2_FUNCTIONAL, true, &[0x09, 0x02])?;
        let mut answers = vec![first];
        answers.extend(self.line.more_answers(100));
        parse_vin_answers(&answers).ok_or_else(|| {
            Error::Unexpected(format!(
                "answer to mode 09 PID 02: {}",
                hex(&answers[0].data)
            ))
        })
    }

    /// Mode 04: clears the stored fault codes and the freeze frame. Only goes
    /// through the gate in read-and-clear mode; otherwise [`Error::Refused`]
    /// and the gate is latched.
    pub fn clear_dtcs(&mut self) -> Result<(), Error> {
        self.line
            .gate()
            .begin_clear("OBD-II clear (mode 04)")
            .map_err(Error::Refused)?;
        self.line.log_meta("obd2: clear (mode 04)");
        let r = self.line.request(OBD2_FUNCTIONAL, true, &[0x04]);
        self.line.gate().end_job();
        let a = r?;
        if a.data.first() != Some(&0x44) {
            return Err(Error::Unexpected(format!(
                "answer to mode 04: {}",
                hex(&a.data)
            )));
        }
        Ok(())
    }

    /// Stops the communication and reports the result.
    pub fn stop(mut self) -> Result<(), Error> {
        self.stopped = true;
        self.line.stop_communication(OBD2_FUNCTIONAL, true)
    }
}

impl Drop for Obd2<'_> {
    fn drop(&mut self) {
        if !self.stopped {
            let _ = self.line.stop_communication(OBD2_FUNCTIONAL, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tel(data: &[u8]) -> Telegram {
        Telegram {
            target: 0xF1,
            source: 0x11,
            data: data.to_vec(),
        }
    }

    fn value(pid: u8, data: &[u8]) -> f64 {
        decode_pid(pid, data).unwrap().value
    }

    #[test]
    fn rpm_vector() {
        // `41 0C 1A F8`: (0x1A * 256 + 0xF8) / 4 = 1726
        assert_eq!(value(0x0C, &[0x1A, 0xF8]), 1726.0);
        assert_eq!(
            decode_pid(0x0C, &[0x1A, 0xF8]).unwrap().to_string(),
            "Engine speed: 1726 rpm"
        );
    }

    #[test]
    fn pid_vectors() {
        // (pid, data, expected)
        for (pid, data, want) in [
            (0x04, &[0xFF][..], 100.0),
            (0x04, &[0x00], 0.0),
            (0x05, &[0x7B], 83.0),
            (0x05, &[0x00], -40.0),
            (0x06, &[0x80], 0.0),
            (0x06, &[0x00], -100.0),
            (0x07, &[0x90], 12.5),
            (0x08, &[0x80], 0.0),
            (0x09, &[0x70], -12.5),
            (0x0A, &[0x20], 96.0),
            (0x0B, &[0x63], 99.0),
            (0x0D, &[0x78], 120.0),
            (0x0E, &[0x80], 0.0),
            (0x0E, &[0x00], -64.0),
            (0x0F, &[0x3C], 20.0),
            (0x10, &[0x01, 0xF4], 5.0),
            (0x11, &[0x80], 128.0 * 100.0 / 255.0),
            (0x1F, &[0x01, 0x2C], 300.0),
            (0x21, &[0x00, 0x0A], 10.0),
            (0x2F, &[0xFF], 100.0),
            (0x33, &[0x65], 101.0),
            (0x42, &[0x38, 0x40], 14.4),
            (0x43, &[0x00, 0xFF], 100.0),
            (0x44, &[0x80, 0x00], 1.0),
            (0x45, &[0xFF], 100.0),
            (0x46, &[0x41], 25.0),
            (0x5C, &[0x82], 90.0),
            (0x5E, &[0x00, 0xC8], 10.0),
        ] {
            let got = value(pid, data);
            assert!((got - want).abs() < 1e-9, "PID {pid:02X}: {got} != {want}");
        }
    }

    #[test]
    fn table_has_unique_pids_and_plain_names() {
        let mut seen = std::collections::HashSet::new();
        for p in PIDS {
            assert!(seen.insert(p.id), "duplicate {:02X}", p.id);
            assert!(!p.name.is_empty());
            assert!(p.len == 1 || p.len == 2);
            // Enough zero bytes never panic.
            assert!(p.value(&vec![0; p.len]).is_some());
            assert!(p.value(&vec![0; p.len - 1]).is_none());
        }
        for needed in [
            0x04, 0x05, 0x06, 0x07, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x10, 0x11, 0x1F, 0x42, 0x46,
        ] {
            assert!(pid_def(needed).is_some(), "{needed:02X}");
        }
        for p in LIVE_PIDS {
            assert!(pid_def(*p).is_some());
        }
        assert!(pid_def(0xFE).is_none());
        assert!(decode_pid(0xFE, &[0]).is_none());
        // Too few bytes.
        assert!(decode_pid(0x0C, &[0x1A]).is_none());
        // More bytes than needed are fine.
        assert_eq!(value(0x0D, &[50, 0, 0]), 50.0);
        assert_eq!(
            format!("{:?}", pid_def(0x0C).unwrap()),
            "PidDef(0x0C Engine speed)"
        );
    }

    #[test]
    fn reading_display_trims_zeros() {
        let r = decode_pid(0x42, &[0x38, 0x40]).unwrap();
        assert_eq!(r.to_string(), "Control module voltage: 14.4 V");
        let r = decode_pid(0x44, &[0x80, 0x00]).unwrap();
        assert_eq!(r.to_string(), "Commanded air-fuel ratio (lambda): 1");
        let r = decode_pid(0x05, &[0x00]).unwrap();
        assert_eq!(r.to_string(), "Coolant temperature: -40 °C");
    }

    #[test]
    fn supported_bitmap() {
        // BE 1F A8 13: the example of the Wikipedia article.
        let pids = parse_supported(0x00, &[0xBE, 0x1F, 0xA8, 0x13]).unwrap();
        assert_eq!(
            pids,
            [
                0x01, 0x03, 0x04, 0x05, 0x06, 0x07, 0x0C, 0x0D, 0x0E, 0x0F, 0x10, 0x11, 0x13, 0x15,
                0x1C, 0x1F, 0x20
            ]
        );
        // Second bitmap: first bit is PID 0x21, last is PID 0x40.
        assert_eq!(
            parse_supported(0x20, &[0x80, 0x00, 0x00, 0x01]).unwrap(),
            [0x21, 0x40]
        );
        assert_eq!(
            parse_supported(0x00, &[0, 0, 0, 0]).unwrap(),
            Vec::<u8>::new()
        );
        assert_eq!(parse_supported(0x00, &[0xFF; 4]).unwrap().len(), 32);
        // Short data, and PIDs past 0xFF are dropped.
        assert!(parse_supported(0x00, &[0xFF; 3]).is_none());
        assert_eq!(parse_supported(0xE0, &[0xFF; 4]).unwrap().len(), 31);
    }

    #[test]
    fn mil_status() {
        let s = parse_mil_status(&[0x82, 0x07, 0xE5, 0x00]).unwrap();
        assert!(s.mil_on);
        assert_eq!(s.dtc_count, 2);
        let s = parse_mil_status(&[0x00, 0, 0, 0]).unwrap();
        assert!(!s.mil_on);
        assert_eq!(s.dtc_count, 0);
        assert!(parse_mil_status(&[0x82]).is_none());
        assert!(parse_mil_status(&[]).is_none());
    }

    #[test]
    fn dtc_decoding() {
        for (hi, lo, code) in [
            (0x03, 0x01, "P0301"),
            (0x01, 0x33, "P0133"),
            (0x00, 0x00, "P0000"),
            (0x21, 0x23, "P2123"),
            (0x31, 0x23, "P3123"),
            (0x41, 0x00, "C0100"),
            (0x5A, 0xBC, "C1ABC"),
            (0x92, 0x34, "B1234"),
            (0xC1, 0x00, "U0100"),
            (0xFF, 0xFF, "U3FFF"),
        ] {
            let d = Dtc::from_bytes(hi, lo);
            assert_eq!(d.code(), code);
            assert_eq!(d.to_string(), code);
            assert_eq!(Dtc::parse(code), Some(d));
            assert_eq!(d.to_bytes(), [hi, lo]);
        }
    }

    #[test]
    fn dtc_parse_rejects_garbage() {
        for s in [
            "", "P030", "P03011", "X0301", "P4301", "P03G1", "p 301", "P0+12",
        ] {
            assert_eq!(Dtc::parse(s), None, "{s:?}");
        }
        assert_eq!(Dtc::parse(" p0301 "), Some(Dtc(0x0301)));
    }

    #[test]
    fn dtc_answers_k_line_layout() {
        // 3 pairs per message, zero padded; two messages; a repeated code.
        let answers = [
            tel(&[0x43, 0x03, 0x01, 0x01, 0x33, 0x00, 0x00]),
            tel(&[0x43, 0xC1, 0x00, 0x03, 0x01, 0x00, 0x00]),
        ];
        let d = parse_dtc_answers(0x03, &answers);
        assert_eq!(
            d.iter().map(|d| d.code()).collect::<Vec<_>>(),
            ["P0301", "P0133", "U0100"]
        );
        // No faults: only padding.
        assert!(parse_dtc_answers(0x03, &[tel(&[0x43, 0, 0, 0, 0, 0, 0])]).is_empty());
        assert!(parse_dtc_answers(0x03, &[]).is_empty());
    }

    #[test]
    fn dtc_answers_with_count_byte_and_wrong_mode() {
        // CAN style: count byte first, odd payload.
        let d = parse_dtc_answers(0x07, &[tel(&[0x47, 0x02, 0x01, 0x33, 0x02, 0x22])]);
        assert_eq!(
            d.iter().map(|d| d.code()).collect::<Vec<_>>(),
            ["P0133", "P0222"]
        );
        // Answer of mode 03 when mode 07 was asked: ignored. Empty data too.
        assert!(parse_dtc_answers(0x07, &[tel(&[0x43, 0x01, 0x33, 0, 0, 0, 0])]).is_empty());
        assert!(parse_dtc_answers(0x07, &[tel(&[])]).is_empty());
    }

    #[test]
    fn vin_assembly() {
        let msgs = [
            tel(&[0x49, 0x02, 0x01, 0x00, 0x00, 0x00, b'W']),
            tel(&[0x49, 0x02, 0x03, b'1', b'2', b'3', b'4']),
            tel(&[0x49, 0x02, 0x02, b'B', b'M', b'0', b'0']),
            tel(&[0x49, 0x02, 0x05, b'6', b'7', b'8', b'9']),
            tel(&[0x49, 0x02, 0x04, b'5', b'A', b'B', b'C']),
        ];
        // Out of order on purpose.
        let vin = parse_vin_answers(&msgs).unwrap();
        assert_eq!(vin.reveal(), "WBM0012345ABC6789");
        assert_eq!(vin.reveal().len(), 17);
    }

    #[test]
    fn vin_single_answer_and_garbage() {
        let mut d = vec![0x49, 0x02, 0x01];
        d.extend_from_slice(b"ABCDEFGH123456789");
        let vin = parse_vin_answers(&[tel(&d)]).unwrap();
        assert_eq!(vin.reveal(), "ABCDEFGH123456789");
        assert!(parse_vin_answers(&[]).is_none());
        assert!(parse_vin_answers(&[tel(&[0x49, 0x02, 0x01, 0, 0, 0, 0])]).is_none());
        assert!(parse_vin_answers(&[tel(&[0x49, 0x00, 0xBE, 0x1F, 0xA8, 0x13])]).is_none());
        assert!(parse_vin_answers(&[tel(&[0x49])]).is_none());
    }

    #[test]
    fn vin_is_masked_by_default() {
        let vin = Vin::new("WBA00000012345678");
        assert_eq!(vin.to_string(), "*************5678");
        assert_eq!(format!("{vin:?}"), "Vin(*************5678)");
        assert_eq!(vin.masked().len(), 17);
        assert_eq!(vin.reveal(), "WBA00000012345678");
        assert!(!format!("{vin} {vin:?}").contains("WBA"));
    }

    #[test]
    fn vin_masking_edge_cases() {
        assert_eq!(mask_vin(""), "");
        assert_eq!(mask_vin("AB"), "**");
        assert_eq!(mask_vin("ABCD"), "****");
        assert_eq!(mask_vin("ABCDE"), "*BCDE");
        assert_eq!(mask_vin("ÄBCDEF"), "**CDEF");
    }
}
