//! K-line session: one cable, ISO 14230 framing at 10400 baud, fast init,
//! the safety gate in front of every telegram, and the telegram log.
//!
//! Built on `obd::core::ObdCore`: the framing, the echo of the cable, the
//! checksum and the response timeouts (including NR 0x78 response pending)
//! are the ones of the SGBD path (`TransKwp2000Bmw`, concept 0x010C, port of
//! EdiabasLib). This module only adds the session on top: wake up, request,
//! stop. The 0x010C comm parameters are set from [`Timing`]; the interface's
//! own start communication and tester present telegrams stay off (length 0),
//! so every byte that goes to the car is built here and passes the gate.
//!
//! ASSUMED, not verified on a car:
//! - Headers with format byte (`0x80`/`0xC0` + length), target and source,
//!   as ISO 14230-4 requires for OBD-II and as BMW-FAST frames them. ECUs
//!   that answer with the short header forms (key bytes without address
//!   bytes) are not understood by the transport.
//! - A plain K+DCAN cable echoes every byte, DTR/RTS off, switch on K.
//! - The timing defaults of [`Timing`] follow ISO 14230-2 (P2, P3, P4).

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use best::ErrorCode;
use best::telegram::TRANS_BUFFER_SIZE;
use diag::Gate;
use obd::core::ObdCore;
use obd::link::{SerialLink, SerialPortLink};
use obd::tlog;

pub use diag::gate::OBD2_FUNCTIONAL;

/// Source address of the tester (ISO 14230-4, OBD-II).
pub const TESTER: u8 = 0xF1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot open {port}: {source}")]
    Open { port: String, source: io::Error },
    /// The safety gate stopped the telegram. Nothing was sent.
    #[error("refused by the safety gate: {0}")]
    Refused(String),
    /// Timeout: nothing, or no complete telegram, came back.
    #[error("no answer")]
    NoAnswer,
    /// Cable, echo or interface problem (not the ECU's fault).
    #[error("cable or line problem: {0}")]
    Line(String),
    /// The ECU answered `7F sid nrc`. `raw` is the data of that answer.
    #[error("negative response to service {sid:#04X}: {} ({nrc:#04X})", nrc_name(.nrc))]
    Negative { sid: u8, nrc: u8, raw: Vec<u8> },
    /// An answer that does not look like the request, or is cut short.
    #[error("unexpected answer: {0}")]
    Unexpected(String),
    #[error("telegram log: {0}")]
    Log(io::Error),
}

/// Name of a KWP2000 negative response code (ISO 14230-3), for messages.
pub fn nrc_name(nrc: &u8) -> &'static str {
    match nrc {
        0x10 => "general reject",
        0x11 => "service not supported",
        0x12 => "sub-function not supported or invalid format",
        0x21 => "busy, repeat request",
        0x22 => "conditions not correct or request sequence error",
        0x23 => "routine not complete",
        0x31 => "request out of range",
        0x33 => "security access denied",
        0x35 => "invalid key",
        0x36 => "exceeded number of attempts",
        0x37 => "required time delay not expired",
        0x78 => "response pending",
        _ => "unknown code",
    }
}

fn map_transport(e: ErrorCode) -> Error {
    match e {
        ErrorCode::EDIABAS_IFH_0009 | ErrorCode::EDIABAS_IFH_0010 => Error::NoAnswer,
        ErrorCode::EDIABAS_IFH_0003 => Error::Line(
            "no echo or a wrong echo from the cable (K/D-CAN switch on K? ignition on?)".into(),
        ),
        other => Error::Line(format!("{other:?}")),
    }
}

/// Timing of the K-line. Times in ms.
///
/// ASSUMED: the defaults follow ISO 14230-2 (P2 answer time, P3 time between
/// an answer and the next request, P4 time between request bytes) with a
/// margin. Not tuned on a car.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timing {
    pub baud: u32,
    /// Wait for the first byte of an answer (P2 max is 50 ms for OBD-II).
    pub timeout_ms: i32,
    /// Quiet time after an answer before the next request (P3 min 55 ms).
    pub regen_ms: i32,
    /// Wait for the rest of a telegram once it has started (P1 max 20 ms).
    pub tel_end_ms: i32,
    /// Time between the bytes of a request (P4 min 5 ms).
    pub interbyte_ms: i32,
    /// Wait after a response pending (0x78) answer (P2* max 5000 ms).
    pub pending_timeout_ms: i32,
    /// How many response pending answers are waited for.
    pub pending_retries: i32,
    /// Idle line before a wake up pulse.
    pub init_idle_ms: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            baud: 10400,
            timeout_ms: 500,
            regen_ms: 55,
            tel_end_ms: 50,
            interbyte_ms: 5,
            pending_timeout_ms: 5000,
            pending_retries: 10,
            init_idle_ms: 200,
        }
    }
}

