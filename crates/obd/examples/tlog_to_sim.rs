//! `cargo run -p obd --example tlog_to_sim -- <log.tlog> [out.sim]`: converts
//! a recorded telegram log into an EdiabasLib `.sim` file (request/response
//! pairs), so the recorded car session can drive the app without a car:
//! `bmwa --sim out.sim`. Without `out.sim` the file goes to stdout.
//!
//! Requests without an answer are left out. The sim file contains the VIN if
//! the log did: do not publish it.

use obd::tlog::{Tlog, to_sim};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.is_empty() || a.len() > 2 {
        eprintln!("usage: tlog_to_sim <log.tlog> [out.sim]");
        std::process::exit(2);
    }
    let text = std::fs::read_to_string(&a[0]).unwrap_or_else(|e| {
        eprintln!("{}: {e}", a[0]);
        std::process::exit(1);
    });
    let log = Tlog::parse(&text).unwrap_or_else(|e| {
        eprintln!("{}: {e}", a[0]);
        std::process::exit(1);
    });
    let sim = to_sim(&log);
    match a.get(1) {
        Some(out) => {
            std::fs::write(out, sim).unwrap_or_else(|e| {
                eprintln!("{out}: {e}");
                std::process::exit(1);
            });
            eprintln!("wrote {out}");
        }
        None => print!("{sim}"),
    }
}
