//! Probe the car without ECU files (experimental, not verified on a car).
//!
//! ```text
//! cargo run -p generic --example probe -- --port /dev/ttyUSB0 <command> [options]
//!
//! commands
//!   obd2                    OBD-II on the functional address: supported PIDs, one
//!                           snapshot, stored and pending fault codes, VIN (masked)
//!   scan                    look for KWP2000 modules: start communication, identify
//!       --addr 12,60,...    addresses (hex, comma separated), default 00..FF
//!       --range 10-3F       address range (hex)
//!       --ident 80,86       identification options of service 1A (hex)
//!   faults ADDR             fault memory of one module (service 18), raw bytes
//!       --status XX         statusOfDTC byte, default 02
//!       --group XXXX        group of DTC, default FF00
//!   raw ADDR local XX       service 21 read of a local identifier
//!   raw ADDR common XXXX    service 22 read of a common identifier
//!   live                    OBD-II engine values, repeated
//!       --count N           rounds, default until Ctrl-C
//!
//! options
//!   --port PORT             serial port of the K+DCAN cable (switch on K)
//!   --timeout MS            answer timeout
//!   --tlog PATH             telegram log, default $XDG_STATE_HOME/bmwa/generic-<time>-<command>.tlog
//!   --show-vin              print the VIN unmasked
//!   --clear                 after reading, offer to clear faults (obd2, faults only);
//!                           needs a typed confirmation
//! ```
//!
//! Read only unless `--clear`. Every telegram passes the safety gate.
//! The telegram log and the printed identification bytes can contain the
//! VIN: do not post them.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use diag::{Gate, Mode};
use generic::kline::{Error, KLine, Timing};
use generic::kwp::{FaultQuery, IdentResult, Module, ScanOptions, StartResult, scan};
use generic::obd2::{LIVE_PIDS, Obd2, pid_def};
use obd::tlog::hex;

struct Args {
    port: String,
    command: String,
    rest: Vec<String>,
    tlog: Option<PathBuf>,
    timeout: Option<i32>,
    show_vin: bool,
    clear: bool,
    addr: Option<Vec<u8>>,
    range: Option<(u8, u8)>,
    ident: Option<Vec<u8>>,
    status: Option<u8>,
    group: Option<u16>,
    count: Option<u32>,
}

fn parse_hex(s: &str) -> Result<u32, String> {
    u32::from_str_radix(s.trim_start_matches("0x"), 16)
        .map_err(|_| format!("not a hex number: {s}"))
}

fn parse_byte(s: &str) -> Result<u8, String> {
    u8::try_from(parse_hex(s)?).map_err(|_| format!("more than one byte: {s}"))
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let mut a = Args {
        port: String::new(),
        command: String::new(),
        rest: Vec::new(),
        tlog: None,
        timeout: None,
        show_vin: false,
        clear: false,
        addr: None,
        range: None,
        ident: None,
        status: None,
        group: None,
        count: None,
    };
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--port" => a.port = value("--port")?,
            "--tlog" => a.tlog = Some(PathBuf::from(value("--tlog")?)),
            "--timeout" => {
                a.timeout = Some(value("--timeout")?.parse().map_err(|_| "bad --timeout")?)
            }
            "--show-vin" => a.show_vin = true,
            "--clear" => a.clear = true,
            "--addr" => {
                a.addr = Some(
                    value("--addr")?
                        .split(',')
                        .map(parse_byte)
                        .collect::<Result<_, _>>()?,
                )
            }
            "--range" => {
                let v = value("--range")?;
                let (lo, hi) = v.split_once('-').ok_or("--range needs LO-HI")?;
                a.range = Some((parse_byte(lo)?, parse_byte(hi)?));
            }
            "--ident" => {
                a.ident = Some(
                    value("--ident")?
                        .split(',')
                        .map(parse_byte)
                        .collect::<Result<_, _>>()?,
                )
            }
            "--status" => a.status = Some(parse_byte(&value("--status")?)?),
            "--group" => {
                a.group =
                    Some(u16::try_from(parse_hex(&value("--group")?)?).map_err(|_| "bad --group")?)
            }
            "--count" => a.count = Some(value("--count")?.parse().map_err(|_| "bad --count")?),
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ if a.command.is_empty() => a.command = arg,
            _ => a.rest.push(arg),
        }
    }
    if a.port.is_empty() {
        return Err("--port is required".into());
    }
    if a.command.is_empty() {
        return Err("no command".into());
    }
    Ok(a)
}

