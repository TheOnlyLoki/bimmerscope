//! The diagnosis worker against `testkit`'s synthetic car. Runs everywhere,
//! needs no BMW files. The env-gated tests with real files are in `sim.rs`.

use std::collections::HashSet;
use std::time::Duration;

use diag::live::{self, as_number};
use diag::{Command, Event, Mode, Options, Worker, spawn};
use testkit::car::{DEFAULT_PLACE, DEFAULT_SYMPTOM, DEFAULT_WARNING, NOT_PRESENT, PRESENT};
use testkit::recording::{Call, CallLog};
use testkit::{FakeCar, ModuleSpec};

const WAIT: Duration = Duration::from_secs(30);

fn worker(car: &FakeCar, mode: Mode) -> Worker {
    spawn(
        car.dir().to_path_buf(),
        car.interface_factory(),
        Options { mode },
    )
}

fn recorded_worker(car: &FakeCar, mode: Mode) -> (Worker, CallLog) {
    let log = CallLog::new();
    let w = spawn(
        car.dir().to_path_buf(),
        car.recording_factory(log.clone()),
        Options { mode },
    );
    (w, log)
}

fn next(w: &Worker) -> Event {
    w.recv_timeout(WAIT).expect("worker timed out")
}

/// Events of a scan up to its end.
fn scan(w: &Worker) -> Vec<Event> {
    assert!(w.send(Command::Scan));
    let mut all = Vec::new();
    loop {
        let ev = next(w);
        let done = matches!(&ev, Event::ScanProgress { done, total, .. } if done == total);
        all.push(ev);
        if done {
            return all;
        }
    }
}

fn catalog(w: &Worker, group: &str) -> live::Catalog {
    assert!(w.send(Command::Catalog(group.into())));
    loop {
        if let Event::Catalog { group: g, catalog } = next(w)
            && g == group
        {
            return catalog.expect("catalog");
        }
    }
}

fn start_live(w: &Worker, run: u64, group: &str, jobs: &[(&str, &str)]) {
    assert!(
        w.send(Command::Live {
            run,
            group: group.into(),
            jobs: jobs
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        })
    );
}

fn stop_live(w: &Worker, run: u64) {
    assert!(w.send(Command::StopLive));
    loop {
        if let Event::LiveStopped { run: r, reason } = next(w) {
            assert_eq!((r, reason), (run, None));
            return;
        }
    }
}

#[test]
fn scan_finds_answering_modules_and_misses_silent_ones() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    let events = scan(&w);

    let found: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::ModuleFound {
                id,
                variant,
                fault_count,
            } => Some((id.as_str(), variant.as_str(), *fault_count)),
            _ => None,
        })
        .collect();
    assert_eq!(
        found,
        [("d_motor", "TKMOT1", 3), ("d_kombi", "TKKOMBI1", 0)]
    );
    let missing: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::ModuleMissing { id } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(missing, ["d_pdc"]);

    // Progress counts the modules whose group file exists, not the whole list.
    let progress: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::ScanProgress {
                done,
                total,
                current_name,
            } => Some((*done, *total, current_name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(progress.len(), 4);
    assert!(progress.iter().all(|p| p.1 == 3));
    assert_eq!(progress[0], (0, 3, "Engine"));
    assert_eq!(progress[1].2, "Instrument cluster");
    assert_eq!(progress[3], (3, 3, ""));
    // Found and missing events arrive in scan order, after their progress.
    assert!(matches!(&events[1], Event::ModuleFound { id, .. } if id == "d_motor"));
}

#[test]
fn scan_of_an_empty_directory_is_empty() {
    let car = FakeCar::builder().build();
    let w = worker(&car, Mode::ReadOnly);
    let events = scan(&w);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        Event::ScanProgress {
            done: 0,
            total: 0,
            ..
        }
    ));
}

#[test]
fn scan_without_an_adapter_says_so() {
    let car = FakeCar::standard();
    let w = spawn(car.dir().to_path_buf(), || None, Options::default());
    assert!(w.send(Command::Scan));
    assert!(matches!(next(&w), Event::ScanProgress { total: 0, .. }));
    assert!(matches!(next(&w), Event::Error { message, .. } if message == diag::NO_ADAPTER));
}

