//! Feeds the `telemetry` crate (MCAP file, Foxglove live view) from the events
//! of the diagnostics worker.
//!
//! [`Converter`] turns one [`Event`] into [`Record`]s and has no I/O.
//! [`Feed`] owns the outputs, writes the records and switches telemetry off
//! after the first error, so a full disk or a closed socket never takes the
//! terminal UI down.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use best::ResultValue;
use diag::live::{Item, as_number, key, plain_unit};
use diag::{Event, Fault as DiagFault, modules};
use telemetry::{
    Fault, LogLevel, ModuleState, ModuleStatus, Options, Sample, SessionInfo, Telemetry,
};

/// What goes into a recording, in the types of the telemetry crate.
#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    /// Values of one polling round.
    Samples(Vec<Sample>),
    Fault(Fault),
    Module(ModuleStatus),
    Notice(SystemTime, LogLevel, String),
}

/// The Live data run an event belongs to.
pub struct LiveCtx<'a> {
    /// Module of the run (`d_motor`).
    pub group: &'a str,
    pub run: u64,
    /// Watched values: what to call a result and which unit it has.
    pub items: &'a [Item],
    /// Unit of an item whose preset has none, learned from earlier rounds.
    pub unit: &'a dyn Fn(&Item) -> String,
}

/// Event to record conversion. Keeps what later events need: the variant of
/// every module found, and the clock anchor.
pub struct Converter {
    anchor_instant: Instant,
    anchor_time: SystemTime,
    variants: HashMap<String, String>,
}

impl Converter {
    pub fn new() -> Self {
        Self::with_anchor(Instant::now(), SystemTime::now())
    }

    /// `instant` and `time` are the same moment on both clocks.
    pub fn with_anchor(instant: Instant, time: SystemTime) -> Self {
        Self {
            anchor_instant: instant,
            anchor_time: time,
            variants: HashMap::new(),
        }
    }

    /// Wall clock time of an `Instant` of the worker.
    pub fn wall(&self, at: Instant) -> SystemTime {
        if at >= self.anchor_instant {
            self.anchor_time + at.duration_since(self.anchor_instant)
        } else {
            let back: Duration = self.anchor_instant.duration_since(at);
            self.anchor_time
                .checked_sub(back)
                .unwrap_or(self.anchor_time)
        }
    }

    /// Records for one event. `live` is needed for `LiveValues` only; values
    /// of another run than `live.run` are stale and dropped.
    pub fn convert(&mut self, ev: &Event, live: Option<&LiveCtx>) -> Vec<Record> {
        let now = SystemTime::now();
        match ev {
            Event::ScanProgress { done, total, .. } if done >= total => {
                vec![Record::Notice(now, LogLevel::Info, "Scan finished".into())]
            }
            Event::ModuleFound {
                id,
                variant,
                fault_count,
            } => {
                self.variants.insert(id.clone(), variant.clone());
                vec![Record::Module(self.status(
                    now,
                    id,
                    module_state(*fault_count),
                ))]
            }
            Event::ModuleMissing { id } => {
                vec![Record::Module(self.status(now, id, ModuleState::NoAnswer))]
            }
            Event::Faults { id, faults } => {
                let mut out: Vec<Record> = faults
                    .iter()
                    .map(|f| Record::Fault(fault(now, id, f)))
                    .collect();
                out.push(Record::Module(self.status(
                    now,
                    id,
                    module_state(faults.len()),
                )));
                out
            }
            Event::Cleared { id, ok, message } => {
                let (level, text) = if *ok {
                    (
                        LogLevel::Info,
                        format!("{id}: faults cleared, reading again"),
                    )
                } else {
                    (
                        LogLevel::Warning,
                        format!("{id}: clearing failed: {message}"),
                    )
                };
                vec![Record::Notice(now, level, text)]
            }
            Event::Error { id, message } if id.is_empty() => {
                vec![Record::Notice(now, LogLevel::Error, message.clone())]
            }
            Event::Error { id, message } => vec![
                Record::Module(self.status(now, id, ModuleState::Error(message.clone()))),
                Record::Notice(now, LogLevel::Error, format!("{id}: {message}")),
            ],
            Event::LiveValues {
                run, values, at, ..
            } => match live {
                Some(ctx) if ctx.run == *run => {
                    let samples = self.samples(ctx, values, *at);
                    if samples.is_empty() {
                        Vec::new()
                    } else {
                        vec![Record::Samples(samples)]
                    }
                }
                _ => Vec::new(),
            },
            Event::LiveError {
                job,
                message,
                skipped,
                ..
            } => {
                let (level, text) = if *skipped {
                    (
                        LogLevel::Error,
                        format!("live job {job} failed, not polled any more: {message}"),
                    )
                } else {
                    (
                        LogLevel::Warning,
                        format!("live job {job} failed: {message}"),
                    )
                };
                vec![Record::Notice(now, level, text)]
            }
            Event::LiveStopped {
                reason: Some(reason),
                ..
            } => vec![Record::Notice(
                now,
                LogLevel::Warning,
                format!("live data stopped: {reason}"),
            )],
            Event::GateRefused {
                job,
                telegram_hex,
                reason,
            } => {
                let what = if telegram_hex.is_empty() {
                    format!("job {job}")
                } else {
                    format!("job {job}, telegram {telegram_hex}")
                };
                vec![Record::Notice(
                    now,
                    LogLevel::Error,
                    format!("safety gate refused {what}: {reason}"),
                )]
            }
            Event::GateReset => vec![Record::Notice(
                now,
                LogLevel::Info,
                "safety gate reopened by the user".into(),
            )],
            _ => Vec::new(),
        }
    }

