//! Job replay with real SGBD files. Needs BMW files: `BMWA_ECU_DIR` and the
//! sample `obd.sim` (`BMWA_SIM_FILE`), else the test skips.
//!
//! A mock ECU answers from the sim file while real jobs run through
//! `ObdInterface`. The recorded log is then replayed with `run_jobs` and must
//! give the same results. The log converted with `to_sim` must give them
//! through `SimInterface` too.

use best::Ediabas;
use best::sim::{SimFile, SimInterface};
use best::telegram::{calc_checksum_bmw_fast, tel_length_bmw_fast};

use crate::fixtures::iface;
use crate::mock::Mock;
use crate::replay::{format_job_results, run_jobs, run_protocol};
use crate::tlog::{Job, Tlog, to_sim};

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn run_all(ediabas: &mut Ediabas, jobs: &[Job]) -> String {
    let mut text = String::new();
    for j in jobs {
        let run = ediabas
            .resolve_sgbd(&j.sgbd)
            .and_then(|_| ediabas.execute_job(&j.job, &j.args, ""))
            .map(|_| ())
            .map_err(|e| e.to_string());
        text += &format_job_results(j, &run, ediabas.result_sets());
    }
    text
}

#[test]
fn job_replay_matches_the_recorded_run() {
    let (Some(ecu_dir), Some(sim_path)) = (var("BMWA_ECU_DIR"), var("BMWA_SIM_FILE")) else {
        eprintln!("BMWA_ECU_DIR / BMWA_SIM_FILE not set, skipping");
        return;
    };
    let mut sim = SimFile::load(&sim_path).unwrap();
    let mock = Mock::new();
    mock.st().ecu = Some(Box::new(move |req| {
        let mut r = sim.get_response(req, None, None)?;
        let len = tel_length_bmw_fast(&r)?;
        if len + 1 > r.len() {
            return None;
        }
        r.truncate(len + 1);
        r[len] = calc_checksum_bmw_fast(&r, len);
        Some(r)
    }));
    let jobs: Vec<Job> = [("d_motor", "IDENT"), ("d_motor", "FS_LESEN")]
        .iter()
        .map(|(s, j)| Job {
            sgbd: s.to_string(),
            job: j.to_string(),
            args: String::new(),
        })
        .collect();

    // the "car" run
    let mut obd = iface(&mock);
    obd.set_sgbd_file_name("d_motor");
    for j in &jobs {
        obd.log_meta(&format!("job: {} {} {}", j.sgbd, j.job, j.args));
    }
    let log = obd.log_handle();
    let mut ediabas = Ediabas::new(&ecu_dir);
    ediabas.set_interface(Box::new(obd));
    let recorded = run_all(&mut ediabas, &jobs);
    let _ = ediabas.close();
    drop(ediabas);
    let lines = log.lock().unwrap().clone();
    let tlog = Tlog::parse(&lines.join("\n")).unwrap();
    assert!(tlog.request_count() > 2, "{}", lines.join("\n"));
    assert!(recorded.contains("JOB_STATUS: S: OKAY"), "{recorded}");

    // protocol and job replay
    let o = run_protocol(&tlog);
    assert!(o.problems.is_empty(), "{:#?}", o.problems);
    let o = run_jobs(&tlog, std::path::Path::new(&ecu_dir));
    assert!(o.problems.is_empty(), "{:#?}", o.problems);
    assert_eq!(o.results, recorded);

    // the log as sim file
    let sim_text = to_sim(&tlog);
    let mut ediabas = Ediabas::new(&ecu_dir);
    ediabas.set_interface(Box::new(SimInterface::new(SimFile::parse(&sim_text))));
    assert_eq!(run_all(&mut ediabas, &jobs), recorded);
}
