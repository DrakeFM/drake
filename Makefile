.DEFAULT_GOAL := check

.PHONY: check
# Every crate, all targets. No installation.
check:
	cargo check --locked --workspace --all-targets

.PHONY: test
test:
	cargo test --locked --workspace

.PHONY: lint
lint:
	cargo fmt --all --check
	cargo clippy --locked --workspace --all-targets -- -D warnings

.PHONY: fmt
fmt:
	cargo fmt --all

.PHONY: deny
# Supply-chain gate: known advisories, yanked crates, licenses and sources
# (deny.toml). Fetches the advisory database, so it is not part of `check`.
deny:
	@command -v cargo-deny >/dev/null || { echo "cargo-deny is not installed: sudo pacman -S cargo-deny"; exit 1; }
	cargo deny check advisories bans licenses sources
