//! Safety gate: no bug in the interpreter or in an SGBD file may send a
//! writing request to the car, unless the user asked to clear faults.
//!
//! Two layers, both fail closed:
//!
//! 1. **Job gate.** Before a job runs, its name must be on the allowlist
//!    ([`classify_job`]). Reading jobs are allowed. `FS_LOESCHEN` and
//!    `IS_LOESCHEN` need [`Mode::ReadAndClear`]. `*_FUNKTIONAL` jobs (they
//!    address the whole car) and every other name are refused.
//! 2. **Telegram gate.** [`GatedInterface`] wraps the real interface and
//!    judges every outgoing telegram before it is passed on, whatever the job
//!    gate said. A job named `STATUS_X` that builds a `0x2E` write is stopped
//!    here. The service id (SID) is read per comm concept (see [`judge`]).
//!
//! The first refusal latches the gate: every later telegram and job is
//! refused until the user reopens it ([`Gate::reset`], `Command::ResetGate`).
//! A refusal is reported once, as `Event::GateRefused`.
//!
//! The allowlists were chosen conservatively. If a legitimate job is refused,
//! the refusal names the job, the telegram and the reason, so the list can be
//! extended on purpose instead of by accident.
//!
//! The gate does not look at what the car answers, and it does not replace
//! care: a read job on a car that is driving is still a bad idea.

use std::sync::{Arc, Mutex, MutexGuard};

use best::iface::IfResult;
use best::{ErrorCode, Interface};

/// What the worker may do to the car.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Reading only. The default, so a new front end is safe by default.
    #[default]
    ReadOnly,
    /// Reading, and clearing the fault memory when a clear job is run on purpose.
    ReadAndClear,
}

/// What a job name is allowed to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobClass {
    Read,
    /// Deletes stored faults (`FS_LOESCHEN`, `IS_LOESCHEN`).
    Clear,
}

/// Jobs that read, by exact name (upper case).
///
/// - `INITIALISIERUNG`, `ENDE`: the SGBD runs them itself around every job
///   (open and close the session).
/// - `INFO`: documentation of the SGBD, no telegram.
/// - `AIF_LESEN`, `SERIENNUMMER_LESEN`, `ZIF_LESEN`, `HW_REFERENZ_LESEN`,
///   `PRUEFSTEMPEL_LESEN`, `FAHRGESTELLNUMMER_LESEN`: read identification data.
/// - `DIAGNOSE_ENDE`, `DIAGNOSE_AUFRECHT`: end the session, tester present.
/// - `_JOBS`, `_TABLES`, `_TABLE`: virtual jobs that list the SGBD file.
const READ_JOBS: &[&str] = &[
    "INITIALISIERUNG",
    "ENDE",
    "INFO",
    "AIF_LESEN",
    "SERIENNUMMER_LESEN",
    "ZIF_LESEN",
    "HW_REFERENZ_LESEN",
    "PRUEFSTEMPEL_LESEN",
    "DIAGNOSE_ENDE",
    "DIAGNOSE_AUFRECHT",
    "FAHRGESTELLNUMMER_LESEN",
    "_JOBS",
    "_TABLES",
    "_TABLE",
];

/// Reading jobs by name start (upper case). `IDENT*` includes
/// `IDENTIFIKATION`, which the runner uses to find the variant of a group
/// file.
const READ_PREFIXES: &[&str] = &["IDENT", "FS_LESEN", "IS_LESEN", "STATUS_"];

/// Reading jobs by name end. BMW names jobs that read `..._LESEN`
/// (`OELSENSOR_LESEN`, `C_FG_LESEN`), and the live data presets use some of
/// them. Writing jobs are `..._SCHREIBEN`, `STEUERN_...` or `CODIEREN`, which
/// stay refused. The name is only a first filter: what such a job really
/// sends is still judged by the telegram gate.
const READ_SUFFIXES: &[&str] = &["_LESEN"];

const CLEAR_JOBS: &[&str] = &["FS_LOESCHEN", "IS_LOESCHEN"];

/// DS2 jobs that may send telegrams. See [`judge`] for why DS2 is different.
const DS2_JOBS: &[&str] = &[
    "INITIALISIERUNG",
    "ENDE",
    "IDENT",
    "IDENTIFIKATION",
    "FS_LESEN",
    "IS_LESEN",
    "AIF_LESEN",
    "STATUS_LESEN",
    "SERIENNUMMER_LESEN",
    "ZIF_LESEN",
    "HW_REFERENZ_LESEN",
];

/// Raw adapter request the K+DCAN interface answers itself (version query).
const RAW_ALLOWED: &[&[u8]] = &[&[0xF1, 0x07]];

const CONCEPT_DS2: &[u32] = &[0x0001, 0x0005, 0x0006];
const CONCEPT_KWP2000_BMW: u32 = 0x010C;
const CONCEPT_KWP2000_S: u32 = 0x010D;
const CONCEPT_BMW_FAST: &[u32] = &[0x010F, 0x0110];

/// Job gate: what the job name may do, or why it is refused.
pub fn classify_job(job: &str) -> Result<JobClass, String> {
    let name = job.trim().to_ascii_uppercase();
    if name.contains("FUNKTIONAL") {
        return Err(format!(
            "{job}: functional jobs address the whole car and are not allowed"
        ));
    }
    if CLEAR_JOBS.contains(&name.as_str()) {
        return Ok(JobClass::Clear);
    }
    if READ_JOBS.contains(&name.as_str())
        || READ_PREFIXES.iter().any(|p| name.starts_with(p))
        || READ_SUFFIXES.iter().any(|p| name.ends_with(p))
    {
        return Ok(JobClass::Read);
    }
    Err(format!("{job}: not a known reading job"))
}

/// A refused job or telegram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Job that was running or asked for. Empty outside a job.
    pub job: String,
    /// Empty when a job was refused before it sent anything.
    pub telegram: Vec<u8>,
    pub reason: String,
}

impl Refusal {
    pub fn telegram_hex(&self) -> String {
        hex(&self.telegram)
    }
}

/// Upper case hex with spaces. Long telegrams are cut after 64 bytes.
pub fn hex(data: &[u8]) -> String {
    let mut out: Vec<String> = data.iter().take(64).map(|b| format!("{b:02X}")).collect();
    if data.len() > 64 {
        out.push("...".into());
    }
    out.join(" ")
}

#[derive(Debug)]
struct Inner {
    mode: Mode,
    /// Job being run, and what its name allows.
    job: Option<(String, JobClass)>,
    /// Reason of the first refusal. Set means closed.
    latched: Option<String>,
    pending: Vec<Refusal>,
    refusals: u64,
}

/// Shared state of the gate: the mode, the running job, the latch.
/// Clones share it, so the worker and the wrapped interface see the same gate.
#[derive(Debug, Clone)]
pub struct Gate(Arc<Mutex<Inner>>);

impl Gate {
    pub fn new(mode: Mode) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            mode,
            job: None,
            latched: None,
            pending: Vec::new(),
            refusals: 0,
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn mode(&self) -> Mode {
        self.lock().mode
    }

    /// Reason of the first refusal while the gate is closed.
    pub fn latched(&self) -> Option<String> {
        self.lock().latched.clone()
    }

    /// Number of refusals so far, including those while closed.
    pub fn refusals(&self) -> u64 {
        self.lock().refusals
    }

    /// Reopens the gate after a refusal. The user decides this, never a job.
    pub fn reset(&self) {
        self.lock().latched = None;
    }

    /// Refusals not reported yet. The first one of a closing is the only one
    /// recorded; later ones are the same cause.
    pub fn take_refusals(&self) -> Vec<Refusal> {
        std::mem::take(&mut self.lock().pending)
    }

    /// Job gate. Call before running `job`, and [`Gate::end_job`] after.
    pub fn begin_job(&self, job: &str) -> Result<(), String> {
        let mut g = self.lock();
        if let Some(msg) = g.count_if_closed() {
            return Err(msg);
        }
        let class = match classify_job(job) {
            Ok(JobClass::Clear) if g.mode == Mode::ReadOnly => Err(format!(
                "{job}: clearing faults is not allowed in read-only mode"
            )),
            other => other,
        };
        match class {
            Ok(class) => {
                g.job = Some((job.to_string(), class));
                Ok(())
            }
            Err(reason) => Err(g.refuse(job, &[], reason)),
        }
    }

    pub fn end_job(&self) {
        self.lock().job = None;
    }

    /// Telegram gate for one outgoing telegram (without checksum).
    pub fn check_telegram(&self, concept: Option<u32>, tel: &[u8]) -> Result<(), String> {
        let mut g = self.lock();
        if let Some(msg) = g.count_if_closed() {
            return Err(msg);
        }
        let ctx = g.job.as_ref().map(|(j, c)| (j.as_str(), *c));
        match judge(g.mode, ctx, concept, tel) {
            Ok(()) => Ok(()),
            Err(reason) => {
                let job = g.job.as_ref().map(|(j, _)| j.clone()).unwrap_or_default();
                Err(g.refuse(&job, tel, reason))
            }
        }
    }

