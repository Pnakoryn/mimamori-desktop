.PHONY: build test lint lint-ci clean

build:
	cargo build --release --locked

test:
	cargo test --locked

lint:
	cargo fmt --check
	cargo clippy --all-targets --locked -- -D warnings
	ast-grep scan

lint-ci:
	zizmor --offline .github/workflows/*.yml

clean:
	cargo clean