    fn status(&self, t: SystemTime, id: &str, state: ModuleState) -> ModuleStatus {
        ModuleStatus {
            t,
            module: id.into(),
            label: modules::find(id).map_or_else(|| id.into(), |m| m.name_en.into()),
            state,
            variant: self.variants.get(id).cloned(),
        }
    }

    /// Numeric results of watched values. Other results of the same jobs, text
    /// and binary telegrams are left out.
    fn samples(
        &self,
        ctx: &LiveCtx,
        values: &[(String, String, ResultValue)],
        at: Instant,
    ) -> Vec<Sample> {
        // Units sent by the job itself (`..._EINH`), valid for this event.
        let mut sent: HashMap<(String, String), String> = HashMap::new();
        for (job, result, v) in values {
            if let ResultValue::Str(s) = v
                && result.to_ascii_uppercase().ends_with("_EINH")
            {
                sent.insert(key(job, result), plain_unit(s));
            }
        }
        let t = self.wall(at);
        let mut out = Vec::new();
        for (job, result, v) in values {
            let k = key(job, result);
            if k.1.ends_with("_EINH") {
                continue;
            }
            let Some(item) = ctx.items.iter().find(|i| i.key() == k) else {
                continue;
            };
            let Some(value) = as_number(v) else { continue };
            out.push(Sample {
                t,
                module: ctx.group.into(),
                id: value_id(ctx.items, item),
                label: item.label_en.clone(),
                unit: unit_of(ctx, item, &sent),
                value,
            });
        }
        out
    }
}

impl Default for Converter {
    fn default() -> Self {
        Self::new()
    }
}

fn module_state(fault_count: usize) -> ModuleState {
    match fault_count {
        0 => ModuleState::Ok,
        n => ModuleState::Faults(u32::try_from(n).unwrap_or(u32::MAX)),
    }
}

/// `F_VORHANDEN_TEXT` says "Fehler momentan nicht vorhanden" for a stored
/// fault. Anything else counts as present.
fn is_present(text: &str) -> bool {
    let t = text.to_lowercase();
    !(t.contains("nicht vorhanden") || t.contains("not present"))
}

