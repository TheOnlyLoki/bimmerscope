//! Diagnostics worker. Owns the BEST/2 runtime on its own thread: the caller
//! sends `Command`s and drains `Event`s, so a scan never blocks drawing.
//!
//! Every job goes through the safety gate (`crate::gate`) and every telegram
//! through the gated interface, see there.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use best::{Ediabas, ResultSet, ResultValue};
use sgbd::Sgbd;

use crate::gate::{Gate, GatedInterface, Mode};
use crate::live::Catalog;
use crate::modules::{self, Module};

const JOB_READ_FAULTS: &str = "FS_LESEN";
const JOB_CLEAR_FAULTS: &str = "FS_LOESCHEN";
/// Job the runner itself runs to find the variant of a group file.
const JOB_IDENT: &str = "IDENTIFIKATION";
const F_ORT_NR: &str = "F_ORT_NR";
pub const NO_ADAPTER: &str = "No adapter connected. Plug in the cable, or start with --sim <file>.";
/// One polling round takes at least this long, so a fast ECU is not hammered.
const LIVE_ROUND: Duration = Duration::from_millis(250);
/// A live job that fails this often in a row is dropped from the round.
const LIVE_MAX_ERRORS: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// Fault location number, shown as hex.
    pub code: u32,
    pub text: String,
    pub symptom: String,
    /// Stored but not active right now (F_VORHANDEN_TEXT).
    pub present: String,
    pub warning: String,
}

#[derive(Debug, Clone)]
pub enum Command {
    Scan,
    ReadFaults(String),
    /// Needs `Mode::ReadAndClear`. In read-only mode the gate refuses it.
    ClearFaults(String),
    /// Resolve the module's variant and describe its jobs, for the live data presets.
    Catalog(String),
    /// Poll `jobs` (job, arguments) of the module in a loop until `StopLive` or
    /// any other command. `run` tags the events of this run.
    Live {
        run: u64,
        group: String,
        jobs: Vec<(String, String)>,
    },
    StopLive,
    /// Reopen the safety gate after a refusal. Only the user sends this.
    ResetGate,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `done` of `total` modules checked. `done == total` ends the scan.
    ScanProgress {
        done: usize,
        total: usize,
        current_name: String,
    },
    ModuleFound {
        id: String,
        variant: String,
        fault_count: usize,
    },
    ModuleMissing {
        id: String,
    },
    Faults {
        id: String,
        faults: Vec<Fault>,
    },
    Cleared {
        id: String,
        ok: bool,
        message: String,
    },
    /// `id` is empty for errors not tied to one module.
    Error {
        id: String,
        message: String,
    },
    Catalog {
        group: String,
        catalog: Result<Catalog, String>,
    },
    /// Results of one live job: (job, result name, value), every named result
    /// but the binary telegrams. `round_end` closes a polling round.
    LiveValues {
        run: u64,
        values: Vec<(String, String, ResultValue)>,
        at: Instant,
        round_end: bool,
    },
    /// A live job failed. `skipped`: it failed too often and is not polled any more.
    LiveError {
        run: u64,
        job: String,
        message: String,
        skipped: bool,
    },
    /// The live loop ended. `reason` is set when it was not asked to stop.
    LiveStopped {
        run: u64,
        reason: Option<String>,
    },
    /// The safety gate refused a job or a telegram and is closed now. `job`
    /// is the job that was running, `telegram_hex` is empty when the job itself
    /// was refused. Reported once per closing.
    GateRefused {
        job: String,
        telegram_hex: String,
        reason: String,
    },
    /// The user reopened the gate.
    GateReset,
}

impl Event {
    /// Events for the Live data tab, not for the fault memory.
    pub fn is_live(&self) -> bool {
        matches!(
            self,
            Event::Catalog { .. }
                | Event::LiveValues { .. }
                | Event::LiveError { .. }
                | Event::LiveStopped { .. }
        )
    }
}

/// What the worker may do to the car. See `crate::gate`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub mode: Mode,
}