impl Timing {
    /// Comm parameters for concept 0x010C (KWP2000 BMW), the K-line concept of
    /// the interface: 10400 baud 8N1. Layout as in the SGBD path: concept,
    /// baud, answer timeout, regeneration time, telegram end timeout,
    /// interbyte time, NR78 retries, NR78 timeout, tester present time and
    /// telegram (none), start communication telegram (none), checksum flags.
    /// Checksum flag 1: the interface computes and checks the checksum.
    pub fn comm_parameter(&self) -> Vec<u32> {
        let mut p = vec![0u32; 34];
        p[0] = 0x010C;
        p[1] = self.baud;
        p[2] = self.timeout_ms as u32;
        p[3] = self.regen_ms as u32;
        p[4] = self.tel_end_ms as u32;
        p[5] = self.interbyte_ms as u32;
        p[6] = self.pending_retries as u32;
        p[7] = self.pending_timeout_ms as u32;
        // p[8] tester present time, p[9] its length: 0, none.
        // p[21] start communication length: 0, none.
        p[33] = 1;
        p
    }
}

/// One telegram with the framing taken off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Telegram {
    pub target: u8,
    pub source: u8,
    /// Service id first.
    pub data: Vec<u8>,
}

/// Request telegram without checksum: format byte (functional addressing
/// `0xC0`, physical `0x80`, plus the length when it is below 64), target,
/// tester, optional length byte, data.
pub fn build_request(target: u8, functional: bool, data: &[u8]) -> Vec<u8> {
    let kind = if functional { 0xC0 } else { 0x80 };
    let mut tel = Vec::with_capacity(data.len() + 4);
    if data.len() < 0x40 {
        tel.push(kind | data.len() as u8);
        tel.extend_from_slice(&[target, TESTER]);
    } else {
        tel.push(kind);
        tel.extend_from_slice(&[target, TESTER, data.len() as u8]);
    }
    tel.extend_from_slice(data);
    tel
}

/// Takes the framing off an answer (with or without the checksum byte).
pub fn parse_telegram(raw: &[u8]) -> Result<Telegram, Error> {
    let short = || Error::Unexpected(format!("telegram too short: {}", obd::tlog::hex(raw)));
    if raw.len() < 4 {
        return Err(short());
    }
    let (mut start, mut len) = (3, (raw[0] & 0x3F) as usize);
    if len == 0 {
        len = raw[3] as usize;
        start = 4;
        if len == 0 {
            len = ((*raw.get(4).ok_or_else(short)? as usize) << 8)
                + *raw.get(5).ok_or_else(short)? as usize;
            start = 6;
        }
    }
    let data = raw.get(start..start + len).ok_or_else(short)?;
    if data.is_empty() {
        return Err(Error::Unexpected("telegram without data".into()));
    }
    Ok(Telegram {
        target: raw[1],
        source: raw[2],
        data: data.to_vec(),
    })
}

/// `Some((sid, nrc))` for a negative response `7F sid nrc`.
pub fn negative(data: &[u8]) -> Option<(u8, u8)> {
    match data {
        [0x7F, sid, nrc] => Some((*sid, *nrc)),
        _ => None,
    }
}

struct TlogSink {
    out: BufWriter<File>,
    header_written: bool,
}

/// One cable, one K-line session at a time.
pub struct KLine {
    core: ObdCore,
    gate: Gate,
    timing: Timing,
    sink: Option<TlogSink>,
}

impl KLine {
    /// Opens the serial port (`/dev/ttyUSB0`, `COM3`, ...).
    pub fn open(port: &str, gate: Gate, timing: Timing) -> Result<KLine, Error> {
        let link = SerialPortLink::open(port).map_err(|source| Error::Open {
            port: port.to_string(),
            source,
        })?;
        KLine::with_link(Box::new(link), port, gate, timing)
    }

    /// Session on a given link (a simulation in tests). `label` goes to the
    /// telegram log as the port name.
    pub fn with_link(
        link: Box<dyn SerialLink>,
        label: &str,
        gate: Gate,
        timing: Timing,
    ) -> Result<KLine, Error> {
        let mut core = ObdCore::new();
        core.link = Some(link);
        core.log_str(&format!("Port {label} opened"));
        core.comm_par = Some(timing.comm_parameter());
        core.apply_comm_parameter().map_err(map_transport)?;
        Ok(KLine {
            core,
            gate,
            timing,
            sink: None,
        })
    }