fn fault(t: SystemTime, module: &str, f: &DiagFault) -> Fault {
    let details = [
        ("status", &f.present),
        ("symptom", &f.symptom),
        ("warning", &f.warning),
    ]
    .into_iter()
    .filter(|(_, v)| !v.is_empty())
    .map(|(k, v)| (k.to_string(), v.clone()))
    .collect();
    Fault {
        t,
        module: module.into(),
        code: f.code,
        text: f.text.clone(),
        present: is_present(&f.present),
        details,
    }
}

/// Topic name of a value: its English label (same for every engine variant of
/// a preset), plus the result name when two watched values share the label.
fn value_id(items: &[Item], item: &Item) -> String {
    let same = items.iter().filter(|i| i.label_en == item.label_en).count();
    if same > 1 {
        format!("{} {}", item.label_en, item.result)
    } else {
        item.label_en.clone()
    }
}

fn unit_of(ctx: &LiveCtx, item: &Item, sent: &HashMap<(String, String), String>) -> String {
    if !item.unit.is_empty() {
        return item.unit.clone();
    }
    let upper = item.result.to_ascii_uppercase();
    if let Some(base) = upper.strip_suffix("_WERT")
        && let Some(u) = sent.get(&(item.job.to_ascii_uppercase(), format!("{base}_EINH")))
    {
        return u.clone();
    }
    (ctx.unit)(item)
}

/// What the user asked for on the command line.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// `--record`: MCAP file for the whole session.
    pub record: Option<PathBuf>,
    /// `--foxglove`: address of the WebSocket server.
    pub ws: Option<SocketAddr>,
    pub port: Option<String>,
    pub sim: bool,
}

/// State for the Adapter tab.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    /// File being written and its size so far.
    pub mcap: Option<(PathBuf, u64)>,
    /// WebSocket address and number of connected clients.
    pub ws: Option<(SocketAddr, usize)>,
    /// Why telemetry was switched off, if it was.
    pub error: Option<String>,
}

/// Outputs plus the converter.
pub struct Feed {
    conv: Converter,
    /// From `--record` / `--foxglove`, for the whole session.
    main: Option<Telemetry>,
    /// MCAP recording started with `M`, ends with `M` again.
    extra: Option<Telemetry>,
    /// `--record` was given: `M` has nothing to switch.
    record_flag: bool,
    session: SessionInfo,
    /// Every MCAP file this run wrote, for the message on exit.
    files: Vec<PathBuf>,
    error: Option<String>,
    notice: Option<String>,
}