/// Caller side of the worker: send commands, drain events. Dropping it ends
/// the worker.
pub struct Worker {
    tx: Sender<Command>,
    rx: Receiver<Event>,
}

impl Worker {
    /// False when the worker is gone.
    pub fn send(&self, cmd: Command) -> bool {
        self.tx.send(cmd).is_ok()
    }

    pub fn try_recv(&self) -> Option<Event> {
        self.rx.try_recv().ok()
    }

    /// Waits for the next event. `None` on timeout or when the worker is gone.
    pub fn recv_timeout(&self, wait: Duration) -> Option<Event> {
        self.rx.recv_timeout(wait).ok()
    }
}

/// Starts the worker. It builds its own `Ediabas` and, with `make_iface`, its
/// interface on its own thread, because interfaces are not `Send`. The
/// interface is wrapped in the telegram gate. `None` from `make_iface` means
/// no adapter: jobs then answer "No adapter connected".
pub fn spawn(
    ecu_dir: PathBuf,
    make_iface: impl FnOnce() -> Option<Box<dyn best::Interface>> + Send + 'static,
    options: Options,
) -> Worker {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    thread::spawn(move || {
        let gate = Gate::new(options.mode);
        let mut ed = Ediabas::new(ecu_dir);
        if let Some(iface) = make_iface() {
            ed.set_interface(Box::new(GatedInterface::new(iface, gate.clone())));
        }
        let mut s = Session {
            ed,
            gate,
            tx: ev_tx,
        };
        // A command that ended a live loop is handled before waiting for the next.
        let mut pending = None;
        loop {
            let cmd = match pending.take() {
                Some(cmd) => cmd,
                None => match cmd_rx.recv() {
                    Ok(cmd) => cmd,
                    Err(_) => break,
                },
            };
            let alive = match cmd {
                Command::Scan => s.scan(),
                Command::ReadFaults(id) => s.read_faults(&id),
                Command::ClearFaults(id) => s.clear_faults(&id),
                Command::Catalog(group) => s.catalog(&group),
                Command::Live { run, group, jobs } => match s.live(&cmd_rx, run, &group, &jobs) {
                    Flow::Idle => true,
                    Flow::Next(cmd) => {
                        pending = Some(cmd);
                        true
                    }
                    Flow::Quit => false,
                },
                Command::StopLive => true,
                Command::ResetGate => {
                    s.gate.reset();
                    s.emit(Event::GateReset)
                }
            };
            if !alive {
                break;
            }
        }
    });
    Worker {
        tx: cmd_tx,
        rx: ev_rx,
    }
}

fn blocked(reason: &str) -> String {
    format!("Blocked by the safety gate: {reason}")
}

/// Modules whose group file exists in the ECU directory, in list order.
fn available(dir: &Path) -> Vec<&'static Module> {
    let names: HashSet<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect();
    modules::MODULES
        .iter()
        .filter(|m| names.contains(&format!("{}.grp", m.id)))
        .collect()
}

/// Case-insensitive file lookup in the ECU directory.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
        .map(|e| e.path())
}

/// How a live loop ended.
enum Flow {
    /// Stopped on request.
    Idle,
    /// Another command interrupted it. Run that next.
    Next(Command),
    /// The caller is gone.
    Quit,
}

/// State of the worker thread: the runner, the gate it runs under, the event channel.
struct Session {
    ed: Ediabas,
    gate: Gate,
    tx: Sender<Event>,
}

impl Session {
    /// Returns false when the caller is gone.
    fn emit(&self, ev: Event) -> bool {
        self.tx.send(ev).is_ok()
    }

    /// Reports what the gate refused since the last call.
    fn report_refusals(&self) -> bool {
        self.gate.take_refusals().into_iter().all(|r| {
            self.emit(Event::GateRefused {
                telegram_hex: r.telegram_hex(),
                job: r.job,
                reason: r.reason,
            })
        })
    }

    /// Job gate: reports and explains a refusal.
    fn begin(&self, job: &str) -> Result<(), String> {
        self.gate.begin_job(job).map_err(|reason| {
            self.report_refusals();
            blocked(&reason)
        })
    }