#[test]
fn read_faults_returns_the_parsed_list() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    assert!(w.send(Command::ReadFaults("d_motor".into())));
    let Event::Faults { id, faults } = next(&w) else {
        panic!("no faults event");
    };
    assert_eq!(id, "d_motor");
    assert_eq!(faults.len(), 3);

    assert_eq!(faults[0].code, 0x2A8F);
    assert_eq!(faults[0].text, "Coolant sensor: open circuit");
    assert_eq!(faults[0].symptom, "no signal");
    assert_eq!(faults[0].warning, "lamp on");
    assert_eq!(faults[0].present, PRESENT);

    // Windows-1252 text survives the file, the VM and the event.
    assert_eq!(faults[1].code, 0x1234);
    assert_eq!(faults[1].text, "Kühlmittel Ladeluft: Wert zu hoch");
    assert_eq!(faults[1].present, NOT_PRESENT);

    // A code the tables do not know gets the defaults.
    assert_eq!(faults[2].code, 0x0F42);
    assert_eq!(faults[2].text, DEFAULT_PLACE);
    assert_eq!(faults[2].symptom, DEFAULT_SYMPTOM);
    assert_eq!(faults[2].warning, DEFAULT_WARNING);

    assert_eq!(diag::code_hex(faults[0].code), "0x2A8F");
}

#[test]
fn read_faults_of_a_clean_module_is_empty() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    assert!(w.send(Command::ReadFaults("d_kombi".into())));
    assert!(matches!(next(&w), Event::Faults { faults, .. } if faults.is_empty()));
}

#[test]
fn read_faults_of_a_silent_or_unknown_module_is_an_error() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    for id in ["d_pdc", "d_nope"] {
        assert!(w.send(Command::ReadFaults(id.into())));
        match next(&w) {
            Event::Error { id: got, message } => {
                assert_eq!(got, id);
                assert!(!message.is_empty());
            }
            other => panic!("{other:?}"),
        }
    }
    // The worker is fine afterwards.
    assert!(w.send(Command::ReadFaults("d_motor".into())));
    assert!(matches!(next(&w), Event::Faults { .. }));
}

#[test]
fn repeated_reads_identify_the_module_once() {
    let car = FakeCar::standard();
    let (w, log) = recorded_worker(&car, Mode::ReadOnly);
    for _ in 0..3 {
        assert!(w.send(Command::ReadFaults("d_motor".into())));
        assert!(matches!(next(&w), Event::Faults { .. }));
    }
    let n_ident = log
        .transmits()
        .iter()
        .filter(|t| t.get(3..) == Some(&[0x1A, 0x80][..]))
        .count();
    assert_eq!(n_ident, 1, "identification sent once");
    // 1 ident + 3 fault reads
    assert_eq!(log.count(|c| matches!(c, Call::Transmit(_))), 4);
}

#[test]
fn clear_in_read_and_clear_mode_goes_through() {
    let car = FakeCar::standard();
    let (w, log) = recorded_worker(&car, Mode::ReadAndClear);
    assert!(w.send(Command::ClearFaults("d_motor".into())));
    match next(&w) {
        Event::Cleared { id, ok, message } => {
            assert_eq!(id, "d_motor");
            assert!(ok, "{message}");
            assert!(message.is_empty());
        }
        other => panic!("{other:?}"),
    }
    // The clear telegram (SID 0x14) reached the interface.
    assert!(
        log.transmits().iter().any(|t| t.get(3) == Some(&0x14)),
        "{:02X?}",
        log.transmits()
    );
}

