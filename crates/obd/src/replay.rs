//! Replay of recorded telegram logs (see `tlog`) without a car.
//!
//! [`ReplayLink`] is a [`SerialLink`] that plays the cable and the ECU: it
//! checks every telegram the interface writes against the next recorded
//! `Send`, then hands back the recorded echo and answer bytes with their
//! recorded delay, on a simulated clock. [`run_protocol`] drives
//! `ObdInterface::transmit_data` with the recorded requests, [`run_jobs`]
//! runs the recorded BEST/2 jobs (needs the ECU files). Both compare what the
//! interface logs now with the recording: same telegrams, same results, same
//! answer timing (within [`TIMING_TOLERANCE_US`]).
//!
//! What a replay cannot see: idle telegrams (tester present), bytes the
//! interface never read, and frequent mode (such logs are skipped). Bytes of
//! one telegram arrive all at once at the logged time.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use best::iface::Interface;
use best::{Ediabas, ResultSet, ResultType, ResultValue};

use crate::iface::{LinkOpener, ObdInterface};
use crate::link::{Parity, SerialLink};
use crate::tlog::{Ev, Job, LineCfg, Rec, Tlog, hex};

/// Allowed difference of the time between two telegram log entries,
/// recording against replay.
pub const TIMING_TOLERANCE_US: u64 = 5_000;
/// Problems kept per replay.
const MAX_PROBLEMS: usize = 50;

/// One request telegram and what came back.
#[derive(Debug, Clone)]
struct Exchange {
    send_ts: u64,
    send: Vec<u8>,
    /// (delay after the write in µs, bytes)
    rx: Vec<(u64, Vec<u8>)>,
    /// Port setup when it was sent.
    cfg: Option<LineCfg>,
}

/// State of an open link.
struct Live {
    now: u64,
    rx: VecDeque<(u64, u8)>,
    pending: Vec<u8>,
    next: usize,
    baud: u32,
    bits: u8,
    parity: Parity,
    /// Break line changes: (on, time µs).
    breaks: Vec<(bool, u64)>,
}

struct Session {
    start_us: u64,
    exchanges: Vec<Exchange>,
    live: Option<Live>,
}

struct Shared {
    sessions: Vec<Session>,
    opened: usize,
    problems: Vec<String>,
}

/// The recorded sessions of a log. Hand [`Replay::opener`] to
/// `ObdInterface::with_opener`; every opened port plays the next session.
#[derive(Clone)]
pub struct Replay(Arc<Mutex<Shared>>);

fn build_sessions(log: &Tlog) -> Vec<Session> {
    fn flush(sessions: &mut [Session], cur: &mut Option<Exchange>) {
        if let (Some(ex), Some(s)) = (cur.take(), sessions.last_mut()) {
            s.exchanges.push(ex);
        }
    }
    let mut sessions: Vec<Session> = Vec::new();
    let mut cur: Option<Exchange> = None;
    let mut cfg: Option<LineCfg> = None;
    for rec in &log.records {
        match &rec.ev {
            Ev::Port(_) => {
                flush(&mut sessions, &mut cur);
                sessions.push(Session {
                    start_us: rec.ts_us,
                    exchanges: Vec::new(),
                    live: None,
                });
                cfg = None;
            }
            Ev::Line(c) => {
                flush(&mut sessions, &mut cur);
                cfg = Some(c.clone());
            }
            Ev::Request(_) | Ev::Result(_) | Ev::CommParameter(_) => flush(&mut sessions, &mut cur),
            Ev::Send(b) => {
                flush(&mut sessions, &mut cur);
                if sessions.is_empty() {
                    // log without Port line
                    sessions.push(Session {
                        start_us: rec.ts_us,
                        exchanges: Vec::new(),
                        live: None,
                    });
                }
                cur = Some(Exchange {
                    send_ts: rec.ts_us,
                    send: b.clone(),
                    rx: Vec::new(),
                    cfg: cfg.clone(),
                });
            }
            ev => {
                if let (Some(bytes), Some(ex)) = (ev.rx_bytes(), cur.as_mut()) {
                    ex.rx
                        .push((rec.ts_us.saturating_sub(ex.send_ts), bytes.to_vec()));
                }
            }
        }
    }
    flush(&mut sessions, &mut cur);
    if sessions.is_empty() {
        sessions.push(Session {
            start_us: 0,
            exchanges: Vec::new(),
            live: None,
        });
    }
    sessions
}