    /// Writes the telegram log (`.tlog`, format in `obd::tlog`) to `path`,
    /// after each request. The log can contain the VIN: keep it private.
    pub fn set_tlog(&mut self, path: &Path) -> Result<(), Error> {
        let file = File::create(path).map_err(Error::Log)?;
        self.sink = Some(TlogSink {
            out: BufWriter::new(file),
            header_written: false,
        });
        self.flush_log()
    }

    /// Adds a `# text` line to the telegram log.
    pub fn log_meta(&mut self, text: &str) {
        self.core.log_meta(text);
        let _ = self.flush_log();
    }

    /// Moves the new telegram log lines to the file, if there is one.
    pub fn flush_log(&mut self) -> Result<(), Error> {
        let Some(sink) = self.sink.as_mut() else {
            return Ok(());
        };
        let lines = {
            let mut log = self.core.log.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *log)
        };
        for line in lines {
            if line == tlog::HEADER {
                if sink.header_written {
                    continue;
                }
                sink.header_written = true;
            }
            writeln!(sink.out, "{line}").map_err(Error::Log)?;
        }
        sink.out.flush().map_err(Error::Log)
    }

    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    pub fn timing(&self) -> &Timing {
        &self.timing
    }

    /// Answer timeout for the next requests (ms).
    pub fn set_timeout_ms(&mut self, ms: i32) {
        self.timing.timeout_ms = ms;
        self.core.par_timeout_std = ms;
    }

    /// Waits on the link clock.
    pub fn sleep_ms(&mut self, ms: u64) {
        if let Some(l) = self.core.link.as_mut() {
            l.sleep_ms(ms);
        }
    }

    /// Wake up pattern of the fast init (ISO 14230-2): 25 ms low, 25 ms high,
    /// after an idle line. Not a telegram, so not gated.
    pub fn wake(&mut self) -> Result<(), Error> {
        self.sleep_ms(self.timing.init_idle_ms);
        if let Some(l) = self.core.link.as_mut() {
            let _ = l.purge_input();
        }
        let dtr = self.core.par_send_set_dtr;
        let ok = self.core.send_wake_fast_init(dtr);
        let _ = self.flush_log();
        if ok {
            Ok(())
        } else {
            Err(Error::Line("wake up pulse failed".into()))
        }
    }

    /// Sends one request and returns the first answer telegram. The gate
    /// judges the telegram first. A `7F sid nrc` answer is [`Error::Negative`].
    pub fn request(
        &mut self,
        target: u8,
        functional: bool,
        data: &[u8],
    ) -> Result<Telegram, Error> {
        let tel = build_request(target, functional, data);
        self.gate.check_generic(&tel).map_err(Error::Refused)?;
        self.core.log_data(&tel, "Request");
        let r = self
            .core
            .trans_kwp2000_tel(&tel, TRANS_BUFFER_SIZE, true)
            .map_err(map_transport);
        self.flush_log()?;
        let answer = parse_telegram(&r?)?;
        if let Some((sid, nrc)) = negative(&answer.data) {
            return Err(Error::Negative {
                sid,
                nrc,
                raw: answer.data,
            });
        }
        Ok(answer)
    }

    /// Reads further answer telegrams (other ECUs, more frames) until `ms`
    /// pass without one. Sends nothing.
    pub fn more_answers(&mut self, ms: i32) -> Vec<Telegram> {
        let saved = self.core.par_timeout_std;
        self.core.par_timeout_std = ms;
        let mut out = Vec::new();
        while let Ok(raw) = self.core.trans_kwp2000_tel(&[], TRANS_BUFFER_SIZE, true) {
            match parse_telegram(&raw) {
                Ok(t) => out.push(t),
                Err(_) => break,
            }
        }
        self.core.par_timeout_std = saved;
        let _ = self.flush_log();
        out
    }

    /// Wake up and start communication (service 0x81) with `target`. Returns
    /// the positive answer (`C1 key1 key2`).
    pub fn start_communication(&mut self, target: u8, functional: bool) -> Result<Telegram, Error> {
        self.wake()?;
        let answer = self.request(target, functional, &[0x81])?;
        if answer.data[0] != 0xC1 {
            return Err(Error::Unexpected(format!(
                "answer to start communication: {}",
                tlog::hex(&answer.data)
            )));
        }
        Ok(answer)
    }

    /// Stop communication (service 0x82).
    pub fn stop_communication(&mut self, target: u8, functional: bool) -> Result<(), Error> {
        let answer = self.request(target, functional, &[0x82])?;
        if answer.data[0] != 0xC2 {
            return Err(Error::Unexpected(format!(
                "answer to stop communication: {}",
                tlog::hex(&answer.data)
            )));
        }
        Ok(())
    }
}

