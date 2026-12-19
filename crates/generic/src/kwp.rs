//! Plain KWP2000 (ISO 14230-3) access to any module by its address,
//! physical addressing, without an ECU description file.
//!
//! Everything a module sends back is kept as raw bytes. Which fault code
//! means what, and what the identification bytes contain, depends on the
//! maker and the module, and is not interpreted here.
//!
//! ASSUMED, not verified on a car (to be checked by `tools/generic_car_test.sh`):
//! - Modules that speak KWP2000 on the K-line answer a wake up pulse and
//!   start communication (0x81) addressed to them. Modules that only speak
//!   DS2 stay silent.
//! - Identification option bytes: 0x80 is the identification table of
//!   ISO 14230-3, 0x86 is tried as a second common one. Nothing is read
//!   out of the answers.
//! - Fault memory: `18 02 FF 00`, see [`FaultQuery`].
//! - The answer to 0x18 is `58 n (code hi, code lo, status) * n`.

use obd::tlog::hex;

use crate::kline::{Error, KLine};

/// Service 0x18, ReadDiagnosticTroubleCodesByStatus (ISO 14230-3):
/// `18 status group_hi group_lo`.
///
/// The default is `18 02 FF 00`: status 0x02 and group 0xFF00, "all groups".
/// Chosen because it is the form ISO 14230-3 gives for reading all stored
/// codes of all groups; the exact status byte is a guess that the car test
/// is meant to settle. The test script also tries status 0x00. If a module
/// refuses, the negative response code says which part it dislikes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultQuery {
    pub status: u8,
    pub group: u16,
}

impl Default for FaultQuery {
    fn default() -> Self {
        FaultQuery {
            status: 0x02,
            group: 0xFF00,
        }
    }
}

impl FaultQuery {
    pub fn request(self) -> Vec<u8> {
        let [hi, lo] = self.group.to_be_bytes();
        vec![0x18, self.status, hi, lo]
    }
}

/// One entry of a 0x18 answer, as the module sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultEntry {
    /// Two code bytes, high first. The meaning is the module's own.
    pub code: u16,
    pub status: u8,
}

impl FaultEntry {
    pub fn code_hex(&self) -> String {
        format!("{:04X}", self.code)
    }
}

/// Answer to 0x18. `raw` is always the full data of the answer, even when
/// it does not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Faults {
    pub request: Vec<u8>,
    pub raw: Vec<u8>,
    /// Count the module declared (second byte).
    pub declared: Option<u8>,
    /// Complete triplets found.
    pub entries: Vec<FaultEntry>,
    /// What did not fit the format, if anything.
    pub parse_error: Option<String>,
}

/// Parses the data of an answer to 0x18: `58 n (hi lo status) * n`. Never
/// fails: what does not fit is described in `parse_error`, complete triplets
/// are still returned.
pub fn parse_faults(request: &[u8], raw: &[u8]) -> Faults {
    let mut f = Faults {
        request: request.to_vec(),
        raw: raw.to_vec(),
        declared: None,
        entries: Vec::new(),
        parse_error: None,
    };
    let mut problems = Vec::new();
    match raw {
        [0x58, n, body @ ..] => {
            f.declared = Some(*n);
            f.entries = body
                .chunks_exact(3)
                .map(|t| FaultEntry {
                    code: u16::from_be_bytes([t[0], t[1]]),
                    status: t[2],
                })
                .collect();
            if body.len() % 3 != 0 {
                problems.push(format!(
                    "{} trailing byte(s) after the entries",
                    body.len() % 3
                ));
            }
            if usize::from(*n) != body.len() / 3 {
                problems.push(format!(
                    "declared {n} entries, found {} complete",
                    body.len() / 3
                ));
            }
        }
        [0x58] => problems.push("no count byte".to_string()),
        [] => problems.push("empty answer".to_string()),
        other => problems.push(format!("not a positive answer to 0x18: {}", hex(other))),
    }
    if !problems.is_empty() {
        f.parse_error = Some(problems.join("; "));
    }
    f
}

/// Answer to 0x21 or 0x22.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRead {
    pub request: Vec<u8>,
    /// Full data of the answer, service id first.
    pub response: Vec<u8>,
    /// What follows the echoed identifier. Everything after the service id
    /// when the identifier is not echoed.
    pub payload: Vec<u8>,
    pub id_echoed: bool,
}

