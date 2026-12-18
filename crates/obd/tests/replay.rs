//! Replay tests: telegram logs recorded in a car (or generated from the mock
//! ECU) are played back through the K-line interface, and what the interface
//! does is compared with the recording.
//!
//! Logs: every `*.tlog` in `tests/replay/` (committed, synthetic) and in
//! `$BMWA_REPLAY_DIR` (your own recordings, not committed: they may contain
//! the VIN).
//!
//! - Protocol replay (always): the recorded requests go through
//!   `ObdInterface::transmit_data`; telegrams, results and answer timing must
//!   match. Needs no ECU files.
//! - Job replay (needs `BMWA_ECU_DIR`, a `# job:` line in the log and a
//!   `<name>.results.txt` next to it): the recorded BEST/2 jobs run and their
//!   results must equal the results file. `BMWA_REPLAY_UPDATE=1` writes the
//!   results file from the replay instead (to create it, or after a change
//!   you checked).

use std::path::{Path, PathBuf};

use obd::replay::{compare_results, run_jobs, run_protocol};
use obd::tlog::Tlog;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/replay")
}

fn tlog_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(d) => d
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "tlog"))
            .collect(),
        Err(_) => Vec::new(),
    };
    v.sort();
    v
}

/// Replays one log, returns the problems.
fn replay_one(path: &Path, ecu_dir: Option<&str>, update: bool) -> Vec<String> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => return vec![format!("{name}: cannot read: {e}")],
    };
    let log = match Tlog::parse(&text) {
        Ok(l) => l,
        Err(e) => return vec![format!("{name}: {e}")],
    };
    let mut problems = Vec::new();

    let o = run_protocol(&log);
    match &o.skipped {
        Some(why) => eprintln!("skip protocol replay {name}: {why}"),
        None => {
            eprintln!("protocol replay {name}: {} request(s)", o.count);
            problems.extend(o.problems.iter().map(|p| format!("{name}: {p}")));
        }
    }

    let jobs = log.jobs();
    if jobs.is_empty() {
        return problems;
    }
    let Some(ecu_dir) = ecu_dir else {
        eprintln!("skip job replay {name}: BMWA_ECU_DIR not set");
        return problems;
    };
    let results_path = path.with_extension("results.txt");
    let expected = std::fs::read_to_string(&results_path).ok();
    if expected.is_none() && !update {
        eprintln!(
            "skip job replay {name}: no {} (BMWA_REPLAY_UPDATE=1 creates it)",
            results_path.display()
        );
        return problems;
    }
    let o = run_jobs(&log, Path::new(ecu_dir));
    eprintln!("job replay {name}: {} job(s)", o.count);
    problems.extend(o.problems.iter().map(|p| format!("{name}: {p}")));
    if update {
        if let Err(e) = std::fs::write(&results_path, &o.results) {
            problems.push(format!("{name}: cannot write results: {e}"));
        }
    } else if let Some(expected) = expected {
        problems.extend(
            compare_results(&expected, &o.results)
                .into_iter()
                .map(|p| format!("{name}: {p}")),
        );
    }
    problems
}

#[test]
fn replay_recorded_logs() {
    let ecu = env("BMWA_ECU_DIR");
    let update = env("BMWA_REPLAY_UPDATE").is_some();
    let mut files = tlog_files(&fixture_dir());
    assert!(!files.is_empty(), "no fixtures in tests/replay");
    if let Some(dir) = env("BMWA_REPLAY_DIR") {
        let own = tlog_files(Path::new(&dir));
        eprintln!("{} log(s) from BMWA_REPLAY_DIR={dir}", own.len());
        files.extend(own);
    }
    let mut problems = Vec::new();
    for f in &files {
        problems.extend(replay_one(f, ecu.as_deref(), update));
    }
    assert!(
        problems.is_empty(),
        "replay differs from the recordings:\n{}",
        problems.join("\n")
    );
}

/// Committed logs must be our own synthetic ones, never a real car log.
#[test]
fn committed_logs_are_marked_as_fixtures() {
    for f in tlog_files(&fixture_dir()) {
        let log = Tlog::parse(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert!(
            log.fixture,
            "{} lacks '; bimmerscope test fixture'",
            f.display()
        );
    }
}
