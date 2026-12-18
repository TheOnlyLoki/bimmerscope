//! Worker tests. The ones that need a real ECU directory and a simulation file
//! are skipped without them:
//! BMWA_ECU_DIR=.../EcuRenamed BMWA_SIM_FILE=.../Sample/obd.sim cargo test -p diag

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use best::sim::SimInterface;
use diag::live::{self, as_number};
use diag::{Command, Event, Mode, Options, Worker, spawn};

const WAIT: Duration = Duration::from_secs(120);

fn env() -> Option<(PathBuf, PathBuf)> {
    let (Ok(dir), Ok(sim)) = (
        std::env::var("BMWA_ECU_DIR"),
        std::env::var("BMWA_SIM_FILE"),
    ) else {
        eprintln!("skipped: set BMWA_ECU_DIR and BMWA_SIM_FILE");
        return None;
    };
    Some((PathBuf::from(dir), PathBuf::from(sim)))
}

fn sim_worker(dir: &Path, sim: &Path, mode: Mode) -> Worker {
    let sim = sim.to_path_buf();
    spawn(
        dir.to_path_buf(),
        move || {
            SimInterface::open(&sim)
                .ok()
                .map(|s| Box::new(s) as Box<dyn best::Interface>)
        },
        Options { mode },
    )
}

/// Runs a scan and returns the variant found for `d_motor`.
fn scan_motor(w: &Worker) -> Option<String> {
    assert!(w.send(Command::Scan));
    let mut motor = None;
    loop {
        match w.recv_timeout(WAIT).expect("worker timed out") {
            Event::ModuleFound { id, variant, .. } if id == "d_motor" => motor = Some(variant),
            Event::ScanProgress { done, total, .. } if done == total => return motor,
            _ => {}
        }
    }
}