impl Feed {
    /// Opens what the flags ask for. Without flags nothing is opened and
    /// [`Feed::active`] stays false. An error here is for the caller to print
    /// before the UI starts.
    pub fn new(cfg: Config) -> Result<Self, telemetry::Error> {
        let session = SessionInfo {
            started: SystemTime::now(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            vehicle: None,
            port: cfg.port.clone(),
            sim: cfg.sim,
        };
        let mut feed = Self {
            conv: Converter::new(),
            main: None,
            extra: None,
            record_flag: cfg.record.is_some(),
            session,
            files: Vec::new(),
            error: None,
            notice: None,
        };
        if cfg.record.is_some() || cfg.ws.is_some() {
            let t = Telemetry::new(Options {
                mcap_path: cfg.record.clone(),
                ws_bind: cfg.ws,
            })?;
            t.log_session(&feed.session)?;
            feed.files.extend(cfg.record);
            feed.main = Some(t);
        }
        Ok(feed)
    }

    /// Anything to write to. False costs nothing per event.
    pub fn active(&self) -> bool {
        self.main.is_some() || self.extra.is_some()
    }

    /// An MCAP file is being written (flag or `M`).
    pub fn recording(&self) -> bool {
        self.extra.is_some() || self.main.as_ref().is_some_and(|t| t.mcap_path().is_some())
    }

    /// Converts and writes one event. `live` as for [`Converter::convert`].
    pub fn event(&mut self, ev: &Event, live: Option<&LiveCtx>) {
        if !self.active() {
            return;
        }
        let records = self.conv.convert(ev, live);
        for r in &records {
            if let Err(e) = self.write(r) {
                self.disable(&e);
                return;
            }
        }
    }

    fn write(&self, r: &Record) -> Result<(), telemetry::Error> {
        for t in self.main.iter().chain(self.extra.iter()) {
            match r {
                Record::Samples(s) => t.log_samples(s)?,
                Record::Fault(f) => t.log_fault(f)?,
                Record::Module(m) => t.log_module(m)?,
                Record::Notice(at, level, msg) => t.log_notice(*at, *level, msg)?,
            }
        }
        Ok(())
    }

    /// First error ends telemetry for the rest of the run. The files written
    /// so far stay valid.
    fn disable(&mut self, e: &telemetry::Error) {
        let msg = format!("Telemetry stopped: {e}");
        for t in self.main.take().into_iter().chain(self.extra.take()) {
            let _ = t.close();
        }
        self.notice = Some(msg.clone());
        self.error = Some(msg);
    }

    /// Message for the UI, once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// `M`: starts an MCAP recording into a new file, or ends the running one.
    /// Returns the message for the UI.
    pub fn toggle_mcap(&mut self) -> String {
        if self.record_flag {
            return "Recording since start (--record), until you quit.".into();
        }
        if self.error.is_some() {
            return "Telemetry is switched off after an error, see the Adapter tab.".into();
        }
        if let Some(t) = self.extra.take() {
            let path = t.mcap_path().map(Path::to_path_buf);
            return match (t.close(), path) {
                (Ok(()), Some(p)) => format!("MCAP saved: {}", p.display()),
                (Err(e), _) => format!("MCAP closed with an error: {e}"),
                (Ok(()), None) => "MCAP closed.".into(),
            };
        }
        let Some(path) = telemetry::default_mcap_path() else {
            return "No place to save: neither XDG_STATE_HOME nor HOME is set.".into();
        };
        self.start_mcap(path)
    }

    fn start_mcap(&mut self, path: PathBuf) -> String {
        let opened = Telemetry::new(Options {
            mcap_path: Some(path.clone()),
            ws_bind: None,
        })
        .and_then(|t| t.log_session(&self.session).map(|()| t));
        match opened {
            Ok(t) => {
                self.files.push(path.clone());
                self.extra = Some(t);
                format!("Recording MCAP to {}", path.display())
            }
            Err(e) => format!("Cannot record MCAP: {e}"),
        }
    }

    pub fn status(&self) -> Status {
        let mcap = self
            .main
            .iter()
            .chain(self.extra.iter())
            .find_map(Telemetry::mcap_path)
            .map(|p| {
                let size = std::fs::metadata(p).map_or(0, |m| m.len());
                (p.to_path_buf(), size)
            });
        let ws = self
            .main
            .as_ref()
            .and_then(|t| t.ws_addr().map(|a| (a, t.client_count())));
        Status {
            mcap,
            ws,
            error: self.error.clone(),
        }
    }

    /// Finishes the files and stops the server. Returns every MCAP file
    /// this run wrote.
    pub fn close(&mut self) -> Vec<PathBuf> {
        for t in self.main.take().into_iter().chain(self.extra.take()) {
            if let Err(e) = t.close() {
                eprintln!("warning: telemetry: {e}");
            }
        }
        std::mem::take(&mut self.files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv() -> (Converter, Instant, SystemTime) {
        let i = Instant::now();
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        (Converter::with_anchor(i, t), i, t)
    }

    fn item(label: &str, unit: &str, job: &str, result: &str) -> Item {
        Item {
            label_en: label.into(),
            label_de: String::new(),
            unit: unit.into(),
            job: job.into(),
            args: String::new(),
            result: result.into(),
        }
    }

    fn live_values(run: u64, at: Instant, v: &[(&str, &str, ResultValue)]) -> Event {
        Event::LiveValues {
            run,
            values: v
                .iter()
                .map(|(j, r, v)| (j.to_string(), r.to_string(), v.clone()))
                .collect(),
            at,
            round_end: true,
        }
    }

    #[test]
    fn faults_become_fault_messages_and_module_status() {
        let (mut c, ..) = conv();
        let found = Event::ModuleFound {
            id: "d_motor".into(),
            variant: "D60M47A0".into(),
            fault_count: 2,
        };
        let recs = c.convert(&found, None);
        let [Record::Module(m)] = recs.as_slice() else {
            panic!("{recs:?}")
        };
        assert_eq!(m.module, "d_motor");
        assert_eq!(m.label, "Engine");
        assert_eq!(m.state, ModuleState::Faults(2));
        assert_eq!(m.variant.as_deref(), Some("D60M47A0"));

        let ev = Event::Faults {
            id: "d_motor".into(),
            faults: vec![
                DiagFault {
                    code: 0x2A81,
                    text: "Injector".into(),
                    symptom: "Signal missing".into(),
                    present: "Fehler momentan vorhanden".into(),
                    warning: String::new(),
                },
                DiagFault {
                    code: 0x1234,
                    text: "Sensor".into(),
                    symptom: String::new(),
                    present: "Fehler momentan nicht vorhanden".into(),
                    warning: "Check wiring".into(),
                },
            ],
        };
        let recs = c.convert(&ev, None);
        assert_eq!(recs.len(), 3);
        let Record::Fault(f0) = &recs[0] else {
            panic!("{recs:?}")
        };
        assert_eq!(
            (f0.code, f0.text.as_str(), f0.present),
            (0x2A81, "Injector", true)
        );
        assert_eq!(f0.details[1], ("symptom".into(), "Signal missing".into()));
        let Record::Fault(f1) = &recs[1] else {
            panic!("{recs:?}")
        };
        assert!(!f1.present);
        assert_eq!(f1.details.last().unwrap().0, "warning");
        let Record::Module(m) = &recs[2] else {
            panic!("{recs:?}")
        };
        assert_eq!(m.state, ModuleState::Faults(2));
        assert_eq!(m.variant.as_deref(), Some("D60M47A0"));

        let none = c.convert(
            &Event::Faults {
                id: "d_motor".into(),
                faults: Vec::new(),
            },
            None,
        );
        let [Record::Module(m)] = none.as_slice() else {
            panic!("{none:?}")
        };
        assert_eq!(m.state, ModuleState::Ok);
    }

    #[test]
    fn missing_module_and_errors() {
        let (mut c, ..) = conv();
        let recs = c.convert(&Event::ModuleMissing { id: "d_egs".into() }, None);
        let [Record::Module(m)] = recs.as_slice() else {
            panic!("{recs:?}")
        };
        assert_eq!(
            (m.state.clone(), m.label.as_str()),
            (ModuleState::NoAnswer, "Gearbox")
        );

        let recs = c.convert(
            &Event::Error {
                id: "d_dsc".into(),
                message: "timeout".into(),
            },
            None,
        );
        assert!(
            matches!(&recs[0], Record::Module(m) if m.state == ModuleState::Error("timeout".into()))
        );
        assert!(matches!(&recs[1], Record::Notice(_, LogLevel::Error, t) if t.contains("timeout")));

        let recs = c.convert(
            &Event::Error {
                id: String::new(),
                message: "no adapter".into(),
            },
            None,
        );
        assert!(matches!(
            recs.as_slice(),
            [Record::Notice(_, LogLevel::Error, _)]
        ));
    }

    #[test]
    fn cleared_is_a_notice() {
        let (mut c, ..) = conv();
        let ok = c.convert(
            &Event::Cleared {
                id: "d_motor".into(),
                ok: true,
                message: String::new(),
            },
            None,
        );
        assert!(matches!(
            ok.as_slice(),
            [Record::Notice(_, LogLevel::Info, _)]
        ));
        let bad = c.convert(
            &Event::Cleared {
                id: "d_motor".into(),
                ok: false,
                message: "nope".into(),
            },
            None,
        );
        assert!(
            matches!(bad.as_slice(), [Record::Notice(_, LogLevel::Warning, t)] if t.contains("nope"))
        );
    }

    #[test]
    fn live_values_become_samples() {
        let (mut c, i, t0) = conv();
        let items = vec![
            item("Engine speed", "rpm", "STATUS_MESSWERTE", "STAT_NMOT_WERT"),
            item(
                "Coolant temperature",
                "",
                "STATUS_MESSWERTE",
                "STAT_TMOT_WERT",
            ),
            item("Gear", "", "STATUS_GANG", "STAT_GANG_TEXT"),
        ];
        let unit = |_: &Item| String::new();
        let ctx = LiveCtx {
            group: "d_motor",
            run: 3,
            items: &items,
            unit: &unit,
        };
        let at = i + Duration::from_millis(1500);
        let ev = live_values(
            3,
            at,
            &[
                ("STATUS_MESSWERTE", "STAT_NMOT_WERT", ResultValue::Int(1500)),
                (
                    "STATUS_MESSWERTE",
                    "STAT_TMOT_WERT",
                    ResultValue::Float(88.5),
                ),
                (
                    "STATUS_MESSWERTE",
                    "STAT_TMOT_EINH",
                    ResultValue::Str("Grad C".into()),
                ),
                // Not watched: dropped.
                ("STATUS_MESSWERTE", "STAT_OTHER_WERT", ResultValue::Int(1)),
                // Watched but text: dropped.
                (
                    "STATUS_GANG",
                    "STAT_GANG_TEXT",
                    ResultValue::Str("Drive".into()),
                ),
                // Binary: dropped.
                (
                    "STATUS_MESSWERTE",
                    "STAT_NMOT_WERT_RAW",
                    ResultValue::Bytes(vec![1]),
                ),
            ],
        );
        let recs = c.convert(&ev, Some(&ctx));
        let [Record::Samples(s)] = recs.as_slice() else {
            panic!("{recs:?}")
        };
        assert_eq!(s.len(), 2, "{s:?}");
        assert_eq!(s[0].module, "d_motor");
        assert_eq!(s[0].id, "Engine speed");
        assert_eq!(s[0].label, "Engine speed");
        assert_eq!(s[0].unit, "rpm");
        assert_eq!(s[0].value, 1500.0);
        assert_eq!(s[0].t, t0 + Duration::from_millis(1500));
        assert_eq!(s[1].label, "Coolant temperature");
        assert_eq!(s[1].unit, "°C");
        assert_eq!(s[1].value, 88.5);

        // Stale run: nothing. No context: nothing.
        assert!(
            c.convert(
                &live_values(
                    2,
                    at,
                    &[("STATUS_MESSWERTE", "STAT_NMOT_WERT", ResultValue::Int(1))]
                ),
                Some(&ctx)
            )
            .is_empty()
        );
        assert!(c.convert(&ev, None).is_empty());
    }

    #[test]
    fn time_before_anchor_and_unit_fallback() {
        let (mut c, i, t0) = conv();
        if let Some(earlier) = i.checked_sub(Duration::from_secs(2)) {
            assert_eq!(c.wall(earlier), t0 - Duration::from_secs(2));
        }
        let items = vec![item("Battery voltage", "", "J", "STAT_UBAT_WERT")];
        let learned = |_: &Item| "V".to_string();
        let ctx = LiveCtx {
            group: "d_motor",
            run: 1,
            items: &items,
            unit: &learned,
        };
        let recs = c.convert(
            &live_values(
                1,
                i,
                &[("J", "STAT_UBAT_WERT", ResultValue::Str("12,5".into()))],
            ),
            Some(&ctx),
        );
        let [Record::Samples(s)] = recs.as_slice() else {
            panic!("{recs:?}")
        };
        assert_eq!((s[0].unit.as_str(), s[0].value), ("V", 12.5));
    }

    #[test]
    fn same_label_gets_distinct_ids() {
        let items = vec![
            item("OEL TEMP", "", "A", "STAT_X_WERT"),
            item("OEL TEMP", "", "B", "STAT_Y_WERT"),
        ];
        assert_ne!(value_id(&items, &items[0]), value_id(&items, &items[1]));
    }

    #[test]
    fn gate_refusal_is_an_error_notice() {
        let (mut c, ..) = conv();
        let recs = c.convert(
            &Event::GateRefused {
                job: "FS_LOESCHEN".into(),
                telegram_hex: String::new(),
                reason: "read-only".into(),
            },
            None,
        );
        let [Record::Notice(_, LogLevel::Error, text)] = recs.as_slice() else {
            panic!("{recs:?}")
        };
        assert!(
            text.contains("FS_LOESCHEN") && text.contains("read-only"),
            "{text}"
        );
    }

    #[test]
    fn live_errors_and_stop_reasons() {
        let (mut c, ..) = conv();
        let warn = c.convert(
            &Event::LiveError {
                run: 1,
                job: "J".into(),
                message: "x".into(),
                skipped: false,
            },
            None,
        );
        assert!(matches!(
            warn.as_slice(),
            [Record::Notice(_, LogLevel::Warning, _)]
        ));
        let err = c.convert(
            &Event::LiveError {
                run: 1,
                job: "J".into(),
                message: "x".into(),
                skipped: true,
            },
            None,
        );
        assert!(matches!(
            err.as_slice(),
            [Record::Notice(_, LogLevel::Error, _)]
        ));
        let stop = c.convert(
            &Event::LiveStopped {
                run: 1,
                reason: None,
            },
            None,
        );
        assert!(stop.is_empty());
    }

    #[test]
    fn inactive_feed_does_nothing() {
        let mut feed = Feed::new(Config::default()).unwrap();
        assert!(!feed.active());
        assert!(!feed.recording());
        feed.event(&Event::GateReset, None);
        assert!(feed.close().is_empty());
    }

    #[test]
    fn error_disables_and_notifies_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut feed = Feed::new(Config {
            record: Some(dir.path().join("a.mcap")),
            ..Config::default()
        })
        .unwrap();
        // Closing from outside makes the next write fail.
        feed.main.as_ref().unwrap().close().unwrap();
        feed.event(&Event::GateReset, None);
        assert!(!feed.active());
        assert!(feed.take_notice().unwrap().contains("Telemetry stopped"));
        assert!(feed.take_notice().is_none());
        assert!(feed.status().error.is_some());
        feed.event(&Event::GateReset, None);
        assert!(feed.take_notice().is_none());
    }

    #[test]
    fn toggle_with_record_flag_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut feed = Feed::new(Config {
            record: Some(dir.path().join("a.mcap")),
            ..Config::default()
        })
        .unwrap();
        assert!(feed.recording());
        assert!(feed.toggle_mcap().contains("--record"));
        assert!(feed.extra.is_none());
        assert_eq!(feed.close(), vec![dir.path().join("a.mcap")]);
    }

    /// Sim worker -> feed -> MCAP file, read back. Needs BMWA_ECU_DIR and
    /// BMWA_SIM_FILE, else skipped.
    #[test]
    fn sim_session_lands_in_mcap() {
        use crate::live::LiveState;
        use diag::{Command, Mode, spawn};

        let (Ok(dir), Ok(sim)) = (
            std::env::var("BMWA_ECU_DIR"),
            std::env::var("BMWA_SIM_FILE"),
        ) else {
            eprintln!("skipped: set BMWA_ECU_DIR and BMWA_SIM_FILE");
            return;
        };
        let wait = Duration::from_secs(120);
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sim.mcap");
        let mut feed = Feed::new(Config {
            record: Some(path.clone()),
            sim: true,
            ..Config::default()
        })
        .unwrap();

        let worker = spawn(
            dir.into(),
            move || {
                best::sim::SimInterface::open(&sim)
                    .ok()
                    .map(|s| Box::new(s) as Box<dyn best::Interface>)
            },
            diag::Options {
                mode: Mode::ReadOnly,
            },
        );
        let mut live = LiveState::default();
        // Same order as `App::tick`: feed first, then the model.
        let pump = |feed: &mut Feed, live: &mut LiveState, ev: Event| {
            let unit = |item: &Item| live.unit(item);
            let ctx = live.group.as_deref().map(|group| LiveCtx {
                group,
                run: live.run,
                items: live.items(group),
                unit: &unit,
            });
            feed.event(&ev, ctx.as_ref());
            if ev.is_live() {
                live.apply(ev);
            }
        };

        assert!(worker.send(Command::Scan));
        let mut motor = false;
        loop {
            let ev = worker.recv_timeout(wait).expect("worker timed out");
            let done = matches!(&ev, Event::ScanProgress { done, total, .. } if done == total);
            motor |= matches!(&ev, Event::ModuleFound { id, .. } if id == "d_motor");
            pump(&mut feed, &mut live, ev);
            if done {
                break;
            }
        }
        assert!(motor, "d_motor not found");

        assert!(worker.send(Command::ReadFaults("d_motor".into())));
        loop {
            let ev = worker.recv_timeout(wait).expect("worker timed out");
            let done = matches!(&ev, Event::Faults { id, .. } if id == "d_motor");
            pump(&mut feed, &mut live, ev);
            if done {
                break;
            }
        }

        assert!(worker.send(Command::Catalog("d_motor".into())));
        loop {
            let ev = worker.recv_timeout(wait).expect("worker timed out");
            let done = matches!(&ev, Event::Catalog { .. });
            pump(&mut feed, &mut live, ev);
            if done {
                break;
            }
        }
        let cmd = live.start("d_motor").expect("preset values");
        assert!(worker.send(cmd));
        let mut rounds = 0;
        while rounds < 3 {
            let ev = worker.recv_timeout(wait).expect("worker timed out");
            rounds += usize::from(matches!(
                &ev,
                Event::LiveValues {
                    round_end: true,
                    ..
                }
            ));
            pump(&mut feed, &mut live, ev);
        }
        assert!(worker.send(Command::StopLive));
        // The sim engine has an empty fault memory: add one fault by hand so
        // the faults channel is exercised.
        pump(
            &mut feed,
            &mut live,
            Event::Faults {
                id: "d_motor".into(),
                faults: vec![DiagFault {
                    code: 0x2A81,
                    text: "Test fault".into(),
                    symptom: String::new(),
                    present: String::new(),
                    warning: String::new(),
                }],
            },
        );

        assert_eq!(feed.close(), vec![path.clone()]);

        let buf = std::fs::read(&path).unwrap();
        let summary = mcap::Summary::read(&buf).unwrap().expect("summary");
        let topics: Vec<String> = summary.channels.values().map(|c| c.topic.clone()).collect();
        for t in ["/car/modules", "/car/faults", "/session", "/log"] {
            assert!(topics.iter().any(|x| x == t), "{t} missing in {topics:?}");
        }
        let live_topics: Vec<&String> = topics
            .iter()
            .filter(|t| t.starts_with("/car/live/d_motor/"))
            .collect();
        assert!(live_topics.len() >= 3, "{topics:?}");

        let msgs: Vec<_> = mcap::MessageStream::new(&buf)
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let motor_status = msgs
            .iter()
            .filter(|m| m.channel.topic == "/car/modules")
            .map(|m| serde_json::from_slice::<serde_json::Value>(&m.data).unwrap())
            .find(|v| v["module"] == "d_motor")
            .expect("d_motor status");
        assert!(!motor_status["variant"].is_null(), "{motor_status}");
        let fault = msgs
            .iter()
            .find(|m| m.channel.topic == "/car/faults")
            .map(|m| serde_json::from_slice::<serde_json::Value>(&m.data).unwrap())
            .expect("fault message");
        assert_eq!(fault["text"], "Test fault");
        let sample = msgs
            .iter()
            .find(|m| m.channel.topic.starts_with("/car/live/d_motor/"))
            .map(|m| serde_json::from_slice::<serde_json::Value>(&m.data).unwrap())
            .unwrap();
        assert!(sample["value"].is_number(), "{sample}");
    }
}