fn raw_read(request: Vec<u8>, response: Vec<u8>, positive: u8) -> Result<RawRead, Error> {
    let id = &request[1..];
    if response.first() != Some(&positive) {
        return Err(Error::Unexpected(format!(
            "answer to {}: {}",
            hex(&request),
            hex(&response)
        )));
    }
    let echoed = response.len() > id.len() && &response[1..=id.len()] == id;
    let payload = if echoed {
        response[1 + id.len()..].to_vec()
    } else {
        response[1..].to_vec()
    };
    Ok(RawRead {
        request,
        response,
        payload,
        id_echoed: echoed,
    })
}

/// How a module answered the start communication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartResult {
    /// `C1 key1 key2`.
    Positive { key_bytes: Vec<u8> },
    /// The module is there but refuses (`7F 81 nrc`).
    Negative { nrc: u8 },
    /// An answer that is neither (data as received).
    Other(Vec<u8>),
}

/// How a module answered one identification request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentResult {
    /// Full data of the positive answer (`5A option ...`), uninterpreted.
    Data(Vec<u8>),
    Negative(u8),
    NoAnswer,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub option: u8,
    pub result: IdentResult,
}

/// A module that answered the scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundModule {
    pub address: u8,
    pub start: StartResult,
    pub idents: Vec<Ident>,
}

/// What a scan does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOptions {
    pub addresses: Vec<u8>,
    /// Answer timeout per request (ms).
    pub timeout_ms: i32,
    /// Option bytes for service 0x1A, tried in this order.
    pub ident_options: Vec<u8>,
}

impl Default for ScanOptions {
    /// 0x00 to 0xFF, without the tester address 0xF1 and the functional
    /// OBD-II address 0x33.
    fn default() -> Self {
        ScanOptions {
            addresses: (0x00..=0xFF)
                .filter(|a| *a != crate::kline::TESTER && *a != crate::kline::OBD2_FUNCTIONAL)
                .collect(),
            timeout_ms: 300,
            ident_options: vec![0x80, 0x86],
        }
    }
}

/// Reported to the progress callback after each address.
#[derive(Debug)]
pub struct Progress<'a> {
    /// Addresses done, including this one.
    pub done: usize,
    pub total: usize,
    pub address: u8,
    /// Set when this address answered.
    pub found: Option<&'a FoundModule>,
}

/// Looks for modules: for each address a wake up, start communication
/// (0x81), identification (0x1A with each option), stop communication
/// (0x82). Silent addresses are skipped after `timeout_ms`.
///
/// `progress` is called after each address and returns false to stop the
/// scan early (the modules found so far are returned). Three cable errors in
/// a row (no echo) abort with that error: nothing would answer anyway.
pub fn scan(
    line: &mut KLine,
    options: &ScanOptions,
    mut progress: impl FnMut(&Progress) -> bool,
) -> Result<Vec<FoundModule>, Error> {
    let saved = line.timing().timeout_ms;
    let r = scan_inner(line, options, &mut progress);
    line.set_timeout_ms(saved);
    r
}

