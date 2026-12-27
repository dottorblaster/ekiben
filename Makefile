.PHONY: build test check fmt clean validate validate-kvm benchmark

build:
	cargo build --workspace

test:
	cargo test --workspace

check:
	cargo check --workspace

fmt:
	cargo fmt --all

validate:
	cargo test --workspace --locked

validate-kvm:
	cargo test -p ekiben-cli --test e2e_validation --locked -- --ignored --test-threads=1

benchmark:
	python3 scripts/benchmark.py

clean:
	cargo clean