fn usage() {
    eprintln!(
        "usage: probe --port PORT [--tlog PATH] [--timeout MS] [--show-vin] [--clear] \
         obd2 | scan [--addr A,B | --range LO-HI] [--ident 80,86] | \
         faults ADDR [--status XX] [--group XXXX] | raw ADDR local XX | raw ADDR common XXXX | \
         live [--count N]\n(see the header of crates/generic/examples/probe.rs)"
    );
}

fn default_tlog(command: &str) -> Option<PathBuf> {
    let dir = diag::live::state_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(dir.join(format!("generic-{secs}-{command}.tlog")))
}

/// Typed confirmation: the whole word CLEAR.
fn confirm(what: &str) -> bool {
    print!("Type CLEAR to erase {what}: ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).is_ok() && line.trim() == "CLEAR"
}

fn report<T>(what: &str, r: Result<T, Error>, show: impl FnOnce(T)) {
    match r {
        Ok(v) => show(v),
        Err(e) => println!("{what}: {e}"),
    }
}

fn obd2(line: &mut KLine, args: &Args) -> Result<(), Error> {
    let mut obd = Obd2::start(line)?;
    println!(
        "ECU {:02X} answered, key bytes {}",
        obd.ecu,
        hex(&obd.key_bytes)
    );
    let supported = match obd.supported_pids() {
        Ok(p) => {
            let names: Vec<String> = p
                .iter()
                .map(|p| match pid_def(*p) {
                    Some(d) => format!("{p:02X} ({})", d.name),
                    None => format!("{p:02X}"),
                })
                .collect();
            println!("Supported PIDs ({}): {}", p.len(), names.join(", "));
            p
        }
        Err(e) => {
            println!("Supported PIDs: {e}");
            Vec::new()
        }
    };
    report("Warning light", obd.mil_status(), |m| {
        println!(
            "Warning light {}, {} stored fault(s), raw {}",
            if m.mil_on { "on" } else { "off" },
            m.dtc_count,
            hex(&m.raw)
        )
    });
    let pids: Vec<u8> = LIVE_PIDS
        .iter()
        .copied()
        .filter(|p| supported.contains(p))
        .collect();
    for (pid, r) in obd.snapshot(&pids) {
        match r {
            Ok(r) => println!("  {r}   [raw {}]", hex(&r.raw)),
            Err(e) => println!("  PID {pid:02X}: {e}"),
        }
    }
    report("Stored faults (mode 03)", obd.stored_dtcs(), |d| {
        println!(
            "Stored faults: {}",
            list(&d.iter().map(|d| d.code()).collect::<Vec<_>>())
        )
    });
    report("Pending faults (mode 07)", obd.pending_dtcs(), |d| {
        println!(
            "Pending faults: {}",
            list(&d.iter().map(|d| d.code()).collect::<Vec<_>>())
        )
    });
    report("VIN (mode 09)", obd.vin(), |v| {
        if args.show_vin {
            println!("VIN: {}", v.reveal())
        } else {
            println!("VIN: {v} (--show-vin shows it)")
        }
    });
    if args.clear {
        if confirm("the stored fault codes (OBD-II mode 04)") {
            match obd.clear_dtcs() {
                Ok(()) => println!("Cleared."),
                Err(e) => println!("Clear failed: {e}"),
            }
            report("Stored faults (mode 03)", obd.stored_dtcs(), |d| {
                println!(
                    "Stored faults now: {}",
                    list(&d.iter().map(|d| d.code()).collect::<Vec<_>>())
                )
            });
        } else {
            println!("Not cleared.");
        }
    }
    let _ = obd.stop();
    Ok(())
}

fn list(items: &[String]) -> String {
    if items.is_empty() {
        "none".into()
    } else {
        items.join(", ")
    }
}

fn do_scan(line: &mut KLine, args: &Args) -> Result<(), Error> {
    let mut options = ScanOptions::default();
    if let Some(a) = &args.addr {
        options.addresses = a.clone();
    } else if let Some((lo, hi)) = args.range {
        options.addresses = (lo..=hi).collect();
    }
    if let Some(i) = &args.ident {
        options.ident_options = i.clone();
    }
    if let Some(t) = args.timeout {
        options.timeout_ms = t;
    }
    let found = scan(line, &options, |p| {
        match p.found {
            Some(_) => eprintln!("[{}/{}] {:02X} answered", p.done, p.total, p.address),
            None if p.done % 16 == 0 || p.done == p.total => {
                eprintln!("[{}/{}] {:02X} ...", p.done, p.total, p.address)
            }
            None => {}
        }
        true
    })?;
    println!("{} module(s) answered", found.len());
    for m in &found {
        match &m.start {
            StartResult::Positive { key_bytes } => {
                println!("{:02X}: started, key bytes {}", m.address, hex(key_bytes))
            }
            StartResult::Negative { nrc } => {
                println!(
                    "{:02X}: refused start communication, code {nrc:02X}",
                    m.address
                )
            }
            StartResult::Other(d) => println!("{:02X}: odd answer {}", m.address, hex(d)),
        }
        for i in &m.idents {
            match &i.result {
                IdentResult::Data(d) => println!("    ident {:02X}: {}", i.option, hex(d)),
                IdentResult::Negative(n) => {
                    println!("    ident {:02X}: refused, code {n:02X}", i.option)
                }
                IdentResult::NoAnswer => println!("    ident {:02X}: no answer", i.option),
                IdentResult::Failed(e) => println!("    ident {:02X}: {e}", i.option),
            }
        }
    }
    println!("Raw bytes. Identification can contain the VIN: do not post this output.");
    Ok(())
}

fn faults(line: &mut KLine, args: &Args) -> Result<(), Error> {
    let addr = args
        .rest
        .first()
        .ok_or_else(|| Error::Unexpected("faults needs a module address".into()))
        .and_then(|a| parse_byte(a).map_err(Error::Unexpected))?;
    let query = FaultQuery {
        status: args.status.unwrap_or(FaultQuery::default().status),
        group: args.group.unwrap_or(FaultQuery::default().group),
    };
    let mut m = Module::start(line, addr)?;
    println!("{addr:02X}: started, key bytes {}", hex(&m.key_bytes));
    let show = |m: &mut Module| match m.faults(query) {
        Ok(f) => {
            println!("request {}", hex(&f.request));
            println!("answer  {}", hex(&f.raw));
            for e in &f.entries {
                println!("  code {} status {:02X}", e.code_hex(), e.status);
            }
            if let Some(p) = &f.parse_error {
                println!("  does not fit the expected format: {p}");
            }
        }
        Err(e) => println!("faults: {e}"),
    };
    show(&mut m);
    if args.clear {
        if confirm(&format!(
            "the fault memory of module {addr:02X} (service 14, all groups)"
        )) {
            match m.clear_faults() {
                Ok(()) => println!("Cleared."),
                Err(e) => println!("Clear failed: {e}"),
            }
            show(&mut m);
        } else {
            println!("Not cleared.");
        }
    }
    let _ = m.stop();
    Ok(())
}

fn raw(line: &mut KLine, args: &Args) -> Result<(), Error> {
    let bad = |m: &str| Error::Unexpected(m.to_string());
    let [addr, kind, id] = args.rest.as_slice() else {
        return Err(bad("raw needs ADDR local|common ID"));
    };
    let addr = parse_byte(addr).map_err(Error::Unexpected)?;
    let id = parse_hex(id).map_err(Error::Unexpected)?;
    let mut m = Module::start(line, addr)?;
    let r = match kind.as_str() {
        "local" => m.read_local(u8::try_from(id).map_err(|_| bad("local id is one byte"))?),
        "common" => m.read_common(u16::try_from(id).map_err(|_| bad("common id is two bytes"))?),
        _ => return Err(bad("raw needs local or common")),
    };
    report("raw read", r, |r| {
        println!("request {}", hex(&r.request));
        println!("answer  {}", hex(&r.response));
        println!(
            "payload {} (identifier echoed: {})",
            hex(&r.payload),
            r.id_echoed
        );
    });
    let _ = m.stop();
    Ok(())
}

fn live(line: &mut KLine, args: &Args) -> Result<(), Error> {
    let mut obd = Obd2::start(line)?;
    let pids: Vec<u8> = match obd.supported_pids() {
        Ok(s) => LIVE_PIDS
            .iter()
            .copied()
            .filter(|p| s.contains(p))
            .collect(),
        Err(e) => {
            println!("Supported PIDs: {e}; trying the default set");
            LIVE_PIDS.to_vec()
        }
    };
    println!("PIDs: {}", hex(&pids));
    let started = std::time::Instant::now();
    let mut failures = 0;
    let mut round = 0;
    while args.count.is_none_or(|n| round < n) {
        round += 1;
        let snap = obd.snapshot(&pids);
        let ok = snap.iter().filter(|(_, r)| r.is_ok()).count();
        let text: Vec<String> = snap
            .iter()
            .map(|(p, r)| match r {
                Ok(r) => r.to_string(),
                Err(_) => format!("PID {p:02X}: -"),
            })
            .collect();
        println!(
            "[{:>7} ms] {}",
            started.elapsed().as_millis(),
            text.join(" | ")
        );
        failures = if ok == 0 { failures + 1 } else { 0 };
        if failures >= 5 {
            println!("Nothing answers any more, stopping.");
            break;
        }
    }
    let _ = obd.stop();
    Ok(())
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(m) => {
            if !m.is_empty() {
                eprintln!("{m}");
            }
            usage();
            return ExitCode::from(2);
        }
    };
    if args.clear && !matches!(args.command.as_str(), "obd2" | "faults") {
        eprintln!("--clear works with obd2 and faults only");
        return ExitCode::from(2);
    }
    let mode = if args.clear {
        Mode::ReadAndClear
    } else {
        Mode::ReadOnly
    };
    println!(
        "{}",
        if args.clear {
            "Clear mode: faults are only erased after you type CLEAR."
        } else {
            "Read only."
        }
    );
    let mut timing = Timing::default();
    if let Some(t) = args.timeout {
        timing.timeout_ms = t;
    }
    let mut line = match KLine::open(&args.port, Gate::new(mode), timing) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let tlog = args.tlog.clone().or_else(|| default_tlog(&args.command));
    if let Some(path) = &tlog {
        match line.set_tlog(path) {
            Ok(()) => println!("Telegram log: {}", path.display()),
            Err(e) => eprintln!("no telegram log: {e}"),
        }
    }
    line.log_meta(&format!("probe {}", args.command));
    let r = match args.command.as_str() {
        "obd2" => obd2(&mut line, &args),
        "scan" => do_scan(&mut line, &args),
        "faults" => faults(&mut line, &args),
        "raw" => raw(&mut line, &args),
        "live" => live(&mut line, &args),
        other => {
            eprintln!("unknown command {other}");
            usage();
            return ExitCode::from(2);
        }
    };
    let _ = line.flush_log();
    if let Some(msg) = line.gate().latched() {
        eprintln!("Safety gate closed: {msg}");
    }
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("Failed: {e}");
            ExitCode::from(1)
        }
    }
}