    /// Runs one job on the loaded SGBD, through the job gate. A refused
    /// telegram fails the job even if the job traps the error.
    fn exec(&mut self, job: &str, args: &str) -> Result<Vec<ResultSet>, String> {
        self.begin(job)?;
        let before = self.gate.refusals();
        let result = self.ed.execute_job(job, args, "");
        self.gate.end_job();
        self.report_refusals();
        if self.gate.refusals() != before
            && let Some(reason) = self.gate.latched()
        {
            return Err(blocked(&reason));
        }
        result.map_err(|e| e.to_string())
    }

    /// Resolves the module's group file to its variant, which runs the
    /// IDENTIFIKATION job (through the gate) unless it is known already.
    fn resolve(&mut self, id: &str) -> Result<(), String> {
        self.begin(JOB_IDENT)?;
        let before = self.gate.refusals();
        let result = self.ed.resolve_sgbd(id);
        self.gate.end_job();
        self.report_refusals();
        if self.gate.refusals() != before
            && let Some(reason) = self.gate.latched()
        {
            return Err(blocked(&reason));
        }
        result.map_err(|e| e.to_string())
    }

    /// Resolves the module's group file and runs one job on it.
    fn run_job(&mut self, id: &str, job: &str) -> Result<Vec<ResultSet>, String> {
        if self.ed.iface_mut().is_none() {
            return Err(NO_ADAPTER.into());
        }
        self.resolve(id)?;
        self.exec(job, "")
    }

    fn scan(&mut self) -> bool {
        let list = available(self.ed.ecu_dir());
        let total = list.len();
        if self.ed.iface_mut().is_none() {
            let progress = Event::ScanProgress {
                done: 0,
                total: 0,
                current_name: String::new(),
            };
            let error = Event::Error {
                id: String::new(),
                message: NO_ADAPTER.into(),
            };
            return self.emit(progress) && self.emit(error);
        }
        for (done, m) in list.iter().enumerate() {
            if !self.emit(Event::ScanProgress {
                done,
                total,
                current_name: m.name_en.into(),
            }) {
                return false;
            }
            let ev = match self.run_job(m.id, JOB_READ_FAULTS) {
                Ok(sets) => {
                    let first = sets
                        .first()
                        .map(|s| text(s, "VARIANTE"))
                        .unwrap_or_default();
                    let variant = if first.is_empty() {
                        self.ed.variant_name()
                    } else {
                        first
                    };
                    Event::ModuleFound {
                        id: m.id.into(),
                        variant,
                        fault_count: parse_faults(&sets).len(),
                    }
                }
                // A closed gate would make every module look silent: say so and stop.
                Err(_) if self.gate.latched().is_some() => {
                    let reason = self.gate.latched().unwrap_or_default();
                    let error = Event::Error {
                        id: String::new(),
                        message: format!("Scan stopped by the safety gate: {reason}"),
                    };
                    let end = Event::ScanProgress {
                        done: total,
                        total,
                        current_name: String::new(),
                    };
                    return self.emit(error) && self.emit(end);
                }
                Err(_) => Event::ModuleMissing { id: m.id.into() },
            };
            if !self.emit(ev) {
                return false;
            }
        }
        self.emit(Event::ScanProgress {
            done: total,
            total,
            current_name: String::new(),
        })
    }

    fn read_faults(&mut self, id: &str) -> bool {
        let ev = match self.run_job(id, JOB_READ_FAULTS) {
            Ok(sets) => Event::Faults {
                id: id.into(),
                faults: parse_faults(&sets),
            },
            Err(message) => Event::Error {
                id: id.into(),
                message,
            },
        };
        self.emit(ev)
    }

    fn clear_faults(&mut self, id: &str) -> bool {
        let ev = match self.run_job(id, JOB_CLEAR_FAULTS) {
            Ok(sets) => {
                let status = sets
                    .iter()
                    .rev()
                    .map(|s| text(s, "JOB_STATUS"))
                    .find(|t| !t.is_empty())
                    .unwrap_or_default();
                let ok = status.is_empty() || status == "OKAY";
                Event::Cleared {
                    id: id.into(),
                    ok,
                    message: if ok { String::new() } else { status },
                }
            }
            Err(message) => Event::Cleared {
                id: id.into(),
                ok: false,
                message,
            },
        };
        self.emit(ev)
    }

