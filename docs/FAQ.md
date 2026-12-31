# FAQ

**Does loglens send data anywhere?** No — fully offline, no account/telemetry.

**Which OS?** Linux, macOS, Windows (terminal UI needs a modern terminal; the `--gui` desktop window needs a display).

**How do I update?** Re-run the installer or `cargo install --git https://github.com/Aarush1137/loglens --locked --force`.

**Found a bug?** Open an issue with OS, version (`loglens --version`), command and output.

**GUI or TUI?** `loglens --gui [file]` opens the egui desktop GUI (file picker, Analyze, cards, level bars, histogram, top-errors tabs); `loglens --tui file` is the terminal UI. Both use the same analysis engine as the CLI.
