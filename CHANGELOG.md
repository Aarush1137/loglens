# Changelog

## 0.3.0 — 2026-12-31

- Desktop GUI (`--gui`, eframe/egui + rfd native dialogs): file picker / typed path / drag-and-drop, Analyze button with background-thread analysis, summary cards (lines, errors, warnings, error rate, unique messages), colour-coded level bars, drawn hourly histogram with hover tooltips, tabbed top errors/messages/IPs/status codes with row search, filter box, top-N slider, copy text/JSON report and Export JSON. Shortcuts Ctrl+O / Ctrl+R / F5 / Ctrl+E. `--gui` takes an optional file and cannot combine with `--tui`/`--json`/stdin. CLI and TUI unchanged.
- Animated GUI mock screenshot (`assets/gui.svg`) in README and GitHub Pages, alongside the animated CLI demo.

## 0.2.0 — 2026-12-31

- Mainstream packaging: install.sh/install.ps1, Homebrew/Scoop/AUR/Nix/deb metadata, cargo-dist config, docs/INSTALL + FAQ, issue/PR templates, SECURITY + CODE_OF_CONDUCT.

## 0.1.0 — 2026-12-31

- Initial release: CLI + ratatui TUI, JSON output, 11 tests.
