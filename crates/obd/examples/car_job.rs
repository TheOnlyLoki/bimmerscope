//! `cargo run -p obd --example car_job -- <ecu-dir> <port> <sgbd> <job> [args]`:
//! runs a job in the car through a K-line cable (e.g. K+DCAN on
//! `/dev/ttyUSB0`) and prints the result sets and the telegram log.
//!
//! Environment:
//! - `BMWA_TRACE_FILE=<path>` writes the BEST/2 trace.
//! - `BMWA_TELEGRAM_FILE=<path>` writes the telegram log (`.tlog` format, see
//!   `obd::tlog`). Copy it to `x.tlog` to use it as a replay test.
//! - `BMWA_RESULTS_FILE=<path>` writes the job results in the replay test
//!   format. Default: next to the telegram file, `x.telegrams` gives
//!   `x.results.txt`.

use std::path::PathBuf;

use best::Ediabas;
use obd::ObdInterface;
use obd::replay::format_job_results;
use obd::tlog::Job;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 4 {
        eprintln!("usage: car_job <ecu-dir> <port> <sgbd> <job> [args]");
        std::process::exit(2);
    }
    let job = Job {
        sgbd: a[2].clone(),
        job: a[3].clone(),
        args: a.get(4).cloned().unwrap_or_default(),
    };
    let mut iface = ObdInterface::new(&a[1]);
    iface.set_sgbd_file_name(&a[2]);
    iface.log_meta(&format!("job: {} {} {}", job.sgbd, job.job, job.args));
    let log = iface.log_handle();

    let mut ediabas = Ediabas::new(&a[0]);
    ediabas.set_interface(Box::new(iface));
    ediabas.vm_mut().trace = Some(Vec::new());
    let r = ediabas
        .resolve_sgbd(&job.sgbd)
        .and_then(|_| ediabas.execute_job(&job.job, &job.args, ""));

    if let Ok(path) = std::env::var("BMWA_TRACE_FILE") {
        std::fs::write(path, ediabas.vm().trace.as_ref().unwrap().join("\n")).unwrap();
    }
    if let Err(e) = &r {
        println!("error: {e}");
        for l in ediabas
            .vm()
            .trace
            .as_ref()
            .unwrap()
            .iter()
            .rev()
            .take(12)
            .rev()
        {
            println!("  {l}");
        }
    }
    let results = format_job_results(
        &job,
        &r.as_ref().map(|_| ()).map_err(|e| e.to_string()),
        ediabas.result_sets(),
    );
    print!("{results}");

    // Closes the port (interface drop stops the comm thread).
    let _ = ediabas.close();
    drop(ediabas);

    let log = log.lock().unwrap_or_else(|e| e.into_inner());
    let telegram_path = std::env::var("BMWA_TELEGRAM_FILE").ok();
    if let Some(path) = &telegram_path {
        std::fs::write(path, log.join("\n") + "\n").unwrap();
    }
    let results_path = std::env::var("BMWA_RESULTS_FILE")
        .ok()
        .map(PathBuf::from)
        .or_else(|| {
            telegram_path
                .as_ref()
                .map(|p| PathBuf::from(p).with_extension("results.txt"))
        });
    if let Some(path) = results_path {
        std::fs::write(path, &results).unwrap();
    }
    println!("TELEGRAMS:");
    for l in log.iter() {
        println!("  {l}");
    }
    if r.is_err() {
        std::process::exit(1);
    }
}
