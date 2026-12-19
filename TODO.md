# TODO

Open points, roughly in order. See also the README roadmap.

## v1 (fault memory and live data on the E87)

- [ ] Car test: live data values and units plausible (rpm, coolant, battery, speed), dial with real rpm, K-line update rate
- [ ] Car test: clearing faults works on the real car (ignition fault stays gone)
- [ ] Car test: generic backend assumptions (`tools/generic_car_test.sh`, `docs/car-test.md` section 5)
- [ ] Release v0.1.0 (tag `v0.1.0`, release workflow builds the binaries)
- [ ] Live tab: recording path cut off in the notice box
- [ ] Header: cable text overlaps the tab bar at 80 columns
- [ ] Faults tab: retry key for a module whose read failed
- [ ] Module list: "+N more" marker when it does not fit
- [ ] Interpreter: virtual jobs (`_JOBS`, `_TABLES`), .NET number formatting edge cases

## Safety and tests (ideas from Ryun1/bimmer-bridge)

- [x] CI check that no BMW files (`.prg`, `.grp`, `.ipo`, `.ips`, `.sim` from BMW, ISTA/INPA data) are committed
- [x] Replay tests from recorded car telegrams (E87 logs become regression tests for K-line timing and decoding)
- [x] Telegram gate: judge every telegram before sending; `--read-only` mode (only identification, status and fault read services); latch after a refusal; read-only default for the ROS bridge
- [ ] Census: which communication concepts and opcodes the SGBD files use (prioritise D-CAN, DS2)
- [ ] Fuzzing for the SGBD parser and the BEST/2 interpreter
- [ ] Check who holds the cable; `systemd-inhibit` against sleep during a session
- [ ] Safety page (`docs/safety.md`), extend the car test guide

## Architecture

- [x] `crates/diag`: move the worker (scan, faults, live polling) out of the TUI, shared by TUI and bridges
- [x] Fix process-wide `SHARED_DATA` static in `crates/best/src/ops/misc.rs` (per VM instead)

## New backends and transports

- [x] `crates/generic` phase 1: OBD-II mode 01 PIDs (decode table), 03/07 DTCs, 04 clear, 09 VIN (masked), KWP2000 scan, 0x18 raw faults, 0x14 clear, 0x21/0x22 raw reads; gate extended; example `probe`; `tools/generic_car_test.sh`
- [ ] Generic backend: verify on the car (assumptions in `docs/car-test.md` section 5), then fix what the car shows
- [ ] Generic backend: 5 baud init for OBD-II (ISO 9141-2 and slow init ISO 14230-4); `crates/obd` has 5 baud only for physical KWP2000
- [ ] Generic backend: OBD-II over CAN (D-CAN, ISO 15765-4) for the E-series from 2007 and ELM327 adapters
- [ ] Generic backend: tester present while a session idles; mode 02 freeze frame, mode 0A permanent DTCs, mode 09 other info types
- [ ] Generic backend: TUI integration (scan, faults as raw codes, live engine values), only after the car test
- [ ] Generic backend: DS2 modules (no KWP2000 answer) and BMW fault code names via community YAML
- [ ] D-CAN transport (E-series from 2007)
- [ ] ENET (F/G series)
- [ ] ELM327 adapters
- [ ] Cable detection on macOS and Windows

## Integrations

- [ ] ROS 2 bridge `bmwa-ros` (Jazzy, `r2r`): `/car/diagnostics`, live values, scan/read services
- [ ] rosbridge (websocket)
- [x] `crates/telemetry`: MCAP recording and Foxglove WebSocket live view (JSON encoding, no ROS), example `fake_drive`, layout `docs/foxglove-layout.json`
- [x] Wire `crates/telemetry` into `bmwa`: flags `--record` and `--foxglove`, log live samples, faults, module status and notices
- [x] Make `docs/foxglove-layout.json` match the topics `bmwa` writes (`/car/live/d_motor/coolant_temperature`, ...) instead of the `fake_drive` names
- [ ] Drive recording: ROS compatible encoding (CDR) so `ros2 bag` can read the files, via the bridge; optional GPS
- [ ] Check `docs/foxglove-layout.json` against a current Foxglove app (written from the layout format, not tested in the app)
- [ ] MCP server so Claude can read faults and values (optional)
- [ ] Install packages: Homebrew formula, Linux tarballs

## Community data

- [ ] Module list per car model from the user's own INPA install (`--inpa-dir`, `CFGDAT/<series>.ENG`)
- [ ] Community YAML definitions (schema, CI validation, `tests:` block, `CONTRIBUTING.md` with own-measurement rule and DCO sign-off)
- [ ] "Lab" tab: raw read requests (whitelist), identifier scan, recording with OBD-II reference, byte correlation, YAML draft export

## Out of scope

Coding and flashing.
