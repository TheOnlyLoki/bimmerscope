# First car test (laptop)

Read only: nothing in this guide clears faults or changes the car.

## 1. Set up the laptop (at home)

1. Install Rust and git:

   ```bash
   sudo dnf install -y git gcc
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
   source ~/.cargo/env
   ```

   (Debian/Ubuntu: `sudo apt install -y git build-essential` instead of `dnf`.)

2. Get the code and build it (takes a few minutes the first time):

   ```bash
   git clone https://github.com/TheOnlyLoki/bimmerscope ~/bimmerscope
   cd ~/bimmerscope
   cargo build --release -p bmwa -p obd --examples
   ```

3. Copy the ECU files (about 1.7 GB, not in git). From the desktop PC:

   ```bash
   rsync -a --info=progress2 ~/Downloads/de.holeschak.bmw_deep_obd/files/EcuRenamed/ <laptop>:ecu/
   ```

   Or copy the `EcuRenamed` folder with a USB stick to `~/ecu` on the laptop.
   Also copy `Configurations/Sample/obd.sim` to `~/ecu-sim/obd.sim` for the offline check.

4. Cable access: plug in the cable, then:

   ```bash
   printf '%s\n' 'SUBSYSTEM=="tty", ATTRS{idVendor}=="0403", ATTRS{idProduct}=="6001", TAG+="uaccess"' 'ACTION=="add", SUBSYSTEM=="usb-serial", DRIVER=="ftdi_sio", ATTR{latency_timer}="1"' | sudo tee /etc/udev/rules.d/70-kdcan.rules && sudo udevadm control --reload
   ```

   Unplug and replug the cable.

5. Offline check, no car needed:

   ```bash
   ./target/release/bmwa --ecu-dir ~/ecu --sim ~/ecu-sim/obd.sim
   ```

   Press `S`. You should see about 14 modules, "Park distance" with 1 fault.
   Press `4`: the Adapter tab should show the cable with green checks
   (latency 1 ms, access OK). Press `q` to quit.

## 2. In the car

1. Laptop on battery or charged. Cable switch on **K**.
2. Plug the cable into the OBD port (driver footwell, left of the steering column).
3. Ignition **on** (key position 2, dashboard lights on), engine **off**.
4. Run the test script:

   ```bash
   cd ~/bimmerscope
   tools/car_test.sh ~/ecu
   ```

   It finds the cable by itself and prints `Cable: /dev/ttyUSB…`.
   It runs IDENT on 5 modules and reads the fault memory of 2. Each line shows
   `exit 0` when the module answered. Takes up to 6 minutes when nothing answers.

5. If at least one module answered, try the app:

   ```bash
   ./target/release/bmwa
   ```

   Press `S` and wait for the scan. Look at the faults. **Do not press `C`** (clear) yet.
   Take a photo or note what you see. Press `q` to quit. The app prints
   `Telegram log: ~/.local/state/bmwa/telegrams-<number>.log`: send that file too.

6. Optional: record the drive. Start the app with `--record`:

   ```bash
   ./target/release/bmwa --record
   ```

   Press `S` for the scan, then `3` and `Enter` for live data. Everything the
   app reads (live values, faults, module status, notices) goes into one file
   `~/.local/state/bmwa/drive-<number>.mcap`. When you press `q` the app
   prints `MCAP recording: <path>`. At home open Foxglove, "Open local file",
   pick the file (see "Recording and live view" in the README). Without
   `--record` you can also press `M` in the live data tab to start and stop a
   recording while the app runs; the header shows `● MCAP` meanwhile.

7. Ignition off, unplug the cable.

Long tests drain the battery. Keep it under 30 minutes with the engine off.

## 3. Send the results

The script prints `Send this file: car-logs/<time>.tar.gz`. Copy that file
to the desktop PC (for example into `~/Projects/BMW_Analyzer/car-logs/`)
and say so in the chat.

## 4. Turn a car log into a replay test

Every telegram log (`.tlog` format, described in `crates/obd/src/tlog.rs`) can be
played back without the car. The test feeds the recorded cable answers, with
their recorded timing, to the K-line code and checks that it sends the same
telegrams, returns the same results and reads the answers at the same times.
It catches changes in framing, timing and decoding.

Where the logs come from:

- `tools/car_test.sh` writes `car-logs/<time>/<sgbd>-<job>.telegrams` and
  `<sgbd>-<job>.results.txt` for every job (the results file is what the job
  returned in the car).
- The app writes `~/.local/state/bmwa/telegrams-<number>.log` on exit.

Add a log to your own replay set (the folder is yours, outside git):

```bash
mkdir -p ~/bmwa-replay
cp car-logs/<time>/d_motor-IDENT.telegrams ~/bmwa-replay/e87-d_motor-ident.tlog
cp car-logs/<time>/d_motor-IDENT.results.txt ~/bmwa-replay/e87-d_motor-ident.results.txt
BMWA_REPLAY_DIR=~/bmwa-replay cargo test -p obd --test replay -- --nocapture
```