    /// Telegram gate for the generic backend (`crates/generic`), which has no
    /// SGBD jobs: one outgoing telegram (without checksum), judged by
    /// [`judge_generic`]. A clear is only possible between
    /// [`Gate::begin_clear`] and [`Gate::end_job`].
    pub fn check_generic(&self, tel: &[u8]) -> Result<(), String> {
        let mut g = self.lock();
        if let Some(msg) = g.count_if_closed() {
            return Err(msg);
        }
        let clearing = matches!(g.job, Some((_, JobClass::Clear)));
        match judge_generic(g.mode, clearing, tel) {
            Ok(()) => Ok(()),
            Err(reason) => {
                let job = g.job.as_ref().map(|(j, _)| j.clone()).unwrap_or_default();
                Err(g.refuse(&job, tel, reason))
            }
        }
    }

    /// Opens an explicit clear for the generic backend (`what` names it, e.g.
    /// "OBD-II clear"). Refused in [`Mode::ReadOnly`], and the refusal latches
    /// the gate like any other. Call [`Gate::end_job`] when done.
    pub fn begin_clear(&self, what: &str) -> Result<(), String> {
        let mut g = self.lock();
        if let Some(msg) = g.count_if_closed() {
            return Err(msg);
        }
        if g.mode == Mode::ReadOnly {
            let reason = format!("{what}: clearing faults is not allowed in read-only mode");
            return Err(g.refuse(what, &[], reason));
        }
        g.job = Some((what.to_string(), JobClass::Clear));
        Ok(())
    }

    /// Gate for a request to the adapter itself (`raw_data`).
    fn check_raw(&self, request: &[u8]) -> Result<(), String> {
        if RAW_ALLOWED.contains(&request) && self.latched().is_none() {
            return Ok(());
        }
        Err(self.refuse_now(request, "raw adapter request not allowed".into()))
    }

    /// Closes the gate for the running job. When it is closed already, only counts.
    fn refuse_now(&self, telegram: &[u8], reason: String) -> String {
        let mut g = self.lock();
        if let Some(msg) = g.count_if_closed() {
            return msg;
        }
        let job = g.job.as_ref().map(|(j, _)| j.clone()).unwrap_or_default();
        g.refuse(&job, telegram, reason)
    }
}

impl Inner {
    /// When the gate is closed: counts the refusal and returns the message.
    fn count_if_closed(&mut self) -> Option<String> {
        let msg = closed(self.latched.as_deref()?);
        self.refusals += 1;
        Some(msg)
    }

    /// Closes the gate. Returns the message for the caller.
    fn refuse(&mut self, job: &str, telegram: &[u8], reason: String) -> String {
        self.refusals += 1;
        self.latched = Some(reason.clone());
        self.pending.push(Refusal {
            job: job.to_string(),
            telegram: telegram.to_vec(),
            reason: reason.clone(),
        });
        reason
    }
}

fn closed(first: &str) -> String {
    format!("the gate is closed after an earlier refusal: {first}")
}

/// Decides one telegram. `ctx` is the running job and its class.
///
/// What is checked depends on the comm concept (`comm_parameter()[0]`):
///
/// - KWP2000 BMW (0x010C), BMW-FAST and D-CAN (0x010F, 0x0110): header of
///   format byte (length in the low 6 bits), target, source, an optional
///   length byte, then the service id. Cut exactly like the interface cuts
///   it, so what is judged is what is sent.
/// - KWP2000* (0x010D): four byte header, the fourth byte is the length.
/// - DS2 (0x0001, 0x0005, 0x0006): DS2 has no standard service ids. Every
///   ECU family defines its own command bytes, so a telegram cannot be judged
///   by itself. The trade-off: DS2 telegrams are allowed only while a job of
///   the small DS2 list runs ([`DS2_JOBS`], plus the clear jobs in
///   [`Mode::ReadAndClear`]), and the job gate has to trust that those jobs
///   only read. A bug in a DS2 SGBD reading job is therefore not caught.
/// - Anything else, or no comm parameters yet: refused.
///
/// Allowed services are the reading ones: 0x1A, 0x21, 0x22, 0x17, 0x18, 0x19,
/// 0x3E, 0x81, 0x82, 0x20, and 0x10 only with the default session. Clearing
/// (0x14) needs [`Mode::ReadAndClear`] and a running clear job.
///
/// One addition to the list: 0x2C (dynamicallyDefineLocalIdentifier), only
/// while a `STATUS_*` job runs. It defines a read list in the ECU's volatile
/// memory. Measurement jobs of the MEV9 petrol and the diesel engine ECUs
/// (the live data presets) need it to read several values in one telegram,
/// and it changes nothing that survives a reset.
pub fn judge(
    mode: Mode,
    ctx: Option<(&str, JobClass)>,
    concept: Option<u32>,
    tel: &[u8],
) -> Result<(), String> {
    let rights = Rights {
        clear: mode == Mode::ReadAndClear && matches!(ctx, Some((_, JobClass::Clear))),
        define_list: matches!(ctx, Some((job, JobClass::Read))
            if job.trim().to_ascii_uppercase().starts_with("STATUS_")),
    };
    match concept {
        Some(c) if c == CONCEPT_KWP2000_BMW || CONCEPT_BMW_FAST.contains(&c) => {
            judge_service(rights, bmw_fast_payload(tel)?)
        }
        Some(CONCEPT_KWP2000_S) => judge_service(rights, kwp2000s_payload(tel)?),
        Some(c) if CONCEPT_DS2.contains(&c) => judge_ds2(ctx, tel),
        Some(c) => Err(format!("unknown comm concept {c:#06X}")),
        None => Err("no comm parameters set".into()),
    }
}

/// Functional address of OBD-II over ISO 14230-4 (K-line).
pub const OBD2_FUNCTIONAL: u8 = 0x33;

/// Decides one telegram of the generic backend (`crates/generic`): OBD-II
/// (ISO 15031-5) and plain KWP2000 (ISO 14230-3) without SGBD files, so
/// there is no job to judge by. The telegram is BMW-FAST framed (format
/// byte, target, source, optional length byte, data), without checksum.
/// `clearing` is true between [`Gate::begin_clear`] and [`Gate::end_job`].
///
/// - Target `0x33` (functional OBD-II address): only the OBD-II modes 0x01
///   (1 to 6 PIDs), 0x02, 0x03, 0x07 and 0x09 (reads), and 0x04 (clear stored
///   faults) while clearing in [`Mode::ReadAndClear`]. Start and stop
///   communication (0x81, 0x82) pass too, the K-line needs them for the
///   wake up. Every other mode, e.g. 0x05, 0x06, 0x08 (on-board test
///   control), is refused.
/// - Any other target, physical addressing only: the reading services of
///   [`judge`] (0x1A, 0x21, 0x22, 0x17, 0x18, 0x19, 0x3E, 0x81, 0x82, 0x20,
///   0x10 with 0x81 or 0x01). 0x14 only as `14 FF 00` (all groups) while
///   clearing in [`Mode::ReadAndClear`]. No 0x2C, which is only allowed to
///   `STATUS_*` jobs of the SGBD path. OBD-II modes are refused to
///   physical addresses.
/// - A functional format byte (`0xC0`) to any target but `0x33` is refused.
pub fn judge_generic(mode: Mode, clearing: bool, tel: &[u8]) -> Result<(), String> {
    let (format, target, data) = bmw_fast_parts(tel)?;
    let clear = clearing && mode == Mode::ReadAndClear;
    if target == OBD2_FUNCTIONAL {
        return judge_obd2(clear, data);
    }
    if format & 0xC0 == 0xC0 {
        return Err(format!(
            "functional addressing is only allowed to the OBD-II address {OBD2_FUNCTIONAL:#04X}"
        ));
    }
    if data[0] == 0x14 {
        return match (clear, data) {
            (true, [0x14, 0xFF, 0x00]) => Ok(()),
            (true, _) => Err(format!(
                "clearDiagnosticInformation only for all groups (FF 00), not {}",
                hex(&data[1..])
            )),
            (false, _) => Err(
                "clearDiagnosticInformation needs read-and-clear mode and an explicit clear".into(),
            ),
        };
    }
    judge_service(
        Rights {
            clear: false,
            define_list: false,
        },
        data,
    )
}

