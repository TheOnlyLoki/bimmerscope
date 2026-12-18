//! The car behind `bmwa --demo` (testkit's `Demo`) through the diagnosis
//! worker: the scan finds its modules, the live values move, clearing works.

use std::time::Duration;

use diag::live::{self, as_number};
use diag::{Command, Event, Fault, Mode, Options, Worker, spawn};
use testkit::demo::Demo;

const WAIT: Duration = Duration::from_secs(30);
/// Polling rounds the live test watches (a round takes 250 ms).
const ROUNDS: usize = 14;

fn worker(demo: &Demo) -> Worker {
    spawn(
        demo.dir().to_path_buf(),
        demo.interface_factory(),
        Options {
            mode: Mode::ReadAndClear,
        },
    )
}

fn next(w: &Worker) -> Event {
    w.recv_timeout(WAIT).expect("worker timed out")
}

/// (group, fault count) of the modules a scan found.
fn scan(w: &Worker) -> Vec<(String, usize)> {
    assert!(w.send(Command::Scan));
    let mut found = Vec::new();
    loop {
        match next(w) {
            Event::ModuleFound {
                id, fault_count, ..
            } => found.push((id, fault_count)),
            Event::ModuleMissing { id } => panic!("{id} does not answer"),
            Event::ScanProgress { done, total, .. } if done == total => return found,
            Event::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    }
}

fn read_faults(w: &Worker, group: &str) -> Vec<Fault> {
    assert!(w.send(Command::ReadFaults(group.into())));
    loop {
        match next(w) {
            Event::Faults { id, faults } if id == group => return faults,
            Event::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    }
}

fn clear(w: &Worker, group: &str) {
    assert!(w.send(Command::ClearFaults(group.into())));
    loop {
        if let Event::Cleared { ok, message, .. } = next(w) {
            assert!(ok, "{message}");
            return;
        }
    }
}

fn groups(demo: &Demo) -> Vec<&str> {
    demo.car()
        .modules()
        .iter()
        .map(|m| m.group.as_str())
        .collect()
}

#[test]
fn demo_car_builds_with_plain_module_names() {
    let demo = Demo::fast();
    let groups = groups(&demo);
    for want in ["d_motor", "d_dsc", "d_kombi", "d_pdc", "d_klima"] {
        assert!(groups.contains(&want), "{want} missing in {groups:?}");
        assert!(
            diag::modules::find(want).is_some(),
            "{want} has no plain name"
        );
    }
    assert!(demo.dir().join("d_motor.grp").exists());
}

#[test]
fn scan_finds_every_module_with_the_demo_faults() {
    let demo = Demo::fast();
    let w = worker(&demo);
    let found = scan(&w);
    let want = groups(&demo);
    for g in &want {
        assert!(
            found.iter().any(|(f, _)| f == g),
            "{g} not found in {found:?}"
        );
    }
    assert_eq!(found.len(), want.len());
    let faults: usize = found.iter().map(|(_, n)| n).sum();
    assert!((1..=3).contains(&faults), "{faults} faults");
    let engine = found.iter().find(|(g, _)| g == "d_motor").unwrap();
    assert_eq!(engine.1, 2);
}

#[test]
fn fault_texts_are_invented_plain_english() {
    let demo = Demo::fast();
    let w = worker(&demo);
    scan(&w);
    let faults = read_faults(&w, "d_motor");
    assert_eq!(faults.len(), 2);
    assert_eq!(faults[0].text, "Ignition coil cylinder 2: misfire");
    assert!(faults.iter().all(|f| f.present == "not present now"));
}

#[test]
fn live_values_change_between_rounds() {
    let demo = Demo::fast();
    let w = worker(&demo);
    assert!(w.send(Command::Catalog("d_motor".into())));
    let cat = loop {
        if let Event::Catalog { catalog, .. } = next(&w) {
            break catalog.expect("catalog");
        }
    };
    let items = live::preset_for("d_motor")
        .unwrap()
        .resolve(&cat, &Default::default());
    assert!(w.send(Command::Live {
        run: 1,
        group: "d_motor".into(),
        jobs: live::group_jobs(&items),
    }));
    // Per round: rpm, coolant, volt, speed.
    let mut rounds: Vec<[f64; 4]> = Vec::new();
    let mut now = [0.0; 4];
    while rounds.len() < ROUNDS {
        match next(&w) {
            Event::LiveValues {
                values, round_end, ..
            } => {
                for (_, name, v) in values {
                    let slot = match name.as_str() {
                        "STAT_NMOT_WERT" => 0,
                        "STAT_TMOT_WERT" => 1,
                        "STAT_UB_WERT" => 2,
                        "STAT_VFZG_WERT" => 3,
                        _ => continue,
                    };
                    now[slot] = as_number(&v).unwrap();
                }
                if round_end {
                    rounds.push(now);
                }
            }
            Event::LiveError { message, .. } => panic!("{message}"),
            _ => {}
        }
    }
    let rpm: Vec<f64> = rounds.iter().map(|r| r[0]).collect();
    // Idle first, around 800 rpm, and not the same number twice in a row.
    assert!(
        rpm[..3].iter().all(|r| (700.0..900.0).contains(r)),
        "{rpm:?}"
    );
    assert!(rpm[0] != rpm[1] && rpm[1] != rpm[2], "{rpm:?}");
    assert!(rounds.iter().all(|r| (13.5..14.5).contains(&r[2])));
    assert!(rounds[ROUNDS - 1][1] > rounds[0][1], "coolant warms up");
    assert!(rounds[ROUNDS - 1][3] > rounds[0][3], "speed rises");
}

#[test]
fn clearing_removes_stored_faults_and_one_present_fault_returns() {
    let demo = Demo::fast();
    let w = worker(&demo);
    scan(&w);
    assert_eq!(read_faults(&w, "d_motor").len(), 2);

    clear(&w, "d_motor");
    let after = read_faults(&w, "d_motor");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].text, "Oxygen sensor heater, bank 1: open circuit");
    assert_eq!(after[0].present, "present");

    // A module without a lasting fault ends up empty.
    assert_eq!(read_faults(&w, "d_pdc").len(), 1);
    clear(&w, "d_pdc");
    assert!(read_faults(&w, "d_pdc").is_empty());
}

#[test]
fn a_new_session_starts_with_the_faults_stored_again() {
    let demo = Demo::fast();
    let w = worker(&demo);
    scan(&w);
    clear(&w, "d_motor");
    drop(w);
    let again = worker(&demo);
    let found = scan(&again);
    assert_eq!(found.iter().find(|(g, _)| g == "d_motor").unwrap().1, 2);
}
