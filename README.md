# loglens

> Analyse gigabyte log files without loading them into memory.

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Tests](https://img.shields.io/badge/tests-15%20passing-brightgreen)](#development)
[![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20macOS%20%7C%20Windows-lightgrey)](#installation)

![loglens animated CLI demo](assets/demo.svg)

![loglens desktop GUI](assets/gui.svg)

*The desktop GUI (`--gui`): summary cards, level bars, hourly histogram and
tabbed top-errors / messages / IPs / status codes. Mock screenshot — bars and
histogram animate in, just like the real window fills after Analyze.*

## Why loglens?

Mainstream tools for this job are slow, memory-hungry, or unsafe. loglens is a
small, fast Rust binary with a CLI for scripting, a terminal UI, and a desktop
GUI for humans — no runtime, no daemon, no account, works offline.

## Architecture

![loglens architecture](assets/architecture.svg)

## Benchmarks

Measured locally on the release build (indicative, not a lab benchmark):

| Workload | Time | Notes |
|---|---|---|
| 30,500-line sample log | instant | 9.74% error rate, JSON + filter verified |

A fast log analyzer for large files, written in Rust. It never loads the
whole file into memory: small files (and stdin) are **streamed** line by
line, large files are split into newline-aligned byte ranges and analysed
**in parallel** across cores, then merged.

It reports:

- level counts — `ERROR` / `WARN` / `INFO` / `DEBUG` / other (with bars)
- error rate
- top normalised messages and top errors/warnings
  (`user 42 from 10.0.0.1` and `user 99 from 192.168.1.5` group together)
- top IPs and HTTP-like status codes, when present
  (access-log `"GET / HTTP/1.1" 404 …` and `status=503` styles)
- an hourly time-bucket histogram, when timestamps are parseable
  (`2026-12-31 10:23:45`, `2026-12-31T10:23:45Z`, `[31/Dec/2026:10:23:45 +0530]`,
  `Dec 31 10:23:45`)

## Usage

```sh
cargo build --release

# CLI report
./target/release/loglens app.log
./target/release/loglens app.log --top 20
./target/release/loglens app.log --filter timeout      # case-insensitive; alias --grep
./target/release/loglens app.log --json                # machine-readable
cat app.log | ./target/release/loglens -               # stream from stdin

# Interactive TUI
./target/release/loglens --tui app.log

# Desktop GUI (egui) — file optional; pick or drag-and-drop one in the window
./target/release/loglens --gui
./target/release/loglens --gui app.log --filter timeout --top 20
```

### TUI keys

| Key | Action |
|---|---|
| `q` / `Esc` | quit |
| `↑` / `↓` or `j` / `k` | scroll the top-errors list |
| `PgUp` / `PgDn` | scroll by a page |
| `Home` / `End` | jump to first / last |

The TUI shows a header (file, line count, error rate), colour-coded level
bars, the hourly histogram, a scrollable top-errors/warnings list, and
top IPs / status codes.

### Desktop GUI (`--gui`)

Modelled on mainstream log viewers (lnav, klogg, LogViewPlus), built with
[egui/eframe](https://github.com/emilk/egui) and native file dialogs via
[`rfd`](https://github.com/PolyMeilex/rfd):

- **Open** a file with the native picker, a typed path, or drag-and-drop onto
  the window, then hit **Analyze** (analysis runs on a background thread, so
  the window stays responsive on huge files)
- **Summary cards** — lines, errors, warnings, error rate, unique messages
- **Level bars** — colour-coded `ERROR`/`WARN`/`INFO`/`DEBUG`/other counts
  with percentages
- **Hourly histogram** — drawn bars with hover tooltips (bucket + line count)
- **Tabbed top lists** — top errors/warnings, top messages, top IPs and
  status codes (with reason phrases, e.g. `404 Not Found`), each with count
  bars and a row-search box
- **Filter box** — re-analyses counting only lines containing the term
  (case-insensitive, same as `--filter`); top-N slider for list length
- **Copy text report / Copy JSON / Export JSON...** (native save dialog)

Shortcuts: `Ctrl+O` open, `Ctrl+R` or `F5` analyze, `Ctrl+E` export JSON,
`Enter` in the path/filter box analyzes. `--gui` cannot be combined with
`--tui`/`--json` or stdin (`-`).

### Example

```text
$ loglens app.log
File: app.log
LogLens report
==============
Lines: 112 counted / 112 scanned   Bytes scanned: 6543
Error rate: 8.93% (10 errors)

Levels
------
ERROR         10   8.93% ███
WARN           1   0.89%
INFO         100  89.29% ██████████████████████████████
...
```

### JSON

`--json` emits `scanned_lines`, `total_lines`, `total_bytes`, `error_rate`,
`levels`, `top_messages`, `top_errors`, `top_ips`, `status_codes`, and
`histogram`. With `--filter`, `total_lines` is the matched count and
`scanned_lines` is everything read.

## Architecture

```
src/lib.rs    core library (no terminal code)
  Stats       aggregate + merge() for parallel reduction, to_text()/to_json()
  parsing     detect_level, normalize_message, extract_ips,
              extract_status, time_bucket — all allocation-light, no regex
  drivers     analyze_reader (streaming, one reused line buffer)
              analyze_file   (≥1 MiB: chunk_ranges() splits on newlines,
                              rayon par-iter over ranges, Stats::merge)
src/main.rs   CLI argument parsing + ratatui/crossterm TUI
src/gui.rs    egui/eframe desktop GUI (--gui): rfd file dialogs, background
              analysis thread, cards / level bars / drawn histogram / tabs
tests/        integration tests (file analysis, parallel == streaming, CLI,
              --gui flag parsing)
```

Dependencies: `rayon` for parallelism, `ratatui` + `crossterm` for the TUI,
`eframe` (egui, glow renderer) + `rfd` (native dialogs; xdg-portal on Linux,
no GTK) for the GUI. The core library (`src/lib.rs`) stays dependency-light:
JSON is serialised by hand and parsing uses no regex crate.

Design notes:

- **Chunking** — chunk boundaries are advanced to just past the next `\n`,
  so no line is ever split or double-counted; each worker opens its own
  file handle, seeks, and reads only its range.
- **Normalisation** — leading timestamps and level tokens are stripped,
  IPs become `<ip>`, digit runs become `#`, whitespace is collapsed, and
  messages are truncated to 160 chars, so repeated events group into one
  top entry.
- **Memory** — bounded by the number of *distinct* normalised messages,
  IPs, status codes, and hour buckets, not by file size.

## Development

```sh
cargo test
cargo build --release
```

## License

MIT — see [LICENSE](LICENSE). Copyright (c) 2026 Aarush Jain.

## Development

```sh
cargo test            # 15 tests
cargo build --release
cargo clippy --all-targets   # if clippy is installed
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug reports with a minimal reproducing
input are very welcome.

## Changelog

See [CHANGELOG.md](CHANGELOG.md).

## Licence

MIT © 2026 Aarush Jain — see [LICENSE](LICENSE). Use it, fork it, ship it;
just keep the copyright notice.

## Quick install

```sh
curl -fsSL https://raw.githubusercontent.com/Aarush1137/loglens/main/install.sh | sh   # Linux/macOS
cargo install --git https://github.com/Aarush1137/loglens --locked                  # any OS
```

Windows, Homebrew/Scoop/AUR/Nix and checksum verification: [docs/INSTALL.md](docs/INSTALL.md) · [FAQ](docs/FAQ.md)