#[test]
fn no_adapter_is_reported() {
    let w = spawn(std::env::temp_dir(), || None, Options::default());
    assert!(w.send(Command::ReadFaults("d_motor".into())));
    match w.recv_timeout(Duration::from_secs(10)) {
        Some(Event::Error { id, message }) => {
            assert_eq!(id, "d_motor");
            assert_eq!(message, diag::NO_ADAPTER);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(w.send(Command::ResetGate));
    assert_eq!(
        w.recv_timeout(Duration::from_secs(10)),
        Some(Event::GateReset)
    );
}

#[test]
fn worker_scans_sim_and_finds_motor() {
    let Some((dir, sim)) = env() else { return };
    let w = sim_worker(&dir, &sim, Mode::ReadOnly);
    let variant = scan_motor(&w).expect("d_motor not found");
    assert!(!variant.is_empty());
}

/// Two workers in one process must not share BEST/2 shared memory.
#[test]
fn two_workers_side_by_side() {
    let Some((dir, sim)) = env() else { return };
    let a = sim_worker(&dir, &sim, Mode::ReadOnly);
    let b = sim_worker(&dir, &sim, Mode::ReadOnly);
    assert!(a.send(Command::Scan));
    assert!(b.send(Command::Scan));
    for w in [&a, &b] {
        let mut motor = false;
        loop {
            match w.recv_timeout(WAIT).expect("worker timed out") {
                Event::ModuleFound { id, .. } if id == "d_motor" => motor = true,
                Event::ScanProgress { done, total, .. } if done == total => break,
                _ => {}
            }
        }
        assert!(motor, "d_motor not found");
    }
}

/// Engine preset of the sim diesel, polled live.
#[test]
fn worker_polls_engine_preset_in_sim() {
    let Some((dir, sim)) = env() else { return };
    let w = sim_worker(&dir, &sim, Mode::ReadOnly);

    assert!(w.send(Command::Catalog("d_motor".into())));
    let catalog = loop {
        match w.recv_timeout(WAIT).expect("worker timed out") {
            Event::Catalog { group, catalog } if group == "d_motor" => {
                break catalog.expect("catalog");
            }
            _ => {}
        }
    };
    let preset = live::preset_for("d_motor").unwrap();
    let items = preset.resolve(&catalog, &Default::default());
    assert!(items.len() >= 3, "engine preset matched {items:?}");

    let jobs = live::group_jobs(&items);
    assert!(w.send(Command::Live {
        run: 7,
        group: "d_motor".into(),
        jobs,
    }));
    let mut seen = HashSet::new();
    let mut rounds = 0;
    while rounds < 2 {
        match w.recv_timeout(WAIT).expect("worker timed out") {
            Event::LiveValues {
                run,
                values,
                round_end,
                ..
            } => {
                assert_eq!(run, 7);
                rounds += usize::from(round_end);
                for (job, result, v) in values {
                    let k = live::key(&job, &result);
                    if items.iter().any(|i| i.key() == k) && as_number(&v).is_some() {
                        seen.insert(k);
                    }
                }
            }
            // The sim has no recorded answer for the single-value jobs, e.g.
            // STATUS_MOTORDREHZAHL. The block job must work.
            Event::LiveError { job, message, .. } => {
                assert_ne!(job, "STATUS_MESSWERTBLOCK_LESEN", "{message}")
            }
            Event::LiveStopped { reason, .. } => panic!("stopped early: {reason:?}"),
            Event::GateRefused {
                job,
                telegram_hex,
                reason,
            } => panic!("gate refused a read job {job}: {reason} ({telegram_hex})"),
            _ => {}
        }
    }
    assert!(seen.len() >= 3, "numeric values: {seen:?}");

    assert!(w.send(Command::StopLive));
    loop {
        if let Event::LiveStopped { run, reason } = w.recv_timeout(WAIT).expect("worker timed out")
        {
            assert_eq!((run, reason), (7, None));
            break;
        }
    }
}

/// Read-only: a clear request is refused before anything is sent, the gate
/// closes, reads fail until the user reopens it.
#[test]
fn read_only_refuses_clear_and_latches() {
    let Some((dir, sim)) = env() else { return };
    let w = sim_worker(&dir, &sim, Mode::ReadOnly);
    assert!(scan_motor(&w).is_some());

    assert!(w.send(Command::ClearFaults("d_motor".into())));
    let mut refused = None;
    loop {
        match w.recv_timeout(WAIT).expect("worker timed out") {
            Event::GateRefused {
                job,
                telegram_hex,
                reason,
            } => refused = Some((job, telegram_hex, reason)),
            Event::Cleared { id, ok, message } => {
                assert_eq!(id, "d_motor");
                assert!(!ok);
                assert!(message.contains("safety gate"), "{message}");
                break;
            }
            _ => {}
        }
    }
    let (job, telegram, reason) = refused.expect("no GateRefused event");
    assert_eq!(job, "FS_LOESCHEN");
    assert_eq!(telegram, "");
    assert!(reason.contains("read-only"), "{reason}");

    // Latched: even a read fails now, and without a second report.
    assert!(w.send(Command::ReadFaults("d_motor".into())));
    match w.recv_timeout(WAIT).expect("worker timed out") {
        Event::Error { id, message } => {
            assert_eq!(id, "d_motor");
            assert!(message.contains("closed"), "{message}");
        }
        other => panic!("unexpected {other:?}"),
    }

    assert!(w.send(Command::ResetGate));
    assert_eq!(w.recv_timeout(WAIT), Some(Event::GateReset));
    assert!(w.send(Command::ReadFaults("d_motor".into())));
    match w.recv_timeout(WAIT).expect("worker timed out") {
        Event::Faults { id, .. } => assert_eq!(id, "d_motor"),
        other => panic!("unexpected {other:?}"),
    }
}

/// Read and clear: the clear job runs through the gate. The sim may have no
/// recorded answer for it, but the gate must not be what stops it.
#[test]
fn read_and_clear_lets_the_clear_job_through() {
    let Some((dir, sim)) = env() else { return };
    let w = sim_worker(&dir, &sim, Mode::ReadAndClear);
    assert!(scan_motor(&w).is_some());

    assert!(w.send(Command::ClearFaults("d_motor".into())));
    loop {
        match w.recv_timeout(WAIT).expect("worker timed out") {
            Event::GateRefused {
                telegram_hex,
                reason,
                ..
            } => {
                panic!("gate refused the clear job: {reason} ({telegram_hex})")
            }
            Event::Cleared { id, message, .. } => {
                assert_eq!(id, "d_motor");
                assert!(!message.contains("safety gate"), "{message}");
                break;
            }
            _ => {}
        }
    }
}
