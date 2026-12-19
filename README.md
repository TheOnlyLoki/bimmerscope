# bimmerscope

Open source diagnostics for BMW cars, in your terminal. Written in Rust.

Plug in a K+DCAN USB cable, press `S`, and see which control units in your
car have stored faults, in plain words. No Windows VM, no INPA, no
cracked software.

![Terminal demo: scan a simulated car, read and clear an engine fault, watch live engine data, check the adapter](docs/demo.gif)

*The demo above runs `bmwa --demo`: a simulated car, no cable and no BMW files.*

> **Status: early.** Works against recorded car data (EdiabasLib `.sim` files)
> and matches EdiabasLib output job for job. First tests on a real car (E87,
> K-line) are in progress.

## Features

- **Fault memory**: scan all modules, read faults with their text, clear them
  (with confirmation and a re-read to check the clear worked).
- **ECU file browser**: search all your SGBD files, see their jobs, results
  and tables.
- **Adapter check**: finds the cable, checks permissions and the USB latency
  timer, tells you what to fix.
- **Made for non-experts**: modules have plain names ("Engine", "Park
  distance"), not `D_MOTOR` or `JBBF87`.

Planned: live data with graphs, D-CAN (2007+ cars), ENET (F/G series).
Coding and flashing are out of scope.

## How it works

BMW's own tool chain (EDIABAS) describes every control unit in an SGBD file
(`.prg` / `.grp`). These files contain bytecode for a small virtual machine
(BEST/2) that builds the request telegrams and decodes the answers.

bimmerscope has its own implementation of that stack:

| Crate | What it does |
|---|---|
| `crates/sgbd` | Reads SGBD files: jobs, tables, documentation |
| `crates/best` | BEST/2 interpreter: runs jobs from the bytecode, all 184 opcodes |
| `crates/obd` | Serial transport for K+DCAN cables: DS2, KWP2000, BMW-FAST, 5-baud and fast init |
| `crates/diag` | Diagnosis worker for front ends (scan, faults, live data) and the safety gate that blocks writing requests |
| `crates/generic` | Experimental: OBD-II and plain KWP2000 without ECU files (scan, raw fault codes, engine live data). Library and `probe` example, no app tab yet, not tested on a car |
| `crates/telemetry` | Records car data to MCAP files, serves it live to Foxglove |
| `crates/bmwa` | The terminal app |

The design follows [EdiabasLib](https://github.com/uholeschak/ediabaslib) by
Ulrich Holeschak, which made this project possible. Golden tests run the same
jobs through EdiabasLib and bimmerscope and compare the results.

## You need

- A **K+DCAN USB cable** (FTDI based). Cars before about 03/2007 use the K-line:
  set the switch on the cable to K. Later cars use D-CAN.
- **ECU files** (`.prg` / `.grp`). They are BMW property and are **not**
  included. You need your own copy.
- Linux. Other platforms are planned.
- Rust (stable, edition 2024).

## Quick start

```bash
git clone https://github.com/TheOnlyLoki/bimmerscope
cd bimmerscope
cargo run --release -p bmwa -- --ecu-dir /path/to/ecu
```

The ECU folder is remembered in `~/.config/bmwa/config.toml`, so next time
`cargo run --release -p bmwa` is enough. The binary is called `bmwa`.

Options:

| Option | Env | Meaning |
|---|---|---|
| `--ecu-dir` | `BMWA_ECU_DIR` | Folder with your `.prg` / `.grp` files |
| `--port` | `BMWA_PORT` | Serial port of the cable. Default: first FTDI cable found |
| `--sim` | `BMWA_SIM_FILE` | Use an EdiabasLib `.sim` file instead of a car |
| `--read-only` | | Only send reading requests. Clearing faults is disabled |
| `--demo` | `BMWA_DEMO` | Run against a simulated car and a made-up cable. Needs no ECU files, never touches your settings |
| `--record [PATH]` | `BMWA_RECORD` | Record the whole session to an MCAP file for Foxglove. Without `PATH`: `~/.local/state/bmwa/drive-<time>.mcap` |
| `--foxglove [ADDR]` | `BMWA_FOXGLOVE` | Serve live data to Foxglove over WebSocket. Default `127.0.0.1:8765` |

### Try it without a car

```bash
cargo run --release -p bmwa -- --demo
```

`--demo` builds a synthetic car (engine, brakes, airbag, cluster, climate,
lights, park distance) in a temp folder, with a few invented faults and live
engine values that move. Scan it, clear its faults, open Live data. The header
shows `DEMO`. It does not read or write `~/.config/bmwa`, does not look at your
USB devices and sends nothing anywhere. All of it is made up in `crates/testkit`;
no BMW data is involved.

The animation at the top is recorded from this mode with
[VHS](https://github.com/charmbracelet/vhs) (needs `vhs`, `ttyd` and `ffmpeg`).
To regenerate `docs/demo.gif` from the repository root:

```bash
vhs docs/demo.tape
```

The tape builds the release binary first, then runs `bmwa --demo` in a neutral
shell. The size, theme and key presses are in `docs/demo.tape`.

### Cable setup (Linux)

Give the logged-in user access to the cable and set the USB latency timer to
1 ms (K-line timing needs it; the default is 16 ms):

```bash
printf '%s\n' 'SUBSYSTEM=="tty", ATTRS{idVendor}=="0403", ATTRS{idProduct}=="6001", TAG+="uaccess"' 'ACTION=="add", SUBSYSTEM=="usb-serial", DRIVER=="ftdi_sio", ATTR{latency_timer}="1"' | sudo tee /etc/udev/rules.d/70-kdcan.rules && sudo udevadm control --reload
```

Then unplug and replug the cable. The Adapter tab (`4`) shows whether
everything is ready.

### Run a single job

For debugging, run one job and see the raw telegrams:

```bash
cargo run -p obd --example car_job -- /path/to/ecu /dev/ttyUSB0 d_motor IDENT
```

## Recording and live view (Foxglove)

`crates/telemetry` writes live values, faults and module status to an
[MCAP](https://mcap.dev) file and can serve the same data over the Foxglove
WebSocket protocol. You analyse a drive in [Foxglove](https://foxglove.dev)
with plots and tables, live or afterwards. **No ROS needed.**

### With bmwa

```bash
# record the session to ~/.local/state/bmwa/drive-<time>.mcap
bmwa --record
# or to a file of your choice
bmwa --record /path/to/drive.mcap
# serve live to Foxglove on ws://127.0.0.1:8765
bmwa --foxglove
# both
bmwa --record --foxglove
```

Without these flags nothing is recorded and nothing listens on the network.

- The recording holds the module scan, every fault read, the live values
  of the Live data tab (with their time from the moment the ECU answered),
  and notices (read errors, safety gate refusals).
- In the Live data tab `M` starts and stops an MCAP recording while the app
  runs (a new file each time), unless `--record` was given. The header shows
  `● MCAP`. `R` is still the CSV recording.
- The Adapter tab (`4`) shows the file and its size, and the WebSocket
  address with the number of connected Foxglove clients.
- On quit the app prints `MCAP recording: <path>`.
- If writing fails (disk full, ...) the app shows a notice once and stops
  recording; the file written so far stays valid.
- **Network:** `--foxglove` listens on `127.0.0.1` by default, so only this
  computer can connect. Anyone who can connect sees the live car data
  (there is no password and no TLS). `--foxglove 0.0.0.0:8765` makes it
  visible to the whole network: use it only on a network you trust.
- Topics use the group file name as module and the English label as id, for
  example `/car/live/d_motor/engine_speed`, `/car/live/d_motor/coolant_temperature`.
  The example `fake_drive` and the layout file below use the same names.
- Values only appear in the file while live data is running (Enter on the
  Live data tab). Faults appear after the scan and when you open a module.

Try it without a car. The example drives 60 seconds of fake data (engine
speed, vehicle speed, coolant, battery, one fault after 30 s). With the
simulator, `bmwa --sim file.sim --record` does the same with real values:

```bash
# record to a file
cargo run -p telemetry --example fake_drive -- --mcap /tmp/fake.mcap
# serve live (waits for Foxglove to connect, then plays in real time)
cargo run -p telemetry --example fake_drive -- --ws 127.0.0.1:8765 --realtime
```

**Open a recording:** start the Foxglove app or open <https://app.foxglove.dev>,
choose "Open local file" and pick the `.mcap` file.

**Connect live:** in Foxglove choose "Open connection", then "Foxglove
WebSocket", URL `ws://127.0.0.1:8765`. The server speaks plain `ws://`
without TLS. If your browser blocks that from the web app, use the desktop
app.

**Layout:** in Foxglove open the layouts menu, "Import from file...", and pick
`docs/foxglove-layout.json`. It has plots for engine speed, vehicle speed,
coolant and battery, a fault list and a log panel. Plot paths look like
`/car/live/engine/engine_speed.value`.

Topics (JSON messages with JSON schema):

| Topic | Content |
|---|---|
| `/car/live/<module>/<id>` | `{ value, unit, label }`, one topic per value |
| `/car/faults` | module, code (`code_hex`), text, present, details |
| `/car/modules` | module, label, state (`ok`, `faults`, `no_answer`, `error`), variant |
| `/session` | start time, app version, vehicle, port, simulator flag |
| `/log` | notices (`foxglove.Log`) |

The files use JSON encoding, so `ros2 bag` can not read them (it needs CDR
messages). A ROS compatible encoding is a later item.

## Tests

```bash
cargo test --workspace
```

How the tests are organised, the env-gated and replay tests, and coverage: see [docs/testing.md](docs/testing.md).

Extra tests run when you point them at your files:

```bash
# parse every SGBD file
BMWA_ECU_DIR=/path/to/ecu cargo test --release -p sgbd
# compare against EdiabasLib output (see tools/oracle)
BMWA_ECU_DIR=... BMWA_SIM_FILE=... BMWA_GOLDEN_DIR=$PWD/target/golden cargo test --release -p best --test golden
```

`tools/oracle` builds EdiabasLib's test tool in the .NET 8 Docker image and
records reference output.

BMW-owned files must never be committed. `tools/check-no-bmw-files.sh` checks
tracked files (CI runs it). To check staged files on each commit, run
`git config core.hooksPath tools/hooks`.

## Safety

Reading faults is harmless. Clearing faults only deletes the stored entries;
it does not repair anything. Do not run diagnostics while driving. Use at your
own risk.

A safety gate sits between the ECU files and the car. Only known reading jobs
run, and every telegram is checked before it is sent: writing, coding, IO
control, routines, security access, resets and flashing are refused, even if a
job or a bug asks for them. Deleting faults is allowed only when you ask for it
(`C` in Fault memory). With `--read-only` it is not allowed at all. After a
refusal the gate stays closed until you press `X` in Fault memory. See
`crates/diag/src/gate.rs`.

## License

GPL-3.0-or-later, like EdiabasLib. Not affiliated with or endorsed by BMW AG.
BMW is a trademark of BMW AG.