/// OBD-II modes to the functional address, see [`judge_generic`].
fn judge_obd2(clear: bool, data: &[u8]) -> Result<(), String> {
    match data {
        [0x01, _, ..] if data.len() <= 7 => Ok(()),
        [0x02, _, _] | [0x03] | [0x07] | [0x09, _] => Ok(()),
        [0x04] if clear => Ok(()),
        [0x04] => {
            Err("OBD-II mode 04 (clear) needs read-and-clear mode and an explicit clear".into())
        }
        [0x81] | [0x82] => Ok(()),
        _ => Err(format!(
            "OBD-II address {OBD2_FUNCTIONAL:#04X} only takes modes 01, 02, 03, 07, 09 \
             (and 04 while clearing), not {}",
            hex(data)
        )),
    }
}

/// Format byte, target address and data bytes (service id first) of a
/// BMW-FAST telegram, as the interface cuts it.
fn bmw_fast_parts(tel: &[u8]) -> Result<(u8, u8, &[u8]), String> {
    let short = || "telegram shorter than its header says".to_string();
    let format = *tel.first().ok_or_else(short)?;
    let target = *tel.get(1).ok_or_else(short)?;
    let (start, len) = match format & 0x3F {
        0 => match *tel.get(3).ok_or_else(short)? {
            0 => {
                let hi = *tel.get(4).ok_or_else(short)? as usize;
                let lo = *tel.get(5).ok_or_else(short)? as usize;
                (6, (hi << 8) + lo)
            }
            n => (4, n as usize),
        },
        n => (3, n as usize),
    };
    let payload = tel.get(start..start + len).ok_or_else(short)?;
    if payload.is_empty() {
        return Err("telegram without data".into());
    }
    Ok((format, target, payload))
}

/// Data bytes (service id first) of a BMW-FAST telegram, as the interface cuts it.
fn bmw_fast_payload(tel: &[u8]) -> Result<&[u8], String> {
    if tel.first().is_some_and(|f| f & 0xC0 == 0xC0) {
        return Err("functional addressing is not allowed".into());
    }
    bmw_fast_parts(tel).map(|(_, _, payload)| payload)
}

/// Data bytes of a KWP2000* telegram: four byte header, length in the fourth.
fn kwp2000s_payload(tel: &[u8]) -> Result<&[u8], String> {
    let short = || "telegram shorter than its header says".to_string();
    let format = *tel.first().ok_or_else(short)?;
    if format & 0xC0 == 0xC0 {
        return Err("functional addressing is not allowed".into());
    }
    let len = *tel.get(3).ok_or_else(short)? as usize;
    let payload = tel.get(4..4 + len).ok_or_else(short)?;
    if payload.is_empty() {
        return Err("telegram without data".into());
    }
    Ok(payload)
}

fn judge_ds2(ctx: Option<(&str, JobClass)>, tel: &[u8]) -> Result<(), String> {
    let Some((job, class)) = ctx else {
        return Err("DS2 telegram outside of a job".into());
    };
    if tel.len() < 3 {
        return Err("DS2 telegram shorter than address, length and command".into());
    }
    let name = job.trim().to_ascii_uppercase();
    if class == JobClass::Clear || DS2_JOBS.contains(&name.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "DS2 telegrams cannot be inspected and {job} is not on the DS2 list"
        ))
    }
}

/// What the running job adds to the plain read-only services.
#[derive(Debug, Clone, Copy)]
struct Rights {
    /// 0x14: a clear job runs in read-and-clear mode.
    clear: bool,
    /// 0x2C: a `STATUS_*` job runs, see [`judge`].
    define_list: bool,
}

/// Service gate on the data bytes of a KWP2000 or UDS style request.
fn judge_service(rights: Rights, data: &[u8]) -> Result<(), String> {
    let sid = data[0];
    match sid {
        // readEcuIdentification, readDataByLocalIdentifier, readDataByIdentifier,
        // readDTC (17, 18, 19), testerPresent, start/stop communication,
        // stopDiagnosticSession.
        0x1A | 0x21 | 0x22 | 0x17 | 0x18 | 0x19 | 0x3E | 0x81 | 0x82 | 0x20 => Ok(()),
        // startDiagnosticSession: only the default session. 0x81 is the KWP2000
        // standard session, 0x01 the UDS default session. Programming (0x85),
        // extended and development sessions open the ECU for writing.
        0x10 => match data {
            [0x10, 0x81] | [0x10, 0x01] => Ok(()),
            _ => Err(format!(
                "startDiagnosticSession {} is not the default session",
                hex(&data[1..])
            )),
        },
        0x2C if rights.define_list => Ok(()),
        0x14 if rights.clear => Ok(()),
        0x14 => Err("clearDiagnosticInformation needs read-and-clear mode and a clear job".into()),
        _ => Err(format!(
            "service {sid:#04X} ({}) is not allowed",
            sid_name(sid)
        )),
    }
}

fn sid_name(sid: u8) -> &'static str {
    match sid {
        0x11 => "ecuReset",
        0x23 => "readMemoryByAddress",
        0x27 => "securityAccess",
        0x28 => "communicationControl",
        0x2C => "dynamicallyDefineIdentifier",
        0x2E => "writeDataByIdentifier",
        0x2F => "inputOutputControlByIdentifier",
        0x30 => "inputOutputControlByLocalIdentifier",
        0x31 => "startRoutine",
        0x32 => "stopRoutine",
        0x33 => "requestRoutineResults",
        0x34 => "requestDownload",
        0x35 => "requestUpload",
        0x36 => "transferData",
        0x37 => "requestTransferExit",
        0x3B => "writeDataByLocalIdentifier",
        0x3D => "writeMemoryByAddress",
        0x83 => "accessTimingParameter",
        0x85 => "controlDTCSetting",
        0x86 => "responseOnEvent",
        _ => "unknown",
    }
}

/// Telegrams the interface sends on its own, from the comm parameters an SGBD
/// sets: tester present and start communication of KWP2000 BMW (0x010C).
/// They would never pass through `transmit_data`.
fn judge_comm_parameter(mode: Mode, pars: &[u32]) -> Result<(), String> {
    if pars.first() != Some(&CONCEPT_KWP2000_BMW) {
        return Ok(());
    }
    // (name, length index, first data index)
    for (name, len_at) in [("tester present", 9), ("start communication", 21)] {
        let Some(&len) = pars.get(len_at) else {
            continue;
        };
        let (start, len) = (len_at + 1, len as usize);
        let Some(par) = pars.get(start..start + len) else {
            // Too short or too long: the interface rejects the parameters itself.
            continue;
        };
        if par.is_empty() {
            continue;
        }
        let tel: Vec<u8> = par.iter().map(|&v| v as u8).collect();
        judge(mode, None, Some(CONCEPT_KWP2000_BMW), &tel)
            .map_err(|r| format!("{name} telegram in comm parameters: {r}"))?;
    }
    Ok(())
}

/// Wraps an interface and judges every outgoing telegram first. A refused
/// telegram never reaches the inner interface; the caller gets
/// `EDIABAS_IFH_0006` (command not accepted) and the gate is latched.
pub struct GatedInterface<I: Interface + ?Sized> {
    inner: Box<I>,
    gate: Gate,
}

impl<I: Interface + ?Sized> GatedInterface<I> {
    pub fn new(inner: Box<I>, gate: Gate) -> Self {
        Self { inner, gate }
    }

    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    fn check(&mut self, tel: &[u8]) -> IfResult<()> {
        let concept = self.inner.comm_parameter().first().copied();
        self.gate
            .check_telegram(concept, tel)
            .map_err(|_| self.stop())
    }

    /// A refusal ends a running frequent telegram too.
    fn stop(&mut self) -> ErrorCode {
        let _ = self.inner.stop_frequent();
        ErrorCode::EDIABAS_IFH_0006
    }
}

impl<I: Interface + ?Sized> Interface for GatedInterface<I> {
    fn interface_type(&self) -> &str {
        self.inner.interface_type()
    }
    fn interface_version(&self) -> u32 {
        self.inner.interface_version()
    }
    fn connected(&self) -> bool {
        self.inner.connected()
    }
    fn interface_connect(&mut self) -> IfResult<()> {
        self.inner.interface_connect()
    }
    fn interface_disconnect(&mut self) -> IfResult<()> {
        self.inner.interface_disconnect()
    }
    fn interface_reset(&mut self) -> IfResult<()> {
        self.inner.interface_reset()
    }
    fn interface_boot(&mut self) -> IfResult<()> {
        self.inner.interface_boot()
    }

    fn transmit_data(&mut self, request: &[u8]) -> IfResult<Vec<u8>> {
        self.check(request)?;
        self.inner.transmit_data(request)
    }
    fn transmit_frequent(&mut self, request: &[u8]) -> IfResult<()> {
        self.check(request)?;
        self.inner.transmit_frequent(request)
    }
    fn receive_frequent(&mut self) -> IfResult<Vec<u8>> {
        self.inner.receive_frequent()
    }
    fn stop_frequent(&mut self) -> IfResult<()> {
        self.inner.stop_frequent()
    }
    fn raw_data(&mut self, request: &[u8]) -> IfResult<Vec<u8>> {
        self.gate.check_raw(request).map_err(|_| self.stop())?;
        self.inner.raw_data(request)
    }