    fn load_catalog(&mut self, group: &str) -> Result<Catalog, String> {
        if self.ed.iface_mut().is_none() {
            return Err(NO_ADAPTER.into());
        }
        self.resolve(group)?;
        let variant = self.ed.variant_name();
        let file = format!("{variant}.prg");
        let path =
            find_file(self.ed.ecu_dir(), &file).ok_or_else(|| format!("{file} not found"))?;
        let sgbd = Sgbd::open(&path).map_err(|e| e.to_string())?;
        Ok(Catalog::from_sgbd(group, &variant, &sgbd))
    }

    fn catalog(&mut self, group: &str) -> bool {
        let catalog = self.load_catalog(group);
        self.emit(Event::Catalog {
            group: group.into(),
            catalog,
        })
    }

    /// Runs one live job. Every named result but the binary telegrams comes back.
    fn live_job(
        &mut self,
        job: &str,
        args: &str,
    ) -> Result<Vec<(String, String, ResultValue)>, String> {
        let sets = self.exec(job, args)?;
        let status = sets
            .iter()
            .rev()
            .map(|s| text(s, "JOB_STATUS"))
            .find(|t| !t.is_empty());
        if let Some(status) = status
            && status != "OKAY"
        {
            return Err(status);
        }
        Ok(sets
            .iter()
            .skip(1)
            .flat_map(|s| s.0.iter())
            .filter(|d| !d.name.starts_with('_') && !matches!(d.value, ResultValue::Bytes(_)))
            .map(|d| (job.to_string(), d.name.clone(), d.value.clone()))
            .collect())
    }

    /// Polls the jobs round after round. Looks for a new command between jobs,
    /// so Stop and tab changes act within one job time.
    fn live(
        &mut self,
        rx: &Receiver<Command>,
        run: u64,
        group: &str,
        jobs: &[(String, String)],
    ) -> Flow {
        let stopped = |s: &Self, reason: Option<String>| s.emit(Event::LiveStopped { run, reason });
        // The loop ends: tell the caller, then hand on the command that ended it.
        let interrupted = |s: &Self, cmd: Command| {
            let alive = stopped(s, None);
            match cmd {
                Command::StopLive if alive => Flow::Idle,
                cmd if alive => Flow::Next(cmd),
                _ => Flow::Quit,
            }
        };
        let failed = |s: &Self, reason: String| {
            if stopped(s, Some(reason)) {
                Flow::Idle
            } else {
                Flow::Quit
            }
        };
        if self.ed.iface_mut().is_none() {
            return failed(self, NO_ADAPTER.into());
        }
        if let Err(e) = self.resolve(group) {
            return failed(self, e);
        }
        let mut errors = vec![0u32; jobs.len()];
        loop {
            let round = Instant::now();
            let mut polled = 0;
            for (i, (job, args)) in jobs.iter().enumerate() {
                match rx.try_recv() {
                    Ok(cmd) => return interrupted(self, cmd),
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => return Flow::Quit,
                }
                if errors[i] >= LIVE_MAX_ERRORS {
                    continue;
                }
                polled += 1;
                let ev = match self.live_job(job, args) {
                    Ok(values) => {
                        errors[i] = 0;
                        Event::LiveValues {
                            run,
                            values,
                            at: Instant::now(),
                            round_end: false,
                        }
                    }
                    // A closed gate ends the run: polling on would only fail.
                    Err(_) if self.gate.latched().is_some() => {
                        let reason = self.gate.latched().unwrap_or_default();
                        return failed(self, format!("Stopped by the safety gate: {reason}"));
                    }
                    Err(message) => {
                        errors[i] += 1;
                        Event::LiveError {
                            run,
                            job: job.clone(),
                            message,
                            skipped: errors[i] >= LIVE_MAX_ERRORS,
                        }
                    }
                };
                if !self.emit(ev) {
                    return Flow::Quit;
                }
            }
            if polled == 0 {
                return failed(self, "The module does not answer.".into());
            }
            let end = Event::LiveValues {
                run,
                values: Vec::new(),
                at: Instant::now(),
                round_end: true,
            };
            if !self.emit(end) {
                return Flow::Quit;
            }
            match rx.recv_timeout(LIVE_ROUND.saturating_sub(round.elapsed())) {
                Ok(cmd) => return interrupted(self, cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Flow::Quit,
            }
        }
    }
}

/// Faults are the result sets after set 0 that carry `F_ORT_NR`.
pub fn parse_faults(sets: &[ResultSet]) -> Vec<Fault> {
    sets.iter()
        .skip(1)
        .filter(|s| s.get(F_ORT_NR).is_some())
        .map(|s| Fault {
            code: match s.get(F_ORT_NR).map(|d| &d.value) {
                Some(ResultValue::Int(v)) => u32::try_from(*v).unwrap_or(0),
                _ => 0,
            },
            text: text(s, "F_ORT_TEXT"),
            symptom: text(s, "F_SYMPTOM_TEXT"),
            present: text(s, "F_VORHANDEN_TEXT"),
            warning: text(s, "F_WARNUNG_TEXT"),
        })
        .collect()
}

/// String value of a result, or "" when missing.
fn text(set: &ResultSet, name: &str) -> String {
    match set.get(name).map(|d| &d.value) {
        Some(ResultValue::Str(s)) => s.trim().to_string(),
        Some(ResultValue::Int(v)) => v.to_string(),
        _ => String::new(),
    }
}

pub fn code_hex(code: u32) -> String {
    format!("0x{code:04X}")
}

#[cfg(test)]
mod tests {
    use best::{ResultData, ResultType};

