.PHONY: all
all: check

.PHONY: check
check:
	cargo test
	cargo fmt -- --check
	cargo clippy -- -D warnings
	cargo audit

.PHONY: clean
clean:
	cargo clean