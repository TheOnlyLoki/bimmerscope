//! Telegram log (`.tlog`): what the K-line interface writes while it talks to
//! a car, and what the replay tests read back.
//!
//! # Format, version 1
//!
//! Plain text, one entry per line, UTF-8:
//!
//! ```text
//! # bimmerscope telegram log v1        first line, required
//! ; free comment                       ignored (`; bimmerscope test fixture` marks committed fixtures)
//! # job: D_MOTOR IDENT                 meta line (no time stamp); `job:` = sgbd, job, arguments
//! [  1000.012] Port /dev/ttyUSB0 opened
//! [  1000.050] CommParameter: 10F 1C200 4B0 0 14 2 1388 1
//! [  1000.051] Line: concept=010F baud=115200 bits=8 parity=none dtr=1 rts=0
//! [  1000.060] Answer length: 0000 0000
//! [  1000.061] Repeats: 1
//! [  1000.100] Request: 82 12 F1 1A 80          what the job handed to `transmit_data`
//! [  1000.102] Send: 82 12 F1 1A 80 1F          bytes written to the cable (with checksum)
//! [  1000.103] Echo: 82 12 F1 1A 80 1F          the cable's echo of them
//! [  1000.133] Resp: 87 F1 12 5A 80 00 01 02 03 04 xx    one telegram of the ECU
//! [  1000.134] Result: 87 F1 12 5A 80 ...       what `transmit_data` returned
//! [  1000.134] Result: error EDIABAS_IFH_0009   or the error
//! ```
//!
//! The time stamp is milliseconds (3 decimals, so microseconds) of the
//! link clock, which starts at 0 when the port opens (`Port ... opened`). A
//! new `Port` line starts a new session with a new clock.
//!
//! Direction: `Send` = tx, `Echo` and `Resp` = rx. The time of a `Send` is the
//! time of the write; the time of `Echo`/`Resp` is when the interface had the
//! whole telegram, so the delay between them is the ECU's answer time.
//! Other rx lines: `Head:` (4 bytes with an invalid header), `*** Rec:` (head of
//! a telegram whose tail never came, stamped with the arrival of the head).
//! `*** ...`, `NR78(..)` and `NR21/23` lines are diagnostics of the
//! interface. All other lines are informational and ignored by the replay.
//!
//! Not logged: idle telegrams (tester present) of the comm thread, and bytes
//! the interface never read. Frequent mode (`Send Frequent:`) is logged but
//! not replayable.
//!
//! The log may contain the VIN: IDENT answers carry it. Do not publish
//! real logs.

use std::collections::HashMap;

use crate::link::Parity;

/// First line of every log.
pub const HEADER: &str = "# bimmerscope telegram log v1";
/// Comment line that marks the committed, synthetic test fixtures.
pub const FIXTURE_MARK: &str = "; bimmerscope test fixture";

/// `Line:` entry: serial port setup after a `CommParameter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineCfg {
    pub concept: u32,
    pub baud: u32,
    pub bits: u8,
    pub parity: Parity,
    pub dtr: bool,
    pub rts: bool,
}

/// `# job:` meta line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub sgbd: String,
    pub job: String,
    pub args: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ev {
    Job(Job),
    /// Other `#` line.
    Meta,
    Port(String),
    CommParameter(Vec<u32>),
    Line(LineCfg),
    AnswerLen([i16; 2]),
    Repeats(u32),
    FastInit,
    Request(Vec<u8>),
    Send(Vec<u8>),
    Echo(Vec<u8>),
    Resp(Vec<u8>),
    /// Invalid header bytes (rx).
    Head(Vec<u8>),
    /// Head of a telegram without tail (rx).
    PartialRec(Vec<u8>),
    /// Ok: response bytes, Err: error code name.
    Result(Result<Vec<u8>, String>),
    /// Frequent mode traffic (not replayable).
    Frequent,
    /// `***`, `NR78`, `NR21/23` lines.
    Diag,
    Info,
}

impl Ev {
    /// Bytes received from the cable.
    pub fn rx_bytes(&self) -> Option<&[u8]> {
        match self {
            Ev::Echo(b) | Ev::Resp(b) | Ev::Head(b) | Ev::PartialRec(b) => Some(b),
            _ => None,
        }
    }
}

/// One log entry. `text` is the line without time stamp.
#[derive(Debug, Clone, PartialEq)]
pub struct Rec {
    /// µs of the link clock; 0 for meta lines.
    pub ts_us: u64,
    pub ev: Ev,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct Tlog {
    pub records: Vec<Rec>,
    /// Has the `; bimmerscope test fixture` comment.
    pub fixture: bool,
}

pub fn hex(bytes: &[u8]) -> String {
    let v: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
    v.join(" ")
}

fn parse_hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    s.split_whitespace()
        .map(|t| {
            if t.len() == 2 {
                u8::from_str_radix(t, 16).map_err(|_| format!("bad hex byte '{t}'"))
            } else {
                Err(format!("bad hex byte '{t}'"))
            }
        })
        .collect()
}