    fn comm_parameter(&self) -> &[u32] {
        self.inner.comm_parameter()
    }
    fn set_comm_parameter(&mut self, pars: Vec<u32>) -> IfResult<()> {
        let verdict = match self.gate.latched() {
            Some(first) => Err(closed(&first)),
            None => judge_comm_parameter(self.gate.mode(), &pars),
        };
        if let Err(reason) = verdict {
            let _ = self.gate.refuse_now(&[], reason);
            return Err(self.stop());
        }
        self.inner.set_comm_parameter(pars)
    }
    fn comm_answer_len(&self) -> &[i16] {
        self.inner.comm_answer_len()
    }
    fn set_comm_answer_len(&mut self, len: Vec<i16>) -> IfResult<()> {
        self.inner.set_comm_answer_len(len)
    }
    fn comm_repeats(&self) -> u32 {
        self.inner.comm_repeats()
    }
    fn set_comm_repeats(&mut self, repeats: u32) {
        self.inner.set_comm_repeats(repeats)
    }

    fn key_bytes(&mut self) -> IfResult<Vec<u8>> {
        self.inner.key_bytes()
    }
    fn state(&mut self) -> IfResult<Vec<u8>> {
        self.inner.state()
    }
    fn loop_test(&mut self) -> IfResult<u32> {
        self.inner.loop_test()
    }
    fn battery_voltage(&mut self) -> IfResult<i64> {
        self.inner.battery_voltage()
    }
    fn ignition_voltage(&mut self) -> IfResult<i64> {
        self.inner.ignition_voltage()
    }