impl Replay {
    pub fn new(log: &Tlog) -> Replay {
        Replay(Arc::new(Mutex::new(Shared {
            sessions: build_sessions(log),
            opened: 0,
            problems: Vec::new(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Port opener for `ObdInterface::with_opener`.
    pub fn opener(&self) -> LinkOpener {
        let shared = self.0.clone();
        Box::new(move |_name: &str| {
            let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
            let idx = g.opened;
            let Some(s) = g.sessions.get_mut(idx) else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "replay: the log has no further port session",
                ));
            };
            s.live = Some(Live {
                now: s.start_us,
                rx: VecDeque::new(),
                pending: Vec::new(),
                next: 0,
                baud: 9600,
                bits: 8,
                parity: Parity::None,
                breaks: Vec::new(),
            });
            g.opened += 1;
            drop(g);
            Ok(Box::new(ReplayLink {
                shared: shared.clone(),
                session: idx,
            }) as Box<dyn SerialLink>)
        })
    }

    /// Everything that went wrong so far: telegrams that differ from the
    /// recording, recorded telegrams the interface never sent, recorded bytes
    /// it never read.
    pub fn problems(&self) -> Vec<String> {
        let g = self.lock();
        let mut out = g.problems.clone();
        for (i, s) in g.sessions.iter().enumerate() {
            let Some(l) = &s.live else {
                if !s.exchanges.is_empty() {
                    out.push(format!(
                        "session {}: the port was never opened, {} recorded telegram(s) not sent",
                        i + 1,
                        s.exchanges.len()
                    ));
                }
                continue;
            };
            if l.next < s.exchanges.len() {
                out.push(format!(
                    "session {}: {} recorded telegram(s) never sent, first: {} (recorded at {:.3} ms)",
                    i + 1,
                    s.exchanges.len() - l.next,
                    hex(&s.exchanges[l.next].send),
                    s.exchanges[l.next].send_ts as f64 / 1000.0
                ));
            }
            if !l.rx.is_empty() {
                let bytes: Vec<u8> = l.rx.iter().map(|(_, b)| *b).collect();
                out.push(format!(
                    "session {}: {} recorded byte(s) never read: {}",
                    i + 1,
                    bytes.len(),
                    hex(&bytes)
                ));
            }
        }
        out
    }

    /// Break line changes of a session: (on, µs on the link clock).
    pub fn breaks(&self, session: usize) -> Vec<(bool, u64)> {
        self.lock()
            .sessions
            .get(session)
            .and_then(|s| s.live.as_ref())
            .map(|l| l.breaks.clone())
            .unwrap_or_default()
    }
}

/// Serial link of one replayed session.
pub struct ReplayLink {
    shared: Arc<Mutex<Shared>>,
    session: usize,
}

impl ReplayLink {
    fn with<R>(&self, f: impl FnOnce(&mut Live) -> R) -> R {
        let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let live = g.sessions[self.session]
            .live
            .as_mut()
            .expect("replay link is open");
        f(live)
    }
}

impl SerialLink for ReplayLink {
    fn set_config(&mut self, baud_rate: u32, data_bits: u8, parity: Parity) -> io::Result<()> {
        self.with(|l| {
            l.baud = baud_rate;
            l.bits = data_bits;
            l.parity = parity;
        });
        Ok(())
    }

    fn set_dtr(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }

    fn set_rts(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }

    fn dsr(&mut self) -> io::Result<bool> {
        Ok(true)
    }

    fn set_break(&mut self, on: bool) -> io::Result<()> {
        self.with(|l| l.breaks.push((on, l.now)));
        Ok(())
    }

    fn purge_input(&mut self) -> io::Result<()> {
        self.with(|l| {
            let now = l.now;
            l.rx.retain(|(t, _)| *t > now);
        });
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let Shared {
            sessions, problems, ..
        } = &mut *g;
        let Session {
            exchanges, live, ..
        } = &mut sessions[self.session];
        let live = live.as_mut().expect("replay link is open");
        let mut problem = |text: String| {
            if problems.len() < MAX_PROBLEMS {
                problems.push(text);
            }
        };

        let first_chunk = live.pending.is_empty();
        live.pending.extend_from_slice(data);
        let Some(ex) = exchanges.get(live.next) else {
            problem(format!(
                "telegram #{} written although the log has no more: {}",
                live.next + 1,
                hex(&live.pending)
            ));
            live.pending.clear();
            return Err(io::Error::other("replay: no recorded telegram left"));
        };
        if first_chunk && let Some(cfg) = &ex.cfg {
            let (baud, bits, parity) = (live.baud, live.bits, live.parity);
            if (baud, bits, parity) != (cfg.baud, cfg.bits, cfg.parity) {
                problem(format!(
                    "telegram #{}: port is set to {baud} baud, {bits} bits, parity {}, but the recording used {} baud, {} bits, parity {}",
                    live.next + 1,
                    parity.name(),
                    cfg.baud,
                    cfg.bits,
                    cfg.parity.name()
                ));
            }
        }
        if live.pending == ex.send {
            live.pending.clear();
            live.next += 1;
            for (delay, bytes) in &ex.rx {
                for b in bytes {
                    live.rx.push_back((live.now + delay, *b));
                }
            }
            live.rx.make_contiguous().sort_by_key(|(t, _)| *t);
            Ok(())
        } else if ex.send.starts_with(&live.pending) {
            // more bytes of the same telegram follow
            Ok(())
        } else {
            let at = live
                .pending
                .iter()
                .zip(&ex.send)
                .position(|(a, b)| a != b)
                .unwrap_or(ex.send.len());
            problem(format!(
                "telegram #{} differs from the recording (first difference at byte {at}):\n    recorded: {}\n    written:  {}",
                live.next + 1,
                hex(&ex.send),
                hex(&live.pending)
            ));
            live.pending.clear();
            Err(io::Error::other(
                "replay: telegram differs from the recording",
            ))
        }
    }

    fn bytes_to_read(&mut self) -> io::Result<usize> {
        Ok(self.with(|l| l.rx.iter().take_while(|(t, _)| *t <= l.now).count()))
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        Ok(self.with(|l| {
            let avail = l.rx.iter().take_while(|(t, _)| *t <= l.now).count();
            let n = avail.min(buf.len());
            for b in buf.iter_mut().take(n) {
                *b = l.rx.pop_front().map_or(0, |(_, b)| b);
            }
            n
        }))
    }

    fn wait_rx(&mut self, ms: u64) {
        self.with(|l| l.now += ms * 1000);
    }

    fn now_us(&self) -> u64 {
        self.with(|l| l.now)
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.with(|l| l.now += ms * 1000);
    }

    fn spin_until(&mut self, t_us: u64) {
        self.with(|l| l.now = l.now.max(t_us));
    }
}

// ---------------------------------------------------------------------------
// Comparison of two telegram logs
// ---------------------------------------------------------------------------

/// Entries that are compared between recording and replay.
fn significant(rec: &Rec) -> bool {
    match &rec.ev {
        Ev::Request(_)
        | Ev::Send(_)
        | Ev::Echo(_)
        | Ev::Resp(_)
        | Ev::Head(_)
        | Ev::PartialRec(_)
        | Ev::Result(_)
        | Ev::FastInit
        | Ev::Line(_) => true,
        Ev::Diag => !rec.text.starts_with("*** Open"),
        _ => false,
    }
}

/// Timing is only compared where the interface, not the job, decides it:
/// answers after a `Send`, and the first `Send` after the fast init.
fn timing_checked(prev: &Rec, rec: &Rec) -> bool {
    rec.ev.rx_bytes().is_some() || (prev.ev == Ev::FastInit && matches!(rec.ev, Ev::Send(_)))
}

/// Compares the significant entries of a recording with a replay. Stops
/// at the first different entry. `replay_may_continue`: the recording ends
/// early (cut off), the replay may have more entries.
pub fn compare_logs(recorded: &[Rec], replayed: &[Rec], replay_may_continue: bool) -> Vec<String> {
    let a: Vec<&Rec> = recorded.iter().filter(|r| significant(r)).collect();
    let b: Vec<&Rec> = replayed.iter().filter(|r| significant(r)).collect();
    let mut out = Vec::new();
    let show = |r: &Rec| format!("[{:.3}] {}", r.ts_us as f64 / 1000.0, r.text);
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        if x.text != y.text {
            out.push(format!(
                "telegram log differs at entry {}:\n    recorded: {}\n    replay:   {}",
                i + 1,
                show(x),
                show(y)
            ));
            return out;
        }
        if i > 0 && timing_checked(a[i - 1], x) {
            let rec_dt = x.ts_us as i64 - a[i - 1].ts_us as i64;
            let rep_dt = y.ts_us as i64 - b[i - 1].ts_us as i64;
            if rec_dt.abs_diff(rep_dt) > TIMING_TOLERANCE_US {
                out.push(format!(
                    "timing at entry {}: '{}' comes {:.3} ms after the previous entry in the recording but {:.3} ms in the replay",
                    i + 1,
                    x.text,
                    rec_dt as f64 / 1000.0,
                    rep_dt as f64 / 1000.0
                ));
            }
        }
    }
    if a.len() > b.len() {
        out.push(format!(
            "replay ends early: {} entries, recording has {}; first missing: {}",
            b.len(),
            a.len(),
            show(a[b.len()])
        ));
    } else if b.len() > a.len() && !replay_may_continue {
        out.push(format!(
            "replay has extra entries: {} against {} recorded; first extra: {}",
            b.len(),
            a.len(),
            show(b[a.len()])
        ));
    }
    out
}

/// Entries of the recording without a request that never got a result
/// (log cut off). The flag tells whether something was cut.
fn without_dangling_request(recs: &[Rec]) -> (&[Rec], bool) {
    let last = recs
        .iter()
        .rposition(|r| matches!(r.ev, Ev::Request(_) | Ev::Result(_)));
    match last {
        Some(i) if matches!(recs[i].ev, Ev::Request(_)) => (&recs[..i], true),
        _ => (recs, false),
    }
}

// ---------------------------------------------------------------------------
// Runners
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Outcome {
    /// Differences from the recording. Empty: the replay matches.
    pub problems: Vec<String>,
    /// Requests replayed (protocol mode) or jobs run (job mode).
    pub count: usize,
    /// Why nothing was replayed.
    pub skipped: Option<String>,
    /// Job mode: results in the `.results.txt` format.
    pub results: String,
}

impl Outcome {
    fn skipped(why: &str) -> Outcome {
        Outcome {
            skipped: Some(why.to_string()),
            ..Outcome::default()
        }
    }
}

fn result_text(r: &Result<Vec<u8>, String>) -> String {
    match r {
        Ok(b) => format!("answer {}", hex(b)),
        Err(e) => format!("error {e}"),
    }
}

/// Replays the recorded requests through `ObdInterface::transmit_data`
/// (no BEST/2 jobs, no ECU files). The comm parameters, answer length and
/// repeat count are taken from the log.
pub fn run_protocol(log: &Tlog) -> Outcome {
    if log.has_frequent() {
        return Outcome::skipped("frequent mode is not replayable");
    }
    if log.request_count() == 0 {
        return Outcome::skipped("no requests in the log");
    }
    let replay = Replay::new(log);
    let mut iface = ObdInterface::with_opener("replay", replay.opener());
    iface.set_use_comm_thread(false);
    let live_log = iface.log_handle();
    let mut problems = Vec::new();
    let mut count = 0;
    let recs = &log.records;
    let mut dangling = false;

    for (i, rec) in recs.iter().enumerate() {
        match &rec.ev {
            Ev::Port(_) => {
                let _ = iface.interface_disconnect();
                if iface.interface_connect().is_err() {
                    problems.push(format!(
                        "port session at {:.3} ms could not be opened",
                        rec.ts_us as f64 / 1000.0
                    ));
                }
            }
            Ev::CommParameter(p) => {
                // an error is logged by the interface like in the recording
                let _ = iface.set_comm_parameter(p.clone());
            }
            Ev::AnswerLen(a) => {
                let _ = iface.set_comm_answer_len(a.to_vec());
            }
            Ev::Repeats(n) => iface.set_comm_repeats(*n),
            Ev::Request(req) => {
                let expected = recs[i + 1..]
                    .iter()
                    .take_while(|r| !matches!(r.ev, Ev::Request(_)))
                    .find_map(|r| match &r.ev {
                        Ev::Result(res) => Some(res.clone()),
                        _ => None,
                    });
                let Some(expected) = expected else {
                    dangling = true;
                    break;
                };
                let got = iface.transmit_data(req).map_err(|e| format!("{e:?}"));
                count += 1;
                if got != expected {
                    problems.push(format!(
                        "request #{count} {}: recorded {}, replay {}",
                        hex(req),
                        result_text(&expected),
                        result_text(&got)
                    ));
                }
            }
            _ => {}
        }
    }
    let _ = iface.interface_disconnect();
    drop(iface);

    problems.extend(replay.problems());
    let lines = live_log.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match Tlog::from_lines(&lines) {
        Ok(replayed) => {
            let (recorded, _) = if dangling {
                without_dangling_request(recs)
            } else {
                (&recs[..], false)
            };
            problems.extend(compare_logs(recorded, &replayed.records, false));
        }
        Err(e) => problems.push(format!("replay log is not readable: {e}")),
    }
    Outcome {
        problems,
        count,
        skipped: None,
        results: String::new(),
    }
}

/// Replays the recorded jobs (`# job:` lines) with BEST/2 on top of the
/// replay link. Needs the ECU files. `Outcome::results` holds the job
/// results in the `.results.txt` format.
pub fn run_jobs(log: &Tlog, ecu_dir: &Path) -> Outcome {
    let jobs = log.jobs();
    if log.has_frequent() {
        return Outcome::skipped("frequent mode is not replayable");
    }
    if jobs.is_empty() {
        return Outcome::skipped("no '# job:' line in the log");
    }
    let replay = Replay::new(log);
    let mut iface = ObdInterface::with_opener("replay", replay.opener());
    iface.set_use_comm_thread(false);
    iface.set_sgbd_file_name(&jobs[0].sgbd);
    let live_log = iface.log_handle();
    let mut ediabas = Ediabas::new(ecu_dir);
    ediabas.set_interface(Box::new(iface));

    let mut results = String::new();
    for job in &jobs {
        let run = ediabas
            .resolve_sgbd(&job.sgbd)
            .and_then(|_| ediabas.execute_job(&job.job, &job.args, ""))
            .map(|_| ())
            .map_err(|e| e.to_string());
        results.push_str(&format_job_results(job, &run, ediabas.result_sets()));
    }
    let _ = ediabas.close();
    drop(ediabas);

    let mut problems = replay.problems();
    let lines = live_log.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match Tlog::from_lines(&lines) {
        Ok(replayed) => {
            let (recorded, cut) = without_dangling_request(&log.records);
            if cut {
                problems.push("the recording ends in the middle of a request (cut off)".into());
            }
            problems.extend(compare_logs(recorded, &replayed.records, cut));
        }
        Err(e) => problems.push(format!("replay log is not readable: {e}")),
    }
    Outcome {
        problems,
        count: jobs.len(),
        skipped: None,
        results,
    }
}

// ---------------------------------------------------------------------------
// Job results text (`.results.txt`)
// ---------------------------------------------------------------------------

/// Result sets as text: `DATASET: n`, then `NAME: TYPE: value` sorted by name.
pub fn format_results(sets: &[ResultSet]) -> String {
    let mut out = String::new();
    for (i, set) in sets.iter().enumerate() {
        out.push_str(&format!("DATASET: {i}\n"));
        let mut items: Vec<_> = set.0.iter().collect();
        items.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        for d in items {
            let value = match &d.value {
                ResultValue::Int(v) => {
                    let width = match d.ty {
                        ResultType::B | ResultType::C => 2,
                        ResultType::W | ResultType::I => 4,
                        ResultType::D | ResultType::L => 8,
                        _ => 16,
                    };
                    let bits = (width * 4) as u32;
                    let masked = if bits >= 64 {
                        *v as u64
                    } else {
                        (*v as u64) & ((1u64 << bits) - 1)
                    };
                    format!("{:?}: {v} 0x{masked:0width$X}", d.ty)
                }
                ResultValue::Float(f) => format!("R: {f:.6}"),
                ResultValue::Str(s) => {
                    format!("S: {}", s.replace('\n', "\\n").replace('\r', "\\r"))
                }
                ResultValue::Bytes(b) => format!("Y: {}", hex(b)),
            };
            out.push_str(&format!("{}: {value}\n", d.name));
        }
    }
    out
}

/// One job block of the `.results.txt` file.
pub fn format_job_results(job: &Job, run: &Result<(), String>, sets: &[ResultSet]) -> String {
    let mut out = format!("JOB: {} {} {}\n", job.sgbd, job.job, job.args)
        .trim_end()
        .to_string();
    out.push('\n');
    if let Err(e) = run {
        out.push_str(&format!("ERROR: {e}\n"));
    }
    out.push_str(&format_results(sets));
    out.push('\n');
    out
}

/// Differences between an expected and an actual results text. Lines
/// starting with `;` (comments) and trailing blanks are ignored.
pub fn compare_results(expected: &str, actual: &str) -> Vec<String> {
    let clean = |s: &str| -> Vec<String> {
        let mut v: Vec<String> = s
            .lines()
            .filter(|l| !l.starts_with(';'))
            .map(|l| l.trim_end().to_string())
            .collect();
        while v.last().is_some_and(|l| l.is_empty()) {
            v.pop();
        }
        v
    };
    let (e, a) = (clean(expected), clean(actual));
    let mut out = Vec::new();
    for (i, (x, y)) in e.iter().zip(&a).enumerate() {
        if x != y {
            out.push(format!(
                "results line {}:\n    expected: {x}\n    replay:   {y}",
                i + 1
            ));
            if out.len() >= 10 {
                return out;
            }
        }
    }
    if e.len() != a.len() {
        out.push(format!(
            "results have {} lines, expected {}",
            a.len(),
            e.len()
        ));
    }
    out
}
