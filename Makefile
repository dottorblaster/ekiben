.PHONY: build test check fmt clean

build:
	cargo build --workspace

test:
	cargo test --workspace

check:
	cargo check --workspace

fmt:
	cargo fmt --all

clean:
	cargo clean