impl Drop for KLine {
    fn drop(&mut self) {
        let _ = self.flush_log();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_framing() {
        assert_eq!(
            build_request(0x33, true, &[0x01, 0x0C]),
            [0xC2, 0x33, 0xF1, 0x01, 0x0C]
        );
        assert_eq!(
            build_request(0x12, false, &[0x1A, 0x80]),
            [0x82, 0x12, 0xF1, 0x1A, 0x80]
        );
        let long = build_request(0x12, false, &[0x2A; 0x40]);
        assert_eq!(&long[..4], &[0x80, 0x12, 0xF1, 0x40]);
        assert_eq!(long.len(), 4 + 0x40);
    }

    #[test]
    fn answer_framing() {
        let t = parse_telegram(&[0x84, 0xF1, 0x11, 0x41, 0x0C, 0x1A, 0xF8, 0xB4]).unwrap();
        assert_eq!((t.target, t.source), (0xF1, 0x11));
        assert_eq!(t.data, [0x41, 0x0C, 0x1A, 0xF8]);
        // Without checksum, length byte, two byte length.
        assert_eq!(
            parse_telegram(&[0x81, 0xF1, 0x11, 0xC2]).unwrap().data,
            [0xC2]
        );
        assert_eq!(
            parse_telegram(&[0x80, 0xF1, 0x11, 0x02, 0x58, 0x00, 0x00])
                .unwrap()
                .data,
            [0x58, 0x00]
        );
        assert_eq!(
            parse_telegram(&[0x80, 0xF1, 0x11, 0x00, 0x00, 0x01, 0x7E, 0x00])
                .unwrap()
                .data,
            [0x7E]
        );
    }

    #[test]
    fn short_or_empty_answers_are_errors_not_panics() {
        for raw in [
            &[][..],
            &[0x84, 0xF1, 0x11],
            &[0x84, 0xF1, 0x11, 0x41, 0x0C],
            &[0x80, 0xF1, 0x11, 0x00],
            &[0x80, 0xF1, 0x11, 0x00, 0x00],
            &[0x80, 0xF1, 0x11, 0x00, 0x00, 0x00, 0x00],
            &[0x80, 0xF1, 0x11, 0x05, 0x41],
        ] {
            assert!(
                matches!(parse_telegram(raw), Err(Error::Unexpected(_))),
                "{raw:02X?}"
            );
        }
    }

    #[test]
    fn negative_answers() {
        assert_eq!(negative(&[0x7F, 0x18, 0x12]), Some((0x18, 0x12)));
        assert_eq!(negative(&[0x7F, 0x18]), None);
        assert_eq!(negative(&[0x58, 0x00]), None);
        let e = Error::Negative {
            sid: 0x18,
            nrc: 0x12,
            raw: vec![],
        };
        assert!(e.to_string().contains("0x18") && e.to_string().contains("sub-function"));
    }

    #[test]
    fn nrc_names() {
        for nrc in [
            0x10, 0x11, 0x12, 0x21, 0x22, 0x23, 0x31, 0x33, 0x35, 0x36, 0x37, 0x78,
        ] {
            assert_ne!(nrc_name(&nrc), "unknown code", "{nrc:#x}");
        }
        assert_eq!(nrc_name(&0xFE), "unknown code");
    }

    #[test]
    fn comm_parameter_is_a_valid_010c_vector() {
        let p = Timing::default().comm_parameter();
        assert_eq!(p.len(), 34);
        assert_eq!((p[0], p[1]), (0x010C, 10400));
        // No telegrams of the interface's own: tester present, start comm.
        assert_eq!((p[9], p[21]), (0, 0));
        assert_eq!(p[33], 1);
    }

    #[test]
    fn transport_errors_are_mapped() {
        assert!(matches!(
            map_transport(ErrorCode::EDIABAS_IFH_0009),
            Error::NoAnswer
        ));
        assert!(matches!(
            map_transport(ErrorCode::EDIABAS_IFH_0010),
            Error::NoAnswer
        ));
        assert!(
            matches!(map_transport(ErrorCode::EDIABAS_IFH_0003), Error::Line(m) if m.contains("echo"))
        );
        assert!(matches!(
            map_transport(ErrorCode::EDIABAS_IFH_0018),
            Error::Line(_)
        ));
    }
}
