# Installing loglens

Analyse huge log files fast — streaming, parallel, CLI + TUI + desktop GUI (`loglens --gui`).

## One-liner (Linux/macOS)
```sh
curl -fsSL https://raw.githubusercontent.com/Aarush1137/loglens/main/install.sh | sh
```
## Windows
```powershell
iwr https://raw.githubusercontent.com/Aarush1137/loglens/main/install.ps1 | iex
```
## Cargo (any OS with Rust)
```sh
cargo install --git https://github.com/Aarush1137/loglens --locked
```
## From source
```sh
git clone https://github.com/Aarush1137/loglens && cd loglens && cargo build --release
```
Binary: `target/release/loglens`. Verify downloads against `SHA256SUMS` on the release page.
