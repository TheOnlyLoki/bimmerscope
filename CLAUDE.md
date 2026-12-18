# CLAUDE.md

Rules for AI agents (and humans) working in this repository.

## Project

bimmerscope: open source BMW diagnostics in the terminal, Rust, GPL-3.0-or-later.
Reads and clears fault memory and shows live data over a K+DCAN USB cable.
Design follows [EdiabasLib](https://github.com/uholeschak/ediabaslib) (C#, GPL-3.0).
Target user: a layperson. Plain names, units, no ECU jargon on the main screens.

| Crate | Role |
|---|---|
| `crates/sgbd` | SGBD file reader (`.prg` / `.grp`) |
| `crates/best` | BEST/2 interpreter and job runner, ported 1:1 from EdiabasLib |
| `crates/obd` | Serial transport (K-line: DS2, KWP2000, BMW-FAST), telegram logs, replay |
| `crates/diag` | Diagnosis worker for all front ends, telegram gate |
| `crates/telemetry` | MCAP recording and Foxglove WebSocket |
| `crates/bmwa` | Terminal app (ratatui) |

Open points: `TODO.md`. Test layout: `docs/testing.md`. Car test: `docs/car-test.md`.

## Hard rules

1. **Never commit BMW files.** No SGBD (`.prg`, `.grp`), INPA (`.ipo`, `.ips`, `.ENG`), EDIABAS, ISTA or NCS data, no BMW binaries or documents, no `.sim` files from BMW tools. Users supply their own ECU files. `tools/check-no-bmw-files.sh` runs in CI and as pre-commit hook (`git config core.hooksPath tools/hooks`); never bypass it.
2. **Never decompile BMW software** or copy values out of BMW files into the repository. Community data must come from own measurements.
3. **Safety first.** Only read services and explicit, user-confirmed fault clearing go to the car. Every telegram passes the gate in `crates/diag/src/gate.rs`. Do not widen the allowlists without a reason in the commit message and a test. No coding, flashing, actuator tests, security access (seed/key) or routines.
4. **No AI attribution** in commits or pull requests: no `Co-Authored-By` Claude lines, no "Generated with" footers.
5. **Private data stays private.** Car logs can contain the VIN. Keep them out of git (`car-logs/` is ignored; replay logs live in `$BMWA_REPLAY_DIR`).

## Code

- Rust edition 2024, stable toolchain. Match the surrounding style: naming, comment density, idioms.
- `crates/best` and `crates/obd` are ports: keep C# names and behaviour, including quirks (comment the quirk). See `crates/best/PORTING.md`.
- No new dependency without need. Pin exact versions that are at least two weeks old. Licenses must be GPL-3.0 compatible. No OpenSSL or C build dependencies; CI builds Linux, Windows and macOS.
- Errors with `thiserror`; the TUI must never panic on bad input, a missing cable or a failing ECU.
- Do not write to the real `~/.config` or `~/.local/state` in tests; use temp dirs.

## Tests

Working functionality comes before new features. Every feature and bug fix comes with tests.

- Unit tests next to the code, integration tests under `crates/<name>/tests/`.
- Prefer tests that run in CI without BMW files (synthetic SGBDs, mock serial link, replay fixtures).
- Env-gated tests use real files and must skip cleanly when the variables are missing:
  `BMWA_ECU_DIR` (ECU files), `BMWA_SIM_FILE` (EdiabasLib `.sim`), `BMWA_GOLDEN_DIR` (EdiabasLib reference output), `BMWA_REPLAY_DIR` (recorded car telegrams).
- Before handing work back, all of these must pass:

```bash
cargo fmt --all --check
RUSTFLAGS="-D warnings" cargo clippy --workspace --all-targets
cargo test --workspace
tools/check-no-bmw-files.sh
```

- Coverage: `cargo llvm-cov --workspace --summary-only`. Do not lower it.
- Golden tests compare against EdiabasLib output; if one fails, the Rust side is wrong until proven otherwise.

## Git

- Conventional Commits (`feat(diag): ...`, `fix(obd): ...`, `test(best): ...`, `docs: ...`, `ci: ...`).
- Code changes (features, fixes, tests, CI) go on a branch (`feat/<name>`, `fix/<name>`, `test/<name>`, `ci/<name>`) and into `main` through a pull request. The description says what changed, how it was tested and what was not tested. CI must be green before merging.
- Small doc or rule edits (README, TODO.md, CLAUDE.md, docs/) may go straight to `main`.
- Small, logical commits. Rebase the branch on `main` before opening the pull request. `main` must stay green.
- Tick or add items in `TODO.md` with the change that does them.

## Working as an agent

- Stay inside the files your task names; other agents may work on other crates at the same time.
- Report back tersely: files changed, what works, test results, gaps. Say plainly what was not tested, especially anything not run on a real car.
- When unsure whether something could write to a car, do not send it. Ask.