fn scan_inner(
    line: &mut KLine,
    options: &ScanOptions,
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<Vec<FoundModule>, Error> {
    line.set_timeout_ms(options.timeout_ms);
    line.log_meta("scan");
    let mut found = Vec::new();
    let mut line_errors = 0;
    let total = options.addresses.len();
    for (i, &address) in options.addresses.iter().enumerate() {
        let module = match probe_address(line, address, options) {
            Ok(m) => {
                line_errors = 0;
                m
            }
            Err(Error::Line(msg)) => {
                line_errors += 1;
                if line_errors >= 3 {
                    return Err(Error::Line(msg));
                }
                None
            }
            Err(e @ (Error::Refused(_) | Error::Log(_) | Error::Open { .. })) => return Err(e),
            // Silence and noise: nothing there.
            Err(_) => {
                line_errors = 0;
                None
            }
        };
        let keep_going = progress(&Progress {
            done: i + 1,
            total,
            address,
            found: module.as_ref(),
        });
        if let Some(m) = module {
            found.push(m);
        }
        if !keep_going {
            break;
        }
    }
    Ok(found)
}

/// One address of the scan. `Ok(None)`: nobody there.
fn probe_address(
    line: &mut KLine,
    address: u8,
    options: &ScanOptions,
) -> Result<Option<FoundModule>, Error> {
    line.log_meta(&format!("scan address {address:02X}"));
    let start = match line.start_communication(address, false) {
        Ok(a) => StartResult::Positive {
            key_bytes: a.data[1..].to_vec(),
        },
        Err(Error::Negative { nrc, .. }) => StartResult::Negative { nrc },
        Err(Error::Unexpected(_)) => return Ok(None),
        Err(Error::NoAnswer) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut idents = Vec::new();
    if matches!(start, StartResult::Positive { .. }) {
        for &option in &options.ident_options {
            let result = match line.request(address, false, &[0x1A, option]) {
                Ok(a) => IdentResult::Data(a.data),
                Err(Error::Negative { nrc, .. }) => IdentResult::Negative(nrc),
                Err(Error::NoAnswer) => IdentResult::NoAnswer,
                Err(e @ (Error::Refused(_) | Error::Log(_))) => return Err(e),
                Err(e) => IdentResult::Failed(e.to_string()),
            };
            idents.push(Ident { option, result });
        }
        let _ = line.stop_communication(address, false);
    }
    Ok(Some(FoundModule {
        address,
        start,
        idents,
    }))
}

/// One KWP2000 session with a module. Stops communication when dropped.
pub struct Module<'l> {
    line: &'l mut KLine,
    pub address: u8,
    pub key_bytes: Vec<u8>,
    stopped: bool,
}

impl<'l> Module<'l> {
    /// Wake up and start communication with `address`.
    pub fn start(line: &'l mut KLine, address: u8) -> Result<Module<'l>, Error> {
        line.log_meta(&format!("kwp: start communication {address:02X}"));
        let answer = line.start_communication(address, false)?;
        Ok(Module {
            address,
            key_bytes: answer.data[1..].to_vec(),
            line,
            stopped: false,
        })
    }

    /// The line, for requests this type has no method for (they pass the gate).
    pub fn line(&mut self) -> &mut KLine {
        self.line
    }

    /// Service 0x1A with an identification option: the data of the answer.
    pub fn identify(&mut self, option: u8) -> Result<Vec<u8>, Error> {
        Ok(self
            .line
            .request(self.address, false, &[0x1A, option])?
            .data)
    }

    /// Service 0x3E, keeps the session alive.
    pub fn tester_present(&mut self) -> Result<(), Error> {
        self.line.request(self.address, false, &[0x3E])?;
        Ok(())
    }

    /// Service 0x18. A negative response is an error (the module said no);
    /// any other answer is returned, parsed as far as it fits.
    pub fn faults(&mut self, query: FaultQuery) -> Result<Faults, Error> {
        let request = query.request();
        let a = self.line.request(self.address, false, &request)?;
        Ok(parse_faults(&request, &a.data))
    }

    /// Service 0x14 with group FF00 (all): clears the fault memory. Only goes
    /// through the gate in read-and-clear mode, else [`Error::Refused`] and
    /// the gate is latched.
    pub fn clear_faults(&mut self) -> Result<(), Error> {
        self.line
            .gate()
            .begin_clear("KWP2000 clear (service 14)")
            .map_err(Error::Refused)?;
        self.line
            .log_meta(&format!("kwp: clear {:02X}", self.address));
        let r = self.line.request(self.address, false, &[0x14, 0xFF, 0x00]);
        self.line.gate().end_job();
        let a = r?;
        if a.data.first() != Some(&0x54) {
            return Err(Error::Unexpected(format!(
                "answer to 14 FF 00: {}",
                hex(&a.data)
            )));
        }
        Ok(())
    }

    /// Service 0x21 ReadDataByLocalIdentifier.
    pub fn read_local(&mut self, id: u8) -> Result<RawRead, Error> {
        let request = vec![0x21, id];
        let a = self.line.request(self.address, false, &request)?;
        raw_read(request, a.data, 0x61)
    }

    /// Service 0x22 ReadDataByCommonIdentifier.
    pub fn read_common(&mut self, id: u16) -> Result<RawRead, Error> {
        let [hi, lo] = id.to_be_bytes();
        let request = vec![0x22, hi, lo];
        let a = self.line.request(self.address, false, &request)?;
        raw_read(request, a.data, 0x62)
    }

    /// Stops the communication and reports the result.
    pub fn stop(mut self) -> Result<(), Error> {
        self.stopped = true;
        self.line.stop_communication(self.address, false)
    }
}

impl Drop for Module<'_> {
    fn drop(&mut self) {
        if !self.stopped {
            let _ = self.line.stop_communication(self.address, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_query_is_18_02_ff00() {
        assert_eq!(FaultQuery::default().request(), [0x18, 0x02, 0xFF, 0x00]);
        assert_eq!(
            FaultQuery {
                status: 0x00,
                group: 0x1234
            }
            .request(),
            [0x18, 0x00, 0x12, 0x34]
        );
    }

    #[test]
    fn faults_parse() {
        let f = parse_faults(&[0x18], &[0x58, 0x02, 0x2D, 0x2B, 0x20, 0x93, 0x45, 0xA0]);
        assert_eq!(f.parse_error, None);
        assert_eq!(f.declared, Some(2));
        assert_eq!(
            f.entries,
            [
                FaultEntry {
                    code: 0x2D2B,
                    status: 0x20
                },
                FaultEntry {
                    code: 0x9345,
                    status: 0xA0
                }
            ]
        );
        assert_eq!(f.entries[0].code_hex(), "2D2B");
        assert_eq!(f.raw.len(), 8);
        // No faults.
        let f = parse_faults(&[0x18], &[0x58, 0x00]);
        assert_eq!(
            (f.parse_error, f.entries.len(), f.declared),
            (None, 0, Some(0))
        );
    }

    #[test]
    fn faults_malformed_answers_keep_raw_and_never_fail() {
        // Count says 3, two triplets.
        let f = parse_faults(&[0x18], &[0x58, 0x03, 1, 2, 3, 4, 5, 6]);
        assert_eq!(f.entries.len(), 2);
        assert!(f.parse_error.as_deref().unwrap().contains("declared 3"));
        // Trailing bytes.
        let f = parse_faults(&[0x18], &[0x58, 0x01, 1, 2, 3, 9, 9]);
        assert_eq!(f.entries.len(), 1);
        assert!(f.parse_error.as_deref().unwrap().contains("2 trailing"));
        // Count and trailing bytes both wrong.
        let f = parse_faults(&[0x18], &[0x58, 0x05, 1, 2]);
        assert!(f.entries.is_empty());
        let e = f.parse_error.unwrap();
        assert!(e.contains("trailing") && e.contains("declared 5"));
        // Other service, no count byte, nothing.
        let f = parse_faults(&[0x18], &[0x59, 0x01]);
        assert!(f.parse_error.unwrap().contains("not a positive answer"));
        assert_eq!(f.raw, [0x59, 0x01]);
        assert_eq!(
            parse_faults(&[0x18], &[0x58]).parse_error.as_deref(),
            Some("no count byte")
        );
        assert_eq!(
            parse_faults(&[0x18], &[]).parse_error.as_deref(),
            Some("empty answer")
        );
    }

    #[test]
    fn raw_read_echo() {
        let r = raw_read(vec![0x21, 0x05], vec![0x61, 0x05, 0xAA, 0xBB], 0x61).unwrap();
        assert!(r.id_echoed);
        assert_eq!(r.payload, [0xAA, 0xBB]);
        let r = raw_read(vec![0x22, 0xF1, 0x90], vec![0x62, 0xF1, 0x90, 0x01], 0x62).unwrap();
        assert!(r.id_echoed);
        assert_eq!(r.payload, [0x01]);
        // Identifier not echoed: everything after the service id.
        let r = raw_read(vec![0x21, 0x05], vec![0x61, 0x06, 0xAA], 0x61).unwrap();
        assert!(!r.id_echoed);
        assert_eq!(r.payload, [0x06, 0xAA]);
        // Echo only, no payload; and too short to echo.
        assert!(
            raw_read(vec![0x21, 0x05], vec![0x61, 0x05], 0x61)
                .unwrap()
                .payload
                .is_empty()
        );
        assert!(
            !raw_read(vec![0x22, 0xF1, 0x90], vec![0x62, 0xF1], 0x62)
                .unwrap()
                .id_echoed
        );
        // Wrong service id.
        assert!(matches!(
            raw_read(vec![0x21, 0x05], vec![0x62, 0x05], 0x61),
            Err(Error::Unexpected(_))
        ));
        assert!(matches!(
            raw_read(vec![0x21, 0x05], vec![], 0x61),
            Err(Error::Unexpected(_))
        ));
    }

    #[test]
    fn default_scan_range() {
        let o = ScanOptions::default();
        assert_eq!(o.addresses.len(), 254);
        assert!(!o.addresses.contains(&0xF1) && !o.addresses.contains(&0x33));
        assert_eq!((o.addresses[0], *o.addresses.last().unwrap()), (0x00, 0xFF));
        assert_eq!(o.ident_options, [0x80, 0x86]);
    }
}