- Without ECU files only the protocol replay runs: the recorded requests go
  through the interface, no BEST/2 jobs.
- With `BMWA_ECU_DIR=~/ecu` the recorded jobs (`# job:` line, written by
  `car_job`) run too, and their results must equal the `.results.txt` next to
  the log. Without that file the job replay is skipped.
  `BMWA_REPLAY_UPDATE=1` writes the results file from the replay (use it for
  logs of the app, or after a change you checked by hand).
- Logs of the app have no `# job:` line and run as protocol replay. Logs with
  frequent mode (live data) are skipped.

Do not commit these files, and do not post them: the IDENT answers contain the
VIN, which is personal data. The logs in `crates/obd/tests/replay/` are made
up (marked `; bimmerscope test fixture`) and are the only ones in git. They
come from a mock ECU: `BMWA_REPLAY_UPDATE=1 cargo test -p obd --lib fixtures`
rewrites them after a change of the log format.

A log can also drive the app without a car:

```bash
cargo run -p obd --example tlog_to_sim -- ~/bmwa-replay/e87-d_motor-ident.tlog /tmp/e87.sim
./target/release/bmwa --ecu-dir ~/ecu --sim /tmp/e87.sim
```

The sim file answers the recorded requests and nothing else. Requests that
got no answer are left out.

Limits: idle telegrams (tester present) and bytes the interface never read
are not in the log. The bytes of one telegram arrive all at once in the replay.

## 5. Generic backend (no ECU files, experimental)

`crates/generic` talks plain OBD-II and KWP2000 to the car, without SGBD
files. It has no app tab yet. This test checks the assumptions it is built
on, before anything is wired into the app. Read only: the script never clears.

Same set-up as section 2 (cable switch on **K**, ignition **on**, engine
**off**). The ECU files are not needed.

```bash
cd ~/bimmerscope
tools/generic_car_test.sh            # or: tools/generic_car_test.sh /dev/ttyUSB1
```

What it does, in this order:

1. `obd2`: OBD-II on the functional address 0x33. Supported PIDs, one value
   of each supported engine PID, warning light, stored and pending fault
   codes, VIN (shown masked: only the last 4 characters).
2. `live --count 5`: five rounds of engine values (shows the update rate).
3. `scan`: start communication and identification (service 1A, options 80 and 86)
   for the addresses 00 to FF. About 3 to 5 minutes when little answers.
4. `faults ADDR` (service 18, request `18 02 FF 00`) and again with status 00
   (`18 00 FF 00`) for every module that started.

Everything lands in `car-logs/generic-<time>/` (`<step>.txt` output and
`<step>.tlog` telegram log) and in `car-logs/generic-<time>.tar.gz`.
Send that file. The telegram logs and the identification bytes can contain
the VIN: send them privately, do not post them. A single step by hand:

```bash
cargo run --release -p generic --example probe -- --port /dev/ttyUSB0 obd2
cargo run --release -p generic --example probe -- --port /dev/ttyUSB0 faults 12
```

(`--clear` exists for `obd2` and `faults` and asks for a typed `CLEAR`.
The script never uses it. Do not try it before the read tests make sense.)

Assumptions this test checks (all of them unverified until it ran):

| Question | Where to look |
|---|---|
| Does the E87 engine ECU answer OBD-II on the K-line (fast init, header with 3 bytes)? | `obd2.txt`: a line `ECU 12 answered, key bytes ...`. `Failed: no answer` means it does not (ISO 9141-2 with 5 baud init, or CAN only: the 5 baud init is not implemented in the generic backend). |
| Which PIDs are supported, do the values make sense (rpm 0 with the engine off, coolant, battery voltage)? | `obd2.txt`, `live.txt` |
| Does mode 03 answer without a count byte, zero padded? Mode 09 PID 02 in 5 messages? | `obd2.tlog`: the `Resp:` lines after `Request: C1 33 F1 03` and `C2 33 F1 09 02` |
| Which modules use KWP2000 on the K-line, which stay silent (DS2 only)? | `scan.txt`: the addresses with `started`. Compare with the modules the app finds with ECU files. |
| Is the 0x18 request `18 02 FF 00` right, and what do the answers look like (`58 n (code, code, status) * n`)? | `faults-<ADDR>.txt` and `...-status00.txt`: `answer` line, `does not fit the expected format`, or `negative response` with the code. |
| Do the timings (answer timeout 500 ms, 55 ms between telegrams, 5 ms between request bytes, 200 ms idle before the wake up) work? | Many `no answer` where an answer is expected; `*** ... ` lines in the `.tlog` |

## What errors mean

| Seen | Meaning |
|---|---|
| `IFH-0003`, "No echo received" | The cable does not echo bytes. Check the K/D-CAN switch. |
| `IFH-0009`, "No header" | The module did not answer. Ignition on? Switch on K? |
| `IFH-0018` | Cable not found or no access. Replug, check step 1.4. |
| `exit 124` | Timeout after 60 s. |