    fn get_port(&mut self, index: u32) -> IfResult<i64> {
        self.inner.get_port(index)
    }
    /// Port pins of the adapter: no way to reach an ECU's memory, passed on.
    fn set_port(&mut self, index: u32, value: u32) -> IfResult<()> {
        self.inner.set_port(index, value)
    }
    /// Programming voltage is for flashing. Switching it off (0) is allowed.
    fn set_program_voltage(&mut self, voltage: u32) -> IfResult<()> {
        if voltage != 0 {
            let _ = self
                .gate
                .refuse_now(&[], "programming voltage is not allowed".into());
            return Err(self.stop());
        }
        self.inner.set_program_voltage(voltage)
    }
    fn switch_si_relais(&mut self, time: u32) -> IfResult<()> {
        let _ = (
            time,
            self.gate
                .refuse_now(&[], "switching the SI relay is not allowed".into()),
        );
        Err(self.stop())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    const KWP_BMW: u32 = 0x010C;
    const KWP_S: u32 = 0x010D;
    const FAST: u32 = 0x010F;
    const DCAN: u32 = 0x0110;
    const DS2: u32 = 0x0006;

    fn read(mode: Mode, concept: u32, tel: &[u8]) -> Result<(), String> {
        judge(mode, Some(("FS_LESEN", JobClass::Read)), Some(concept), tel)
    }

    #[test]
    fn read_services_pass_on_every_kwp_concept() {
        for concept in [KWP_BMW, FAST, DCAN] {
            for tel in [
                &[0x82, 0x12, 0xF1, 0x1A, 0x80][..],
                &[0x82, 0x12, 0xF1, 0x21, 0x01],
                &[0x83, 0x12, 0xF1, 0x22, 0xF1, 0x90],
                &[0x83, 0x12, 0xF1, 0x18, 0x00, 0xFF],
                &[0x82, 0x12, 0xF1, 0x17, 0x00],
                &[0x84, 0x12, 0xF1, 0x19, 0x02, 0xFF, 0x00],
                &[0x81, 0x12, 0xF1, 0x3E],
                &[0x81, 0x12, 0xF1, 0x81],
                &[0x81, 0x12, 0xF1, 0x82],
                &[0x81, 0x12, 0xF1, 0x20],
            ] {
                assert_eq!(
                    read(Mode::ReadOnly, concept, tel),
                    Ok(()),
                    "{concept:#x} {tel:02X?}"
                );
            }
        }
    }

    #[test]
    fn writing_services_are_refused() {
        for sid in [
            0x11, 0x14, 0x23, 0x27, 0x2C, 0x2E, 0x2F, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36,
            0x37, 0x3B, 0x3D, 0x85, 0x00, 0xFF,
        ] {
            for (mode, concept) in [
                (Mode::ReadOnly, KWP_BMW),
                (Mode::ReadAndClear, FAST),
                (Mode::ReadAndClear, KWP_S),
            ] {
                let tel: &[u8] = if concept == KWP_S {
                    &[0x80, 0x12, 0xF1, 0x03, sid, 0x01, 0x02]
                } else {
                    &[0x83, 0x12, 0xF1, sid, 0x01, 0x02]
                };
                // A 0x14 in a read job is refused as well, in either mode.
                assert!(read(mode, concept, tel).is_err(), "{sid:#04x} {concept:#x}");
            }
        }
        let err = read(
            Mode::ReadOnly,
            KWP_BMW,
            &[0x83, 0x12, 0xF1, 0x27, 0x01, 0x02],
        )
        .unwrap_err();
        assert!(
            err.contains("0x27") && err.contains("securityAccess"),
            "{err}"
        );
    }

    #[test]
    fn header_variants_with_and_without_length_byte() {
        // Length in the format byte.
        assert!(read(Mode::ReadOnly, FAST, &[0x82, 0x12, 0xF1, 0x1A, 0x80]).is_ok());
        // Format byte length 0, length byte in position 3.
        assert!(read(Mode::ReadOnly, FAST, &[0x80, 0x12, 0xF1, 0x02, 0x1A, 0x80]).is_ok());
        assert!(
            read(
                Mode::ReadOnly,
                FAST,
                &[0x80, 0x12, 0xF1, 0x03, 0x2E, 0x01, 0x02]
            )
            .is_err()
        );
        // Two byte length.
        assert!(
            read(
                Mode::ReadOnly,
                FAST,
                &[0x80, 0x12, 0xF1, 0x00, 0x00, 0x02, 0x1A, 0x80]
            )
            .is_ok()
        );
        assert!(
            read(
                Mode::ReadOnly,
                FAST,
                &[0x80, 0x12, 0xF1, 0x00, 0x00, 0x02, 0x27, 0x01]
            )
            .is_err()
        );
        // A trailing checksum byte does not matter.
        assert!(read(Mode::ReadOnly, FAST, &[0x82, 0x12, 0xF1, 0x1A, 0x80, 0xAB]).is_ok());
        // Physical addressing bits other than functional are cut the same way.
        assert!(read(Mode::ReadOnly, FAST, &[0x02, 0x12, 0xF1, 0x1A, 0x80]).is_ok());
    }

    #[test]
    fn malformed_and_functional_telegrams_are_refused() {
        for tel in [
            &[][..],
            &[0x82],
            &[0x82, 0x12, 0xF1],
            // Says 4 data bytes, has 1: the interface would send zero bytes there.
            &[0x84, 0x12, 0xF1, 0x1A],
            &[0x80, 0x12, 0xF1],
            &[0x80, 0x12, 0xF1, 0x00, 0x00],
            &[0x80, 0x12, 0xF1, 0x05, 0x1A],
            // Data length zero.
            &[0x80, 0x12, 0xF1, 0x00, 0x00, 0x00],
            // Functional addressing, even for a harmless service.
            &[0xC1, 0xEF, 0xF1, 0x3E],
        ] {
            assert!(read(Mode::ReadOnly, FAST, tel).is_err(), "{tel:02X?}");
        }
    }

    #[test]
    fn start_session_only_in_default_session() {
        for ok in [&[0x10, 0x81][..], &[0x10, 0x01]] {
            let mut tel = vec![0x80 | ok.len() as u8, 0x12, 0xF1];
            tel.extend_from_slice(ok);
            assert!(read(Mode::ReadOnly, KWP_BMW, &tel).is_ok(), "{tel:02X?}");
        }
        for bad in [
            &[0x10][..],
            &[0x10, 0x85],
            &[0x10, 0x02],
            &[0x10, 0x03],
            &[0x10, 0x86],
            &[0x10, 0x89],
            &[0x10, 0x81, 0x00],
        ] {
            let mut tel = vec![0x80 | bad.len() as u8, 0x12, 0xF1];
            tel.extend_from_slice(bad);
            assert!(read(Mode::ReadOnly, KWP_BMW, &tel).is_err(), "{tel:02X?}");
        }
    }

    #[test]
    fn clear_needs_mode_and_a_clear_job() {
        let clear = [0x83, 0x12, 0xF1, 0x14, 0xFF, 0x00];
        let ctx = |job, class| Some((job, class));
        // Read-only: never, whatever the job.
        for c in [JobClass::Read, JobClass::Clear] {
            assert!(judge(Mode::ReadOnly, ctx("FS_LOESCHEN", c), Some(KWP_BMW), &clear).is_err());
        }
        // Read and clear: only while a clear job runs.
        assert!(
            judge(
                Mode::ReadAndClear,
                ctx("FS_LESEN", JobClass::Read),
                Some(KWP_BMW),
                &clear
            )
            .is_err()
        );
        assert!(judge(Mode::ReadAndClear, None, Some(KWP_BMW), &clear).is_err());
        assert!(
            judge(
                Mode::ReadAndClear,
                ctx("FS_LOESCHEN", JobClass::Clear),
                Some(KWP_BMW),
                &clear
            )
            .is_ok()
        );
        // Clear is not a licence for writes.
        let write = [0x83, 0x12, 0xF1, 0x2E, 0x01, 0x02];
        assert!(
            judge(
                Mode::ReadAndClear,
                ctx("FS_LOESCHEN", JobClass::Clear),
                Some(KWP_BMW),
                &write
            )
            .is_err()
        );
    }

    #[test]
    fn defining_a_read_list_is_for_status_jobs_only() {
        let define = [0x84, 0x12, 0xF1, 0x2C, 0x10, 0x00, 0x9E];
        let run = |job, class| judge(Mode::ReadOnly, Some((job, class)), Some(KWP_BMW), &define);
        assert!(run("STATUS_MOTORDREHZAHL", JobClass::Read).is_ok());
        assert!(run("status_messwerte", JobClass::Read).is_ok());
        assert!(run("FS_LESEN", JobClass::Read).is_err());
        assert!(run("IDENT", JobClass::Read).is_err());
        assert!(run("FS_LOESCHEN", JobClass::Clear).is_err());
        assert!(judge(Mode::ReadOnly, None, Some(KWP_BMW), &define).is_err());
    }

    #[test]
    fn kwp2000s_uses_the_fourth_byte_as_length() {
        assert!(read(Mode::ReadOnly, KWP_S, &[0x80, 0x12, 0xF1, 0x02, 0x1A, 0x80]).is_ok());
        assert!(read(Mode::ReadOnly, KWP_S, &[0x80, 0x12, 0xF1, 0x02, 0x2E, 0x80]).is_err());
        assert!(read(Mode::ReadOnly, KWP_S, &[0x80, 0x12, 0xF1, 0x00]).is_err());
        assert!(read(Mode::ReadOnly, KWP_S, &[0x80, 0x12, 0xF1, 0x04, 0x1A]).is_err());
        assert!(read(Mode::ReadOnly, KWP_S, &[0xC0, 0xEF, 0xF1, 0x01, 0x3E]).is_err());
    }

    #[test]
    fn ds2_is_judged_by_job_not_by_telegram() {
        let tel = [0x12, 0x04, 0x00, 0x00];
        let ok = |job: &str, class| judge(Mode::ReadOnly, Some((job, class)), Some(DS2), &tel);
        assert!(ok("IDENT", JobClass::Read).is_ok());
        assert!(ok("fs_lesen", JobClass::Read).is_ok());
        assert!(ok("INITIALISIERUNG", JobClass::Read).is_ok());
        // A STATUS_ job is fine for KWP but not on the short DS2 list.
        assert!(ok("STATUS_MOTOR", JobClass::Read).is_err());
        assert!(ok("STEUERN_X", JobClass::Read).is_err());
        // Outside a job, and too short to be a DS2 telegram.
        assert!(judge(Mode::ReadOnly, None, Some(DS2), &tel).is_err());
        assert!(
            judge(
                Mode::ReadOnly,
                Some(("IDENT", JobClass::Read)),
                Some(DS2),
                &[0x12, 0x04]
            )
            .is_err()
        );
        // The other DS2 concepts too.
        for c in [0x0001, 0x0005] {
            assert!(
                judge(
                    Mode::ReadOnly,
                    Some(("IDENT", JobClass::Read)),
                    Some(c),
                    &tel
                )
                .is_ok()
            );
        }
        // A clear job may send DS2 telegrams (the job gate only lets it run in read-and-clear).
        assert!(ok("FS_LOESCHEN", JobClass::Clear).is_ok());
    }

    #[test]
    fn unknown_concepts_and_missing_parameters_are_refused() {
        let tel = [0x82, 0x12, 0xF1, 0x1A, 0x80];
        for concept in [0x0000, 0x0002, 0x010B, 0x0200, 0xFFFF] {
            let err = read(Mode::ReadAndClear, concept, &tel).unwrap_err();
            assert!(err.contains("unknown comm concept"), "{err}");
        }
        assert!(judge(Mode::ReadOnly, None, None, &tel).is_err());
    }

    #[test]
    fn job_gate_patterns() {
        for job in [
            "INITIALISIERUNG",
            "ENDE",
            "INFO",
            "IDENT",
            "IDENTIFIKATION",
            "FS_LESEN",
            "fs_lesen_detail",
            "IS_LESEN",
            "IS_LESEN_DETAIL",
            "STATUS_MESSWERTE",
            "status_motordrehzahl",
            "AIF_LESEN",
            "SERIENNUMMER_LESEN",
            "ZIF_LESEN",
            "HW_REFERENZ_LESEN",
            "PRUEFSTEMPEL_LESEN",
            "DIAGNOSE_ENDE",
            "DIAGNOSE_AUFRECHT",
            "FAHRGESTELLNUMMER_LESEN",
            "_JOBS",
            "_TABLES",
            "OELSENSOR_LESEN",
            "c_fg_lesen",
        ] {
            assert_eq!(classify_job(job), Ok(JobClass::Read), "{job}");
        }
        for job in ["FS_LOESCHEN", "is_loeschen"] {
            assert_eq!(classify_job(job), Ok(JobClass::Clear), "{job}");
        }
        for job in [
            "STEUERN_LUEFTER",
            "STEUERN_X",
            "C_FG_SCHREIBEN",
            "CODIEREN",
            "FLASH_SCHREIBEN",
            "STEUERGERAETE_RESET",
            "FLASH_LESEN_UND_SCHREIBEN",
            "",
            "FS_LESEN_FUNKTIONAL",
            "STATUS_X_FUNKTIONAL",
            "FS_LOESCHEN_FUNKTIONAL",
            "IDENT_FUNKTIONAL",
        ] {
            assert!(classify_job(job).is_err(), "{job}");
        }
    }

    #[test]
    fn begin_job_follows_the_mode_and_latches() {
        let gate = Gate::new(Mode::ReadOnly);
        assert!(gate.begin_job("FS_LESEN").is_ok());
        gate.end_job();
        let err = gate.begin_job("FS_LOESCHEN").unwrap_err();
        assert!(err.contains("read-only"), "{err}");
        assert!(gate.latched().is_some());
        // Closed: even a harmless job is refused now.
        assert!(gate.begin_job("FS_LESEN").unwrap_err().contains("closed"));
        let refusals = gate.take_refusals();
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].job, "FS_LOESCHEN");
        assert_eq!(refusals[0].telegram_hex(), "");
        assert_eq!(gate.refusals(), 2);

        gate.reset();
        assert!(gate.latched().is_none());
        assert!(gate.begin_job("FS_LESEN").is_ok());