fn parse_line_cfg(s: &str) -> Result<LineCfg, String> {
    let kv: HashMap<&str, &str> = s
        .split_whitespace()
        .filter_map(|t| t.split_once('='))
        .collect();
    let get = |k: &str| kv.get(k).copied().ok_or_else(|| format!("'{k}' missing"));
    let num = |k: &str| -> Result<u32, String> {
        get(k)?.parse().map_err(|_| format!("bad number for '{k}'"))
    };
    Ok(LineCfg {
        concept: u32::from_str_radix(get("concept")?, 16).map_err(|_| "bad concept")?,
        baud: num("baud")?,
        bits: num("bits")? as u8,
        parity: Parity::from_name(get("parity")?).ok_or("bad parity")?,
        dtr: num("dtr")? != 0,
        rts: num("rts")? != 0,
    })
}

/// Parses the text after the time stamp.
fn parse_event(text: &str) -> Result<Ev, String> {
    if let Some(name) = text
        .strip_prefix("Port ")
        .and_then(|r| r.strip_suffix(" opened"))
    {
        return Ok(Ev::Port(name.to_string()));
    }
    if text == "Fast init" {
        return Ok(Ev::FastInit);
    }
    if text.starts_with("Send Frequent:") || text.starts_with("Frequent:") {
        return Ok(Ev::Frequent);
    }
    if let Some(rest) = text.strip_prefix("CommParameter:") {
        let v: Result<Vec<u32>, _> = rest
            .split_whitespace()
            .map(|t| u32::from_str_radix(t, 16).map_err(|_| format!("bad parameter '{t}'")))
            .collect();
        return Ok(Ev::CommParameter(v?));
    }
    if let Some(rest) = text.strip_prefix("Line:") {
        return Ok(Ev::Line(parse_line_cfg(rest)?));
    }
    if let Some(rest) = text.strip_prefix("Answer length:") {
        let v: Result<Vec<i16>, _> = rest
            .split_whitespace()
            .map(|t| {
                u16::from_str_radix(t, 16)
                    .map(|v| v as i16)
                    .map_err(|_| format!("bad length '{t}'"))
            })
            .collect();
        return match v?.as_slice() {
            [a, b] => Ok(Ev::AnswerLen([*a, *b])),
            _ => Err("answer length needs 2 values".into()),
        };
    }
    if let Some(rest) = text.strip_prefix("Repeats:") {
        return rest
            .trim()
            .parse()
            .map(Ev::Repeats)
            .map_err(|_| "bad repeat count".to_string());
    }
    if let Some(rest) = text.strip_prefix("Request:") {
        return Ok(Ev::Request(parse_hex_bytes(rest)?));
    }
    if let Some(rest) = text.strip_prefix("Send:") {
        return Ok(Ev::Send(parse_hex_bytes(rest)?));
    }
    if let Some(rest) = text.strip_prefix("Echo:") {
        return Ok(Ev::Echo(parse_hex_bytes(rest)?));
    }
    if let Some(rest) = text.strip_prefix("Resp:") {
        return Ok(Ev::Resp(parse_hex_bytes(rest)?));
    }
    if let Some(rest) = text.strip_prefix("Head:") {
        return Ok(Ev::Head(parse_hex_bytes(rest)?));
    }
    if let Some(rest) = text.strip_prefix("*** Rec:") {
        return Ok(Ev::PartialRec(parse_hex_bytes(rest)?));
    }
    if let Some(rest) = text.strip_prefix("Result:") {
        let rest = rest.trim();
        return Ok(Ev::Result(match rest.strip_prefix("error ") {
            Some(e) => Err(e.trim().to_string()),
            None => Ok(parse_hex_bytes(rest)?),
        }));
    }
    if text.starts_with("***") || text.starts_with("NR78(") || text.starts_with("NR21/23") {
        return Ok(Ev::Diag);
    }
    Ok(Ev::Info)
}

/// `[  123.456] text` to (µs, text).
fn split_time(line: &str) -> Option<(u64, &str)> {
    let rest = line.strip_prefix('[')?;
    let (ts, text) = rest.split_once(']')?;
    let ms: f64 = ts.trim().parse().ok()?;
    if !ms.is_finite() || ms < 0.0 {
        return None;
    }
    Some(((ms * 1000.0).round() as u64, text.trim()))
}

