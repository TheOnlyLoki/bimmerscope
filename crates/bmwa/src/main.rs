//! bmwa (bimmerscope): open source BMW diagnostics in the terminal.

mod app;
mod cable;
mod config;
mod index;
mod live;
mod telemetry_feed;
mod ui;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context;
use best::sim::SimInterface;
use clap::Parser;
use ratatui::crossterm::event::{self, Event, KeyEventKind};

#[derive(Parser, Clone)]
#[command(version, about)]
struct Args {
    /// Directory with the ECU description files (*.prg, *.grp). Remembered for next runs.
    #[arg(long, env = "BMWA_ECU_DIR")]
    ecu_dir: Option<PathBuf>,
    /// Answer diagnostic requests from an EdiabasLib .sim file instead of a car.
    #[arg(long, env = "BMWA_SIM_FILE")]
    sim: Option<PathBuf>,
    /// Serial port of the K+DCAN cable. Default: first FTDI cable found.
    #[arg(long, env = "BMWA_PORT")]
    port: Option<String>,
    /// Never send anything but reading requests. Clearing faults is disabled.
    #[arg(long)]
    read_only: bool,
    /// Run against a simulated car and a made-up cable. Needs no ECU files, no
    /// adapter, and never reads or writes your settings.
    #[arg(long, env = "BMWA_DEMO")]
    demo: bool,
    /// Record the session to an MCAP file for Foxglove. Without PATH:
    /// ~/.local/state/bmwa/drive-<time>.mcap
    #[arg(long, env = "BMWA_RECORD", value_name = "PATH", num_args = 0..=1)]
    record: Option<Option<PathBuf>>,
    /// Serve live data to Foxglove over WebSocket. Default address
    /// 127.0.0.1:8765 (this machine only). 0.0.0.0 shows the car data to the whole network.
    #[arg(
        long,
        env = "BMWA_FOXGLOVE",
        value_name = "ADDR",
        num_args = 0..=1,
        default_missing_value = "127.0.0.1:8765"
    )]
    foxglove: Option<std::net::SocketAddr>,
}

/// Telegram log of the cable interface, written to a file on exit.
static TELEGRAMS: OnceLock<Arc<Mutex<Vec<String>>>> = OnceLock::new();

/// Writes the telegram log to `$XDG_STATE_HOME/bmwa/` (else `~/.local/state/bmwa/`).
fn save_telegrams() -> Option<PathBuf> {
    let log = TELEGRAMS.get()?.lock().ok()?;
    if log.is_empty() {
        return None;
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    let dir = base.join("bmwa");
    std::fs::create_dir_all(&dir).ok()?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let path = dir.join(format!("telegrams-{secs}.log"));
    std::fs::write(&path, log.join("\n") + "\n").ok()?;
    Some(path)
}

/// Diagnostic interface for the worker thread. Built there, since interfaces are not `Send`.
fn make_interface(args: &Args) -> Option<Box<dyn best::Interface>> {
    if let Some(path) = &args.sim {
        return SimInterface::open(path)
            .ok()
            .map(|s| Box::new(s) as Box<dyn best::Interface>);
    }
    let port = args.port.clone().or_else(|| {
        cable::scan()
            .into_iter()
            .find(|p| p.is_ftdi())
            .map(|p| p.dev.display().to_string())
    })?;
    let iface = obd::ObdInterface::new(&port);
    let _ = TELEGRAMS.set(iface.log_handle());
    Some(Box::new(iface))
}

/// Builds the diagnostic interface on the worker's thread.
type MakeInterface = Box<dyn FnOnce() -> Option<Box<dyn best::Interface>> + Send>;

/// Telemetry outputs asked for with `--record` and `--foxglove`.
fn open_feed(args: &Args) -> anyhow::Result<telemetry_feed::Feed> {
    let record = match &args.record {
        None => None,
        Some(Some(path)) => Some(path.clone()),
        Some(None) => Some(
            telemetry::default_mcap_path()
                .context("no place to record: neither XDG_STATE_HOME nor HOME is set")?,
        ),
    };
    // The demo never looks at the real USB devices.
    let port = if args.demo {
        cable::demo_ports()
            .first()
            .map(|p| p.dev.display().to_string())
    } else {
        args.port.clone().or_else(|| {
            cable::scan()
                .into_iter()
                .find(|p| p.is_ftdi())
                .map(|p| p.dev.display().to_string())
        })
    };
    let feed = telemetry_feed::Feed::new(telemetry_feed::Config {
        record,
        ws: args.foxglove,
        port,
        sim: args.demo || args.sim.is_some(),
    })?;
    Ok(feed)
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if let Some(sim) = args.sim.as_ref().filter(|_| !args.demo) {
        std::fs::metadata(sim).with_context(|| format!("sim file {}", sim.display()))?;
    }
    let demo = args.demo.then(testkit::demo::Demo::new);
    let (ecu_dir, given) = match (&demo, args.ecu_dir.clone()) {
        (Some(demo), _) => (demo.dir().to_path_buf(), false),
        (None, Some(dir)) => (dir, true),
        (None, None) => match config::load_ecu_dir() {
            Some(dir) => (dir, false),
            None => {
                eprintln!("No ECU files folder set. Run once with: bmwa --ecu-dir /path/to/ecu");
                std::process::exit(2);
            }
        },
    };
    let files = index::list(&ecu_dir).with_context(|| format!("reading {}", ecu_dir.display()))?;
    if given && let Err(e) = config::save_ecu_dir(&ecu_dir) {
        eprintln!("warning: could not remember ECU folder: {e}");
    }
    let rx = index::spawn(files.iter().map(|f| f.path.clone()).collect());
    let mode = if args.read_only {
        diag::Mode::ReadOnly
    } else {
        diag::Mode::ReadAndClear
    };
    let make: MakeInterface = match &demo {
        Some(demo) => Box::new(demo.interface_factory()),
        None => {
            let args = args.clone();
            Box::new(move || make_interface(&args))
        }
    };
    let worker = diag::spawn(ecu_dir.clone(), make, diag::Options { mode });
    let feed = match open_feed(&args) {
        Ok(feed) => feed,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };
    let mut app = app::App::new(
        ecu_dir,
        files,
        rx,
        worker,
        args.read_only,
        demo.is_some(),
        feed,
    );
    if demo.is_none() && (args.sim.is_some() || args.port.is_some()) {
        app.tab = app::Tab::Faults;
    }

    let result = ratatui::run(|terminal| -> anyhow::Result<()> {
        while !app.quit {
            app.tick();
            terminal.draw(|f| ui::draw(f, &mut app))?;
            if event::poll(Duration::from_millis(100))?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                app.on_key(key);
            }
        }
        Ok(())
    });
    if let Some(path) = save_telegrams() {
        eprintln!("Telegram log: {}", path.display());
    }
    for path in app.feed.close() {
        eprintln!("MCAP recording: {}", path.display());
    }
    result
}
