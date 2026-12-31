build:
	cargo build --release
test:
	cargo test
fmt:
	cargo fmt --check
clippy:
	cargo clippy --all-targets -- -D warnings
install:
	cargo install --path . --locked
release:
	cargo build --release && tar -czf loglens-$$(uname -m)-$$(uname -s | tr A-Z a-z).tar.gz -C target/release loglens