        let gate = Gate::new(Mode::ReadAndClear);
        assert!(gate.begin_job("FS_LOESCHEN").is_ok());
        assert!(gate.latched().is_none());
        assert!(gate.take_refusals().is_empty());
        assert_eq!(Mode::default(), Mode::ReadOnly);
    }

    #[test]
    fn first_refused_telegram_latches_until_reset() {
        let gate = Gate::new(Mode::ReadAndClear);
        gate.begin_job("STATUS_X").unwrap();
        let good = [0x82, 0x12, 0xF1, 0x1A, 0x80];
        let bad = [0x83, 0x12, 0xF1, 0x2E, 0x01, 0x02];
        assert!(gate.check_telegram(Some(KWP_BMW), &good).is_ok());
        assert!(gate.check_telegram(Some(KWP_BMW), &bad).is_err());
        // Latched: the good telegram is refused as well, without a second report.
        assert!(
            gate.check_telegram(Some(KWP_BMW), &good)
                .unwrap_err()
                .contains("closed")
        );
        let refusals = gate.take_refusals();
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].job, "STATUS_X");
        assert_eq!(refusals[0].telegram_hex(), "83 12 F1 2E 01 02");
        assert!(refusals[0].reason.contains("writeDataByIdentifier"));

        gate.reset();
        assert!(gate.check_telegram(Some(KWP_BMW), &good).is_ok());
    }

    #[test]
    fn long_telegrams_are_cut_in_reports() {
        let text = hex(&[0xAB; 70]);
        assert!(text.ends_with(" ..."));
        assert_eq!(text.split(' ').count(), 65);
    }

    /// Interface that records what reaches it.
    #[derive(Default)]
    struct Seen {
        transmitted: Vec<Vec<u8>>,
        frequent: Vec<Vec<u8>>,
        raw: Vec<Vec<u8>>,
        stopped: usize,
        parameters: Vec<Vec<u32>>,
        voltage: Vec<u32>,
    }

    struct Mock {
        seen: Rc<RefCell<Seen>>,
        pars: Vec<u32>,
    }

    impl Interface for Mock {
        fn interface_type(&self) -> &str {
            "MOCK"
        }
        fn interface_version(&self) -> u32 {
            1
        }
        fn connected(&self) -> bool {
            true
        }
        fn interface_connect(&mut self) -> IfResult<()> {
            Ok(())
        }
        fn interface_disconnect(&mut self) -> IfResult<()> {
            Ok(())
        }
        fn interface_reset(&mut self) -> IfResult<()> {
            Ok(())
        }
        fn interface_boot(&mut self) -> IfResult<()> {
            Ok(())
        }
        fn transmit_data(&mut self, request: &[u8]) -> IfResult<Vec<u8>> {
            self.seen.borrow_mut().transmitted.push(request.to_vec());
            Ok(vec![0x80, 0xF1, 0x12, 0x01, 0x5A])
        }
        fn transmit_frequent(&mut self, request: &[u8]) -> IfResult<()> {
            self.seen.borrow_mut().frequent.push(request.to_vec());
            Ok(())
        }
        fn receive_frequent(&mut self) -> IfResult<Vec<u8>> {
            Ok(Vec::new())
        }
        fn stop_frequent(&mut self) -> IfResult<()> {
            self.seen.borrow_mut().stopped += 1;
            Ok(())
        }
        fn raw_data(&mut self, request: &[u8]) -> IfResult<Vec<u8>> {
            self.seen.borrow_mut().raw.push(request.to_vec());
            Ok(Vec::new())
        }
        fn comm_parameter(&self) -> &[u32] {
            &self.pars
        }
        fn set_comm_parameter(&mut self, pars: Vec<u32>) -> IfResult<()> {
            self.seen.borrow_mut().parameters.push(pars.clone());
            self.pars = pars;
            Ok(())
        }
        fn comm_answer_len(&self) -> &[i16] {
            &[]
        }
        fn set_comm_answer_len(&mut self, _len: Vec<i16>) -> IfResult<()> {
            Ok(())
        }
        fn comm_repeats(&self) -> u32 {
            0
        }
        fn set_comm_repeats(&mut self, _repeats: u32) {}
        fn key_bytes(&mut self) -> IfResult<Vec<u8>> {
            Ok(Vec::new())
        }
        fn state(&mut self) -> IfResult<Vec<u8>> {
            Ok(Vec::new())
        }
        fn loop_test(&mut self) -> IfResult<u32> {
            Ok(0)
        }
        fn battery_voltage(&mut self) -> IfResult<i64> {
            Ok(12000)
        }
        fn ignition_voltage(&mut self) -> IfResult<i64> {
            Ok(12000)
        }
        fn get_port(&mut self, _index: u32) -> IfResult<i64> {
            Ok(0)
        }
        fn set_port(&mut self, _index: u32, _value: u32) -> IfResult<()> {
            Ok(())
        }
        fn set_program_voltage(&mut self, voltage: u32) -> IfResult<()> {
            self.seen.borrow_mut().voltage.push(voltage);
            Ok(())
        }
        fn switch_si_relais(&mut self, _time: u32) -> IfResult<()> {
            Ok(())
        }
    }

    fn gated(mode: Mode, concept: u32) -> (GatedInterface<Mock>, Rc<RefCell<Seen>>, Gate) {
        let seen = Rc::new(RefCell::new(Seen::default()));
        let mock = Mock {
            seen: seen.clone(),
            pars: vec![concept],
        };
        let gate = Gate::new(mode);
        gate.begin_job("STATUS_X").unwrap();
        (
            GatedInterface::new(Box::new(mock), gate.clone()),
            seen,
            gate,
        )
    }

    #[test]
    fn wrapper_passes_allowed_telegrams_on() {
        let (mut g, seen, gate) = gated(Mode::ReadOnly, KWP_BMW);
        let tel = [0x82, 0x12, 0xF1, 0x1A, 0x80];
        assert_eq!(
            g.transmit_data(&tel),
            Ok(vec![0x80, 0xF1, 0x12, 0x01, 0x5A])
        );
        assert_eq!(g.transmit_frequent(&tel), Ok(()));
        assert_eq!(g.raw_data(&[0xF1, 0x07]), Ok(Vec::new()));
        assert_eq!(g.interface_type(), "MOCK");
        assert_eq!(g.battery_voltage(), Ok(12000));
        let s = seen.borrow();
        assert_eq!(s.transmitted, [tel.to_vec()]);
        assert_eq!(s.frequent, [tel.to_vec()]);
        assert_eq!(s.raw, [vec![0xF1, 0x07]]);
        assert!(gate.latched().is_none());
    }

    #[test]
    fn wrapper_never_calls_the_inner_interface_for_refused_telegrams() {
        let (mut g, seen, gate) = gated(Mode::ReadOnly, KWP_BMW);
        let write = [0x83, 0x12, 0xF1, 0x2E, 0x01, 0x02];
        let ok = [0x82, 0x12, 0xF1, 0x1A, 0x80];
        assert_eq!(g.transmit_data(&write), Err(ErrorCode::EDIABAS_IFH_0006));
        // Latched: the harmless telegram is refused too, on every path.
        assert_eq!(g.transmit_data(&ok), Err(ErrorCode::EDIABAS_IFH_0006));
        assert_eq!(g.transmit_frequent(&ok), Err(ErrorCode::EDIABAS_IFH_0006));
        assert_eq!(g.raw_data(&[0xF1, 0x07]), Err(ErrorCode::EDIABAS_IFH_0006));
        let s = seen.borrow();
        assert!(s.transmitted.is_empty());
        assert!(s.frequent.is_empty());
        assert!(s.raw.is_empty());
        // A refusal also stops a running frequent telegram.
        assert!(s.stopped >= 1);
        drop(s);
        let r = gate.take_refusals();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].telegram, write);

        gate.reset();
        assert!(g.transmit_data(&ok).is_ok());
        assert_eq!(seen.borrow().transmitted, [ok.to_vec()]);
    }

    #[test]
    fn wrapper_refuses_frequent_and_raw_writes() {
        let (mut g, seen, _gate) = gated(Mode::ReadAndClear, FAST);
        assert_eq!(
            g.transmit_frequent(&[0x82, 0x12, 0xF1, 0x31, 0x01]),
            Err(ErrorCode::EDIABAS_IFH_0006)
        );
        let (mut g2, seen2, _) = gated(Mode::ReadAndClear, FAST);
        assert_eq!(g2.raw_data(&[0x01, 0x02]), Err(ErrorCode::EDIABAS_IFH_0006));
        assert!(seen.borrow().frequent.is_empty());
        assert!(seen2.borrow().raw.is_empty());
    }

    #[test]
    fn wrapper_uses_the_concept_the_job_set() {
        // Same bytes, different concept: KWP2000* reads the length from byte 3.
        let (mut g, seen, _gate) = gated(Mode::ReadOnly, KWP_S);
        assert!(
            g.transmit_data(&[0x80, 0x12, 0xF1, 0x02, 0x1A, 0x80])
                .is_ok()
        );
        assert_eq!(seen.borrow().transmitted.len(), 1);
        // Changing the parameters changes the judgement.
        assert!(g.set_comm_parameter(vec![0x0200]).is_ok());
        assert_eq!(
            g.transmit_data(&[0x80, 0x12, 0xF1, 0x02, 0x1A, 0x80]),
            Err(ErrorCode::EDIABAS_IFH_0006)
        );
        assert_eq!(seen.borrow().transmitted.len(), 1);
    }

    #[test]
    fn wrapper_clear_works_only_inside_a_clear_job() {
        let clear = [0x83, 0x12, 0xF1, 0x14, 0xFF, 0x00];
        let (mut g, seen, gate) = gated(Mode::ReadAndClear, KWP_BMW);
        // Running STATUS_X: refused.
        assert!(g.transmit_data(&clear).is_err());
        gate.reset();
        gate.end_job();
        gate.begin_job("FS_LOESCHEN").unwrap();
        assert!(g.transmit_data(&clear).is_ok());
        assert_eq!(seen.borrow().transmitted, [clear.to_vec()]);
        // Read-only: the job gate already stops it.
        let gate = Gate::new(Mode::ReadOnly);
        assert!(gate.begin_job("FS_LOESCHEN").is_err());
    }

    /// Parameters of concept 0x010C: tester present at 9.., start comm at 21..
    fn kwp_bmw_pars(tester_present: &[u8], start_comm: &[u8]) -> Vec<u32> {
        let mut p = vec![0u32; 34];
        p[0] = KWP_BMW;
        p[9] = tester_present.len() as u32;
        for (i, b) in tester_present.iter().enumerate() {
            p[10 + i] = u32::from(*b);
        }
        p[21] = start_comm.len() as u32;
        for (i, b) in start_comm.iter().enumerate() {
            p[22 + i] = u32::from(*b);
        }
        p
    }

    #[test]
    fn comm_parameter_telegrams_are_judged_too() {
        let (mut g, seen, gate) = gated(Mode::ReadOnly, FAST);
        let good = kwp_bmw_pars(&[0x81, 0x12, 0xF1, 0x3E], &[0x81, 0x12, 0xF1, 0x81]);
        assert!(g.set_comm_parameter(good.clone()).is_ok());
        assert_eq!(seen.borrow().parameters, [good]);

        // An SGBD that smuggles a write into the start communication telegram.
        let bad = kwp_bmw_pars(
            &[0x81, 0x12, 0xF1, 0x3E],
            &[0x83, 0x12, 0xF1, 0x2E, 0x01, 0x02],
        );
        assert_eq!(g.set_comm_parameter(bad), Err(ErrorCode::EDIABAS_IFH_0006));
        assert_eq!(seen.borrow().parameters.len(), 1);
        let r = gate.take_refusals();
        assert_eq!(r.len(), 1);
        assert!(
            r[0].reason.contains("start communication"),
            "{}",
            r[0].reason
        );
        // Latched.
        assert!(g.set_comm_parameter(vec![FAST]).is_err());
        assert_eq!(seen.borrow().parameters.len(), 1);

        // Other concepts carry no such telegrams.
        assert!(judge_comm_parameter(Mode::ReadOnly, &[FAST, 1, 2, 3]).is_ok());
        // Short parameter lists are left to the interface to reject.
        assert!(judge_comm_parameter(Mode::ReadOnly, &[KWP_BMW, 1, 2]).is_ok());
    }

    #[test]
    fn wrapper_blocks_programming_voltage_and_si_relay() {
        let (mut g, seen, gate) = gated(Mode::ReadAndClear, KWP_BMW);
        assert!(g.set_program_voltage(0).is_ok());
        assert!(g.set_program_voltage(120).is_err());
        assert_eq!(seen.borrow().voltage, [0]);
        assert!(gate.latched().is_some());
        gate.reset();
        assert!(g.switch_si_relais(10).is_err());
        assert!(g.set_port(1, 1).is_ok());
    }

    #[test]
    fn wrapper_works_on_boxed_trait_objects() {
        let seen = Rc::new(RefCell::new(Seen::default()));
        let mock: Box<dyn Interface> = Box::new(Mock {
            seen: seen.clone(),
            pars: vec![KWP_BMW],
        });
        let gate = Gate::new(Mode::ReadOnly);
        let mut g: Box<dyn Interface> = Box::new(GatedInterface::new(mock, gate));
        assert!(g.transmit_data(&[0x82, 0x12, 0xF1, 0x1A, 0x80]).is_ok());
        assert_eq!(seen.borrow().transmitted.len(), 1);
    }

    // --- generic backend (OBD-II and plain KWP2000, no SGBD) ---

    /// Functional OBD-II request: format 0xC0 + length, target 0x33, tester 0xF1.
    fn obd(data: &[u8]) -> Vec<u8> {
        let mut t = vec![0xC0 | data.len() as u8, 0x33, 0xF1];
        t.extend_from_slice(data);
        t
    }

    /// Physical KWP2000 request to `addr`.
    fn phys(addr: u8, data: &[u8]) -> Vec<u8> {
        let mut t = vec![0x80 | data.len() as u8, addr, 0xF1];
        t.extend_from_slice(data);
        t
    }

    #[test]
    fn generic_obd2_reads_pass_in_read_only_mode() {
        for data in [
            &[0x81][..],
            &[0x82],
            &[0x01, 0x00],
            &[0x01, 0x0C],
            &[0x01, 0x0C, 0x0D, 0x05, 0x04, 0x11, 0x42],
            &[0x02, 0x0C, 0x00],
            &[0x03],
            &[0x07],
            &[0x09, 0x02],
        ] {
            assert_eq!(
                judge_generic(Mode::ReadOnly, false, &obd(data)),
                Ok(()),
                "{data:02X?}"
            );
        }
    }

    #[test]
    fn generic_obd2_mode_04_needs_read_and_clear_and_an_explicit_clear() {
        let tel = obd(&[0x04]);
        assert!(judge_generic(Mode::ReadOnly, false, &tel).is_err());
        // Read-only stays closed even when a clear is claimed.
        assert!(judge_generic(Mode::ReadOnly, true, &tel).is_err());
        // Read-and-clear alone is not enough.
        assert!(judge_generic(Mode::ReadAndClear, false, &tel).is_err());
        assert_eq!(judge_generic(Mode::ReadAndClear, true, &tel), Ok(()));
        // Mode 04 with extra bytes is not a clear.
        assert!(judge_generic(Mode::ReadAndClear, true, &obd(&[0x04, 0x01])).is_err());
    }

    #[test]
    fn generic_obd2_address_refuses_everything_else() {
        for data in [
            &[0x00][..],
            &[0x01],
            &[0x01, 1, 2, 3, 4, 5, 6, 7],
            &[0x02, 0x0C],
            &[0x03, 0x00],
            &[0x05, 0x01, 0x01],
            &[0x06, 0x01],
            &[0x08, 0x01],
            &[0x0A],
            &[0x09],
            &[0x10, 0x85],
            &[0x11, 0x01],
            &[0x14, 0xFF, 0x00],
            &[0x18, 0x02, 0xFF, 0x00],
            &[0x1A, 0x80],
            &[0x22, 0xF1, 0x90],
            &[0x27, 0x01],
            &[0x2E, 0xF1, 0x90, 0x00],
            &[0x31, 0x01, 0x00],
            &[0x3B, 0x01],
            &[0x34, 0x00],
            &[0x3E],
        ] {
            for (mode, clearing) in [
                (Mode::ReadOnly, false),
                (Mode::ReadAndClear, false),
                (Mode::ReadAndClear, true),
            ] {
                assert!(
                    judge_generic(mode, clearing, &obd(data)).is_err(),
                    "{data:02X?} {mode:?}"
                );
            }
        }
    }

    #[test]
    fn generic_functional_addressing_only_to_0x33() {
        // Harmless service, functional format byte, wrong target.
        for target in [0x00, 0x12, 0x32, 0x34, 0xEF, 0xF1, 0xFF] {
            let tel = [0xC1, target, 0xF1, 0x3E];
            assert!(
                judge_generic(Mode::ReadOnly, false, &tel).is_err(),
                "{target:#x}"
            );
        }
        // OBD-II modes to a physical address are refused: this is the
        // allowlist of the functional address only.
        for data in [&[0x01, 0x0C][..], &[0x03], &[0x07], &[0x09, 0x02], &[0x04]] {
            assert!(judge_generic(Mode::ReadAndClear, true, &phys(0x12, data)).is_err());
        }
        // The old SGBD path still refuses functional telegrams outright.
        assert!(read(Mode::ReadOnly, KWP_BMW, &obd(&[0x01, 0x0C])).is_err());
    }

    #[test]
    fn generic_kwp2000_reads_pass_to_physical_addresses() {
        for data in [
            &[0x81][..],
            &[0x82],
            &[0x1A, 0x80],
            &[0x1A, 0x86],
            &[0x18, 0x02, 0xFF, 0x00],
            &[0x21, 0x01],
            &[0x22, 0xF1, 0x90],
            &[0x3E],
            &[0x10, 0x81],
            &[0x10, 0x01],
        ] {
            assert_eq!(
                judge_generic(Mode::ReadOnly, false, &phys(0x12, data)),
                Ok(()),
                "{data:02X?}"
            );
        }
    }

    #[test]
    fn generic_kwp2000_writing_services_are_refused() {
        for sid in [
            0x11, 0x23, 0x27, 0x28, 0x2C, 0x2E, 0x2F, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36,
            0x37, 0x3B, 0x3D, 0x85, 0x00, 0xFF,
        ] {
            for (mode, clearing) in [(Mode::ReadOnly, false), (Mode::ReadAndClear, true)] {
                assert!(
                    judge_generic(mode, clearing, &phys(0x12, &[sid, 0x01, 0x02])).is_err(),
                    "{sid:#04x} {mode:?}"
                );
            }
        }
        // Sessions: only the default session.
        for opt in [0x00, 0x02, 0x80, 0x82, 0x85, 0x86, 0x90, 0xFA] {
            assert!(
                judge_generic(Mode::ReadAndClear, true, &phys(0x12, &[0x10, opt])).is_err(),
                "{opt:#04x}"
            );
        }
        assert!(judge_generic(Mode::ReadOnly, false, &phys(0x12, &[0x10])).is_err());
    }

    #[test]
    fn generic_kwp2000_clear_needs_read_and_clear_clearing_and_group_ff00() {
        let all = phys(0x12, &[0x14, 0xFF, 0x00]);
        assert!(judge_generic(Mode::ReadOnly, false, &all).is_err());
        assert!(judge_generic(Mode::ReadOnly, true, &all).is_err());
        assert!(judge_generic(Mode::ReadAndClear, false, &all).is_err());
        assert_eq!(judge_generic(Mode::ReadAndClear, true, &all), Ok(()));
        for data in [
            &[0x14][..],
            &[0x14, 0xFF],
            &[0x14, 0x00, 0x00],
            &[0x14, 0x12, 0x34],
            &[0x14, 0xFF, 0x00, 0x00],
        ] {
            assert!(
                judge_generic(Mode::ReadAndClear, true, &phys(0x12, data)).is_err(),
                "{data:02X?}"
            );
        }
    }

    #[test]
    fn generic_gate_has_no_define_list_right() {
        // 0x2C is only for STATUS_* jobs of the SGBD path.
        assert!(judge_generic(Mode::ReadAndClear, true, &phys(0x12, &[0x2C, 0x01])).is_err());
    }

    #[test]
    fn generic_malformed_telegrams_are_refused() {
        for tel in [
            &[][..],
            &[0xC1],
            &[0xC1, 0x33],
            &[0xC1, 0x33, 0xF1],
            // Says 4 data bytes, has 1.
            &[0xC4, 0x33, 0xF1, 0x01],
            &[0xC0, 0x33, 0xF1, 0x00, 0x00, 0x00],
        ] {
            assert!(
                judge_generic(Mode::ReadOnly, false, tel).is_err(),
                "{tel:02X?}"
            );
        }
        // Length byte variants are read like the interface does.
        assert!(
            judge_generic(Mode::ReadOnly, false, &[0xC0, 0x33, 0xF1, 0x02, 0x01, 0x0C]).is_ok()
        );
        assert!(
            judge_generic(Mode::ReadOnly, false, &[0xC0, 0x33, 0xF1, 0x02, 0x08, 0x01]).is_err()
        );
    }

    #[test]
    fn gate_check_generic_latches_and_clear_window() {
        let gate = Gate::new(Mode::ReadAndClear);
        assert!(gate.check_generic(&obd(&[0x01, 0x0C])).is_ok());
        // Mode 04 outside a clear: refused, latches.
        assert!(gate.check_generic(&obd(&[0x04])).is_err());
        assert!(gate.latched().is_some());
        assert!(gate.check_generic(&obd(&[0x01, 0x0C])).is_err());
        assert_eq!(gate.take_refusals().len(), 1);
        gate.reset();

        assert!(gate.begin_clear("OBD-II clear").is_ok());
        assert!(gate.check_generic(&obd(&[0x04])).is_ok());
        gate.end_job();
        assert!(gate.check_generic(&obd(&[0x04])).is_err());
    }

    #[test]
    fn gate_begin_clear_is_refused_in_read_only_mode() {
        let gate = Gate::new(Mode::ReadOnly);
        let err = gate.begin_clear("OBD-II clear").unwrap_err();
        assert!(err.contains("read-only"), "{err}");
        assert!(gate.latched().is_some());
        // Latched: a harmless read is refused afterwards, begin_clear too.
        assert!(gate.check_generic(&obd(&[0x03])).is_err());
        assert!(gate.begin_clear("again").is_err());
        let refusals = gate.take_refusals();
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].job, "OBD-II clear");
    }
}