    use super::*;

    fn set(items: &[(&str, ResultValue)]) -> ResultSet {
        let mut s = ResultSet::default();
        for (name, value) in items {
            s.set(ResultData::new(ResultType::S, *name, value.clone()));
        }
        s
    }

    fn s(v: &str) -> ResultValue {
        ResultValue::Str(v.into())
    }

    #[test]
    fn parses_faults_from_result_sets() {
        let system = set(&[
            ("VARIANTE", s("PDC_65_2")),
            ("F_ORT_NR", ResultValue::Int(1)),
        ]);
        let fault = set(&[
            ("F_ORT_NR", ResultValue::Int(0x2A8F)),
            ("F_ORT_TEXT", s("Fehlerort: CAN-High")),
            ("F_SYMPTOM_TEXT", s("kein Signal oder Wert")),
            ("F_VORHANDEN_TEXT", s("Fehler momentan nicht vorhanden")),
            ("F_WARNUNG_TEXT", s("Keine Warnlampe")),
        ]);
        let trailer = set(&[("JOB_STATUS", s("OKAY"))]);
        let bare = set(&[("F_ORT_NR", ResultValue::Int(0xE205))]);

        let faults = parse_faults(&[system, fault, trailer, bare]);

        assert_eq!(faults.len(), 2);
        assert_eq!(faults[0].code, 0x2A8F);
        assert_eq!(code_hex(faults[0].code), "0x2A8F");
        assert_eq!(faults[0].text, "Fehlerort: CAN-High");
        assert_eq!(faults[0].symptom, "kein Signal oder Wert");
        assert_eq!(faults[0].present, "Fehler momentan nicht vorhanden");
        assert_eq!(faults[0].warning, "Keine Warnlampe");
        assert_eq!(code_hex(faults[1].code), "0xE205");
        assert_eq!(faults[1].text, "");
        assert_eq!(faults[1].present, "");
    }

    #[test]
    fn no_fault_sets_means_no_faults() {
        assert!(parse_faults(&[set(&[("VARIANTE", s("X"))])]).is_empty());
        assert!(parse_faults(&[]).is_empty());
    }
}