fn parse_job(text: &str) -> Option<Job> {
    let rest = text.strip_prefix("job:")?.trim();
    let (sgbd, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let rest = rest.trim_start();
    let (job, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    if sgbd.is_empty() || job.is_empty() {
        return None;
    }
    Some(Job {
        sgbd: sgbd.to_string(),
        job: job.to_string(),
        args: args.trim().to_string(),
    })
}

impl Tlog {
    /// Parses a log. The first line (comments aside) must be the version
    /// header. Entries of known kinds with a broken payload are errors;
    /// unknown lines are kept as informational.
    pub fn parse(text: &str) -> Result<Tlog, String> {
        let mut log = Tlog::default();
        let mut header = false;
        for (n, raw) in text.lines().enumerate() {
            let line = raw.trim_end();
            let err = |m: String| format!("line {}: {m}", n + 1);
            if line.trim().is_empty() {
                continue;
            }
            if let Some(c) = line.strip_prefix(';') {
                if line == FIXTURE_MARK || c.trim() == "bimmerscope test fixture" {
                    log.fixture = true;
                }
                continue;
            }
            if !header {
                if line.trim() != HEADER {
                    return Err(err(format!(
                        "not a bimmerscope telegram log (first line must be '{HEADER}')"
                    )));
                }
                header = true;
                continue;
            }
            if let Some(meta) = line.strip_prefix('#') {
                let meta = meta.trim();
                let ev = match parse_job(meta) {
                    Some(job) => Ev::Job(job),
                    None => Ev::Meta,
                };
                log.records.push(Rec {
                    ts_us: 0,
                    ev,
                    text: meta.to_string(),
                });
                continue;
            }
            let Some((ts_us, text)) = split_time(line) else {
                return Err(err(format!("no time stamp: '{line}'")));
            };
            let ev = parse_event(text).map_err(|m| err(format!("{m} in '{text}'")))?;
            log.records.push(Rec {
                ts_us,
                ev,
                text: text.to_string(),
            });
        }
        if !header {
            return Err(format!("empty file (expected '{HEADER}')"));
        }
        Ok(log)
    }

    /// Parses the lines of a live log (`ObdInterface::log_handle`). An empty
    /// log is an empty `Tlog`.
    pub fn from_lines(lines: &[String]) -> Result<Tlog, String> {
        if lines.is_empty() {
            return Ok(Tlog::default());
        }
        Tlog::parse(&lines.join("\n"))
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.records
            .iter()
            .filter_map(|r| match &r.ev {
                Ev::Job(j) => Some(j.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn has_frequent(&self) -> bool {
        self.records.iter().any(|r| r.ev == Ev::Frequent)
    }

    pub fn request_count(&self) -> usize {
        self.records
            .iter()
            .filter(|r| matches!(r.ev, Ev::Request(_)))
            .count()
    }
}

/// Converts a log into an EdiabasLib `.sim` file (see `best::sim`): every
/// request with an answer becomes a request/response pair, so the TUI
/// can replay the session with `--sim`. Several different answers to one
/// request are kept in order (the sim file returns them in turn); identical
/// repeats are dropped. Requests without answer (timeouts) are left out, so
/// the sim reports "no answer" for them.
pub fn to_sim(log: &Tlog) -> String {
    let mut pairs: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    let mut open: Option<&[u8]> = None;
    let mut skipped = 0;
    for rec in &log.records {
        match &rec.ev {
            Ev::Request(req) => open = Some(req),
            Ev::Result(res) => {
                let req = open.take();
                match (req, res) {
                    (Some(req), Ok(resp)) if !req.is_empty() && !resp.is_empty() => {
                        match pairs.iter_mut().find(|(r, _)| r == req) {
                            Some((_, resps)) => {
                                if !resps.contains(resp) {
                                    resps.push(resp.clone());
                                }
                            }
                            None => pairs.push((req.to_vec(), vec![resp.clone()])),
                        }
                    }
                    _ => skipped += 1,
                }
            }
            _ => {}
        }
    }
    let comma = |b: &[u8]| {
        let v: Vec<String> = b.iter().map(|x| format!("{x:02X}")).collect();
        v.join(",")
    };
    let mut request = String::from("[REQUEST]\n");
    let mut response = String::from("[RESPONSE]\n");
    for (req, resps) in &pairs {
        let key: String = req.iter().map(|b| format!("{b:02X}")).collect();
        for (i, resp) in resps.iter().enumerate() {
            request.push_str(&format!("{key}_{i}={}\n", comma(req)));
            response.push_str(&format!("{key}_{i}={}\n", comma(resp)));
        }
    }
    format!(
        "; made by tlog_to_sim from a bimmerscope telegram log\n\
         ; {} request(s) with answer, {skipped} without answer left out\n\n\
         [POWERSUPPLY]\nUBatt=12000\n\n[IGNITION]\nIgnition=12000\n\n{request}\n{response}",
        pairs.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# bimmerscope telegram log v1\n\
        ; bimmerscope test fixture\n\
        # job: D_MOTOR IDENT  \n\
        [     1.000] Port x opened\n\
        [     1.500] CommParameter: 10F 1C200 4B0\n\
        [     1.600] Line: concept=010F baud=115200 bits=8 parity=even dtr=1 rts=0\n\
        [     1.700] Answer length: FFFF 0000\n\
        [     2.000] Request: 82 12 F1 1A 80\n\
        [     2.100] Send: 82 12 F1 1A 80 1F\n\
        [     2.200] Echo: 82 12 F1 1A 80 1F\n\
        [    30.250] Resp: 83 F1 12 5A 80 00 BE\n\
        [    30.300] Result: 83 F1 12 5A 80 00 BE\n\
        [    31.000] Request: 82 12 F1 1A 81\n\
        [    80.000] Result: error EDIABAS_IFH_0009\n\
        [    80.100] *** No header received\n\
        [    80.200] something new\n";

    #[test]
    fn parses_all_kinds() {
        let log = Tlog::parse(SAMPLE).unwrap();
        assert!(log.fixture);
        assert_eq!(
            log.jobs(),
            vec![Job {
                sgbd: "D_MOTOR".into(),
                job: "IDENT".into(),
                args: String::new()
            }]
        );
        let evs: Vec<&Ev> = log.records.iter().map(|r| &r.ev).collect();
        assert_eq!(evs[1], &Ev::Port("x".into()));
        assert_eq!(evs[2], &Ev::CommParameter(vec![0x10F, 0x1C200, 0x4B0]));
        assert_eq!(
            evs[3],
            &Ev::Line(LineCfg {
                concept: 0x10F,
                baud: 115200,
                bits: 8,
                parity: Parity::Even,
                dtr: true,
                rts: false
            })
        );
        assert_eq!(evs[4], &Ev::AnswerLen([-1, 0]));
        assert_eq!(log.records[8].ts_us, 30_250);
        assert_eq!(
            evs[9],
            &Ev::Result(Ok(vec![0x83, 0xF1, 0x12, 0x5A, 0x80, 0x00, 0xBE]))
        );
        assert_eq!(evs[11], &Ev::Result(Err("EDIABAS_IFH_0009".into())));
        assert_eq!(evs[12], &Ev::Diag);
        assert_eq!(evs[13], &Ev::Info);
        assert_eq!(log.request_count(), 2);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(Tlog::parse("").is_err());
        assert!(Tlog::parse("[ 1.0] Send: 01\n").is_err());
        assert!(Tlog::parse("# bimmerscope telegram log v2\n").is_err());
        let e = Tlog::parse("# bimmerscope telegram log v1\n[ 1.0] Send: 0G\n").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        assert!(Tlog::parse("# bimmerscope telegram log v1\nSend: 01\n").is_err());
    }

    #[test]
    fn sim_file_answers_requests() {
        let log = Tlog::parse(SAMPLE).unwrap();
        let text = to_sim(&log);
        let mut sim = best::sim::SimFile::parse(&text);
        assert!(sim.file_valid(), "{text}");
        assert_eq!(
            sim.get_response(&[0x82, 0x12, 0xF1, 0x1A, 0x80], None, None),
            Some(vec![0x83, 0xF1, 0x12, 0x5A, 0x80, 0x00, 0xBE])
        );
        // the request without answer is not in the file
        assert_eq!(
            sim.get_response(&[0x82, 0x12, 0xF1, 0x1A, 0x81], None, None),
            None
        );
    }

    #[test]
    fn sim_keeps_different_answers_in_order() {
        let text = "# bimmerscope telegram log v1\n\
            [ 1.0] Request: 01 02\n[ 1.1] Result: AA\n\
            [ 2.0] Request: 01 02\n[ 2.1] Result: AA\n\
            [ 3.0] Request: 01 02\n[ 3.1] Result: BB\n";
        let sim_text = to_sim(&Tlog::parse(text).unwrap());
        let mut sim = best::sim::SimFile::parse(&sim_text);
        assert!(sim.file_valid());
        let r = |s: &mut best::sim::SimFile| s.get_response(&[1, 2], None, None);
        assert_eq!(r(&mut sim), Some(vec![0xAA]));
        assert_eq!(r(&mut sim), Some(vec![0xBB]));
        assert_eq!(r(&mut sim), Some(vec![0xAA]));
    }
}