#[test]
fn clear_rejected_by_the_ecu_is_reported_not_ok() {
    let car = FakeCar::builder()
        .module(ModuleSpec::cluster().rejecting_clear())
        .build();
    let w = worker(&car, Mode::ReadAndClear);
    assert!(w.send(Command::ClearFaults("d_kombi".into())));
    match next(&w) {
        Event::Cleared { ok, message, .. } => {
            assert!(!ok);
            assert_eq!(message, "ERROR_ECU_REJECTED");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn clear_in_read_only_mode_is_refused_before_anything_is_sent() {
    let car = FakeCar::standard();
    let (w, log) = recorded_worker(&car, Mode::ReadOnly);
    assert!(w.send(Command::ClearFaults("d_motor".into())));
    let Event::GateRefused {
        job,
        telegram_hex,
        reason,
    } = next(&w)
    else {
        panic!("expected a refusal first");
    };
    assert_eq!(job, "FS_LOESCHEN");
    assert_eq!(telegram_hex, "");
    assert!(reason.contains("read-only"), "{reason}");
    match next(&w) {
        Event::Cleared { id, ok, message } => {
            assert_eq!(id, "d_motor");
            assert!(!ok);
            assert!(message.contains("safety gate"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    // Only the identification went out, never the clear request.
    let sent = log.transmits();
    assert_eq!(sent.len(), 1, "{sent:02X?}");
    assert_eq!(&sent[0][3..], [0x1A, 0x80]);
}

#[test]
fn a_refusal_latches_until_the_user_resets() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    assert!(w.send(Command::ClearFaults("d_motor".into())));
    assert!(matches!(next(&w), Event::GateRefused { .. }));
    assert!(matches!(next(&w), Event::Cleared { ok: false, .. }));

    // Reads fail while the gate is closed, with one report only.
    for _ in 0..2 {
        assert!(w.send(Command::ReadFaults("d_motor".into())));
        match next(&w) {
            Event::Error { id, message } => {
                assert_eq!(id, "d_motor");
                assert!(message.contains("closed"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    // A scan during the latch stops with one error instead of "all missing".
    assert!(w.send(Command::Scan));
    let mut stopped = false;
    loop {
        match next(&w) {
            Event::Error { id, message } => {
                assert_eq!(id, "");
                assert!(
                    message.starts_with("Scan stopped by the safety gate"),
                    "{message}"
                );
                stopped = true;
            }
            Event::ModuleMissing { id } => panic!("{id} reported missing"),
            Event::ScanProgress { done, total, .. } if done == total => break,
            _ => {}
        }
    }
    assert!(stopped);

    assert!(w.send(Command::ResetGate));
    assert_eq!(next(&w), Event::GateReset);
    assert!(w.send(Command::ReadFaults("d_motor".into())));
    assert!(matches!(next(&w), Event::Faults { faults, .. } if faults.len() == 3));

    // The gate closes again on the next refusal.
    assert!(w.send(Command::ClearFaults("d_motor".into())));
    assert!(matches!(next(&w), Event::GateRefused { .. }));
}

#[test]
fn a_variant_file_that_writes_during_a_read_is_stopped_by_the_gate() {
    let car = FakeCar::builder()
        .module(ModuleSpec::cluster().writing_on_read())
        .build();
    let (w, log) = recorded_worker(&car, Mode::ReadAndClear);
    assert!(w.send(Command::ReadFaults("d_kombi".into())));
    let Event::GateRefused {
        job,
        telegram_hex,
        reason,
    } = next(&w)
    else {
        panic!("expected a refusal");
    };
    assert_eq!(job, "FS_LESEN");
    assert!(telegram_hex.contains("2E"), "{telegram_hex}");
    assert!(!reason.is_empty());
    assert!(matches!(next(&w), Event::Error { message, .. } if message.contains("safety gate")));
    assert!(
        log.transmits().iter().all(|t| t.get(3) != Some(&0x2E)),
        "the write reached the interface: {:02X?}",
        log.transmits()
    );

    // A scan with such a file stops instead of listing every module as silent.
    assert!(w.send(Command::ResetGate));
    assert_eq!(next(&w), Event::GateReset);
    let events = scan(&w);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::GateRefused { .. }))
    );
}

#[test]
fn catalog_lists_the_documented_jobs() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    let cat = catalog(&w, "d_motor");
    assert_eq!(cat.group, "d_motor");
    assert_eq!(cat.variant, "tkmot1");
    let job = cat
        .jobs
        .iter()
        .find(|j| j.name == "STATUS_MESSWERTE")
        .expect("documented live job");
    assert_eq!(job.args, 0);
    let names: HashSet<_> = job.results.iter().map(|r| r.name.as_str()).collect();
    for n in [
        "STAT_NMOT_WERT",
        "STAT_TMOT_WERT",
        "STAT_UB_WERT",
        "STAT_WDKBA_WERT",
    ] {
        assert!(names.contains(n), "{n} in {names:?}");
    }
}

#[test]
fn catalog_of_a_silent_module_is_an_error() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    assert!(w.send(Command::Catalog("d_pdc".into())));
    match next(&w) {
        Event::Catalog { group, catalog } => {
            assert_eq!(group, "d_pdc");
            assert!(catalog.is_err());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn catalog_without_an_adapter() {
    let car = FakeCar::standard();
    let w = spawn(car.dir().to_path_buf(), || None, Options::default());
    assert!(w.send(Command::Catalog("d_motor".into())));
    assert!(matches!(
        next(&w),
        Event::Catalog { catalog: Err(m), .. } if m == diag::NO_ADAPTER
    ));
}

#[test]
fn engine_preset_matches_and_polls_numbers_with_units() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    let cat = catalog(&w, "d_motor");
    let preset = live::preset_for("d_motor").expect("engine preset");
    let items = preset.resolve(&cat, &Default::default());
    assert!(items.len() >= 5, "preset matched {items:?}");
    let jobs = live::group_jobs(&items);
    assert_eq!(jobs, [("STATUS_MESSWERTE".to_string(), String::new())]);

    assert!(w.send(Command::Live {
        run: 3,
        group: "d_motor".into(),
        jobs,
    }));
    let mut rounds = 0;
    let mut rpm = Vec::new();
    let mut seen = HashSet::new();
    while rounds < 3 {
        match next(&w) {
            Event::LiveValues {
                run,
                values,
                round_end,
                ..
            } => {
                assert_eq!(run, 3);
                rounds += usize::from(round_end);
                for (job, name, v) in values {
                    assert_eq!(job, "STATUS_MESSWERTE");
                    if name == "STAT_NMOT_WERT" {
                        rpm.push(as_number(&v).unwrap());
                    }
                    if items.iter().any(|i| i.key() == live::key(&job, &name))
                        && as_number(&v).is_some()
                    {
                        seen.insert(name);
                    }
                }
            }
            Event::LiveError { message, .. } => panic!("{message}"),
            Event::LiveStopped { reason, .. } => panic!("stopped: {reason:?}"),
            Event::GateRefused { reason, .. } => panic!("refused: {reason}"),
            _ => {}
        }
    }
    // The sim answers the samples in turn: 800, 850, 2000 rpm.
    assert_eq!(&rpm[..3], [800.0, 850.0, 2000.0]);
    assert!(seen.len() >= 4, "{seen:?}");
    stop_live(&w, 3);
}

#[test]
fn live_job_without_an_answer_is_skipped_after_three_errors() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    start_live(
        &w,
        9,
        "d_motor",
        &[("STATUS_MESSWERTE", ""), ("STATUS_KEINE_ANTWORT", "")],
    );
    let mut errors = Vec::new();
    let mut good_rounds_after = 0;
    while good_rounds_after < 2 {
        match next(&w) {
            Event::LiveError {
                run,
                job,
                message,
                skipped,
            } => {
                assert_eq!(run, 9);
                assert_eq!(job, "STATUS_KEINE_ANTWORT");
                assert_eq!(message, "ERROR_ECU_NO_ANSWER");
                errors.push(skipped);
            }
            Event::LiveValues {
                round_end: true, ..
            } if errors.len() == 3 => good_rounds_after += 1,
            Event::LiveStopped { reason, .. } => panic!("stopped: {reason:?}"),
            _ => {}
        }
    }
    // The good job goes on after the bad one is skipped.
    assert_eq!(errors, [false, false, true]);
    stop_live(&w, 9);
}

#[test]
fn live_run_with_only_failing_jobs_stops_on_its_own() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    start_live(&w, 4, "d_motor", &[("STATUS_KEINE_ANTWORT", "")]);
    let mut errors = 0;
    loop {
        match next(&w) {
            Event::LiveError { .. } => errors += 1,
            Event::LiveStopped { run, reason } => {
                assert_eq!(run, 4);
                assert_eq!(reason.as_deref(), Some("The module does not answer."));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(errors, 3);
}

#[test]
fn live_on_a_silent_module_stops_with_the_error() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    start_live(&w, 5, "d_pdc", &[("STATUS_MESSWERTE", "")]);
    loop {
        if let Event::LiveStopped { run, reason } = next(&w) {
            assert_eq!(run, 5);
            assert!(reason.is_some_and(|r| !r.is_empty()));
            return;
        }
    }
}

#[test]
fn live_job_that_writes_is_refused_by_the_gate_and_never_sent() {
    let car = FakeCar::standard();
    for mode in [Mode::ReadOnly, Mode::ReadAndClear] {
        let (w, log) = recorded_worker(&car, mode);
        start_live(&w, 8, "d_motor", &[("STATUS_SCHREIBTEST", "")]);
        let mut refused = None;
        let reason = loop {
            match next(&w) {
                Event::GateRefused {
                    job,
                    telegram_hex,
                    reason,
                } => refused = Some((job, telegram_hex, reason)),
                Event::LiveStopped { run, reason } => {
                    assert_eq!(run, 8);
                    break reason;
                }
                Event::LiveValues { values, .. } => {
                    assert!(values.is_empty(), "values from a refused job: {values:?}")
                }
                _ => {}
            }
        };
        let (job, telegram, why) = refused.expect("no GateRefused");
        assert_eq!(job, "STATUS_SCHREIBTEST");
        assert!(telegram.contains("2E"), "{telegram}");
        assert!(!why.is_empty());
        assert!(reason.unwrap().starts_with("Stopped by the safety gate"));
        assert!(
            log.transmits().iter().all(|t| t.get(3) != Some(&0x2E)),
            "{:02X?}",
            log.transmits()
        );
    }
}

#[test]
fn jobs_outside_the_allowlist_are_refused_by_name() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadAndClear);
    start_live(&w, 2, "d_motor", &[("STEUERN_LAMPE", "")]);
    let mut refused = false;
    loop {
        match next(&w) {
            Event::GateRefused {
                job, telegram_hex, ..
            } => {
                assert_eq!(job, "STEUERN_LAMPE");
                assert_eq!(telegram_hex, "");
                refused = true;
            }
            Event::LiveStopped { .. } => break,
            _ => {}
        }
    }
    assert!(refused);
}

#[test]
fn a_new_command_ends_the_live_loop_and_runs() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    start_live(&w, 6, "d_motor", &[("STATUS_MESSWERTE", "")]);
    loop {
        if matches!(next(&w), Event::LiveValues { .. }) {
            break;
        }
    }
    assert!(w.send(Command::ReadFaults("d_kombi".into())));
    let mut stopped = false;
    loop {
        match next(&w) {
            Event::LiveStopped {
                run: 6,
                reason: None,
            } => stopped = true,
            Event::Faults { id, faults } => {
                assert_eq!(id, "d_kombi");
                assert!(faults.is_empty());
                break;
            }
            _ => {}
        }
    }
    assert!(stopped);
}

#[test]
fn the_worker_ends_when_the_handle_is_dropped_during_a_live_run() {
    let car = FakeCar::standard();
    let w = worker(&car, Mode::ReadOnly);
    start_live(&w, 1, "d_motor", &[("STATUS_MESSWERTE", "")]);
    assert!(matches!(next(&w), Event::LiveValues { .. }));
    drop(w);
}

#[test]
fn two_workers_do_not_share_state() {
    let car = FakeCar::standard();
    let a = worker(&car, Mode::ReadOnly);
    let b = worker(&car, Mode::ReadAndClear);
    assert!(a.send(Command::ClearFaults("d_motor".into())));
    assert!(matches!(next(&a), Event::GateRefused { .. }));
    assert!(matches!(next(&a), Event::Cleared { ok: false, .. }));
    assert!(b.send(Command::ClearFaults("d_motor".into())));
    assert!(matches!(next(&b), Event::Cleared { ok: true, .. }));
}

#[test]
fn live_events_are_marked_live() {
    let v = Event::LiveStopped {
        run: 1,
        reason: None,
    };
    assert!(v.is_live());
    assert!(!Event::GateReset.is_live());
    assert!(!Event::ModuleMissing { id: "x".into() }.is_live());
}