#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    const KWP_BMW: u32 = 0x010C;
    const KWP_S: u32 = 0x010D;
    const FAST: u32 = 0x010F;

    /// Services that write, clear, reset, unlock or change the ECU.
    /// None of them is on the read-only allow list.
    const WRITING_SIDS: &[u8] = &[0x11, 0x14, 0x27, 0x2E, 0x31, 0x34, 0x35, 0x36, 0x37, 0x3B];

    fn any_mode() -> impl Strategy<Value = Mode> {
        prop_oneof![Just(Mode::ReadOnly), Just(Mode::ReadAndClear)]
    }

    fn any_class() -> impl Strategy<Value = JobClass> {
        prop_oneof![Just(JobClass::Read), Just(JobClass::Clear)]
    }

    /// Any comm concept, biased towards the ones the gate knows.
    fn any_concept() -> impl Strategy<Value = Option<u32>> {
        prop::option::of(prop_oneof![
            any::<u32>(),
            Just(KWP_BMW),
            Just(KWP_S),
            Just(FAST),
            Just(0x0110),
            Just(0x0006),
        ])
    }

    fn any_ctx() -> impl Strategy<Value = Option<(String, JobClass)>> {
        prop::option::of((any::<String>(), any_class()))
    }

    /// BMW-FAST / KWP2000 BMW style telegram: format byte carries the length.
    fn fast_telegram(sid: u8, rest: &[u8]) -> Vec<u8> {
        let len = 1 + rest.len() as u8; // rest is at most 40 bytes
        let mut t = vec![0x80 | len, 0x12, 0xF1, sid];
        t.extend_from_slice(rest);
        t
    }

    /// KWP2000 standard telegram: length byte at position 3.
    fn kwp_s_telegram(sid: u8, rest: &[u8]) -> Vec<u8> {
        let len = 1 + rest.len() as u8;
        let mut t = vec![0x80, 0x12, 0xF1, len, sid];
        t.extend_from_slice(rest);
        t
    }

    proptest! {
        #[test]
        fn judge_arbitrary_input_never_panics(
            mode in any_mode(),
            ctx in any_ctx(),
            concept in any_concept(),
            tel in proptest::collection::vec(any::<u8>(), 0..64),
        ) {
            let ctx = ctx.as_ref().map(|(job, class)| (job.as_str(), *class));
            let _ = judge(mode, ctx, concept, &tel);
        }

        #[test]
        fn read_only_refuses_writing_services_on_kwp_concepts(
            sid in prop::sample::select(WRITING_SIDS.to_vec()),
            rest in proptest::collection::vec(any::<u8>(), 0..=40),
            concept in prop::sample::select(vec![KWP_BMW, KWP_S, FAST]),
            ctx in any_ctx(),
        ) {
            let tel = if concept == KWP_S {
                kwp_s_telegram(sid, &rest)
            } else {
                fast_telegram(sid, &rest)
            };
            let ctx = ctx.as_ref().map(|(job, class)| (job.as_str(), *class));
            prop_assert!(
                judge(Mode::ReadOnly, ctx, Some(concept), &tel).is_err(),
                "sid {sid:#04X} concept {concept:#06X} {tel:02X?}"
            );
        }

        #[test]
        fn read_only_refuses_security_and_session_sids_on_kwp_concepts(
            sid in prop_oneof![Just(0x27u8), Just(0x31u8), 0x34u8..=0x37u8],
            rest in proptest::collection::vec(any::<u8>(), 0..=40),
            concept in prop::sample::select(vec![KWP_BMW, KWP_S, FAST]),
        ) {
            let tel = if concept == KWP_S {
                kwp_s_telegram(sid, &rest)
            } else {
                fast_telegram(sid, &rest)
            };
            prop_assert!(
                judge(Mode::ReadOnly, Some(("FS_LESEN", JobClass::Read)), Some(concept), &tel)
                    .is_err(),
                "sid {sid:#04X} concept {concept:#06X}"
            );
        }

        #[test]
        fn generic_read_only_never_allows_clearing_or_writing(
            data in proptest::collection::vec(any::<u8>(), 1..=12),
            target in any::<u8>(),
            functional in any::<bool>(),
        ) {
            let mut tel = vec![(if functional { 0xC0 } else { 0x80 }) | data.len() as u8, target, 0xF1];
            tel.extend_from_slice(&data);
            // `clearing` claimed in read-only mode changes nothing.
            for clearing in [false, true] {
                if judge_generic(Mode::ReadOnly, clearing, &tel).is_ok() {
                    let sid = data[0];
                    prop_assert!(
                        !matches!(sid, 0x04 | 0x14 | 0x11 | 0x27 | 0x2C | 0x2E | 0x2F | 0x30 | 0x31
                            | 0x32 | 0x33 | 0x34 | 0x35 | 0x36 | 0x37 | 0x3B | 0x3D | 0x85),
                        "{tel:02X?}"
                    );
                    // Functional format bit only to the OBD-II address.
                    prop_assert!(!functional || target == OBD2_FUNCTIONAL, "{tel:02X?}");
                }
            }
        }
    }
}
