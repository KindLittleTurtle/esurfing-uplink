# The client is a Rust workspace: crates/esurfing-uplink-core (config, state, portal,
# platform glue) and crates/esurfing-uplink (command line, manager, control panel).
VERSION := $(shell sed -n 's/^pub const VERSION: &str = "\(.*\)";$$/\1/p' crates/esurfing-uplink/src/cli.rs)

.PHONY: all build test fmt clippy check package clean

all: build

build:
	./scripts/build.sh

test:
	cargo test --workspace

fmt:
	cargo fmt --all -- --check

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

check: fmt clippy test

# Build what this host can link and assemble ../esurfing-uplink-<version>/.
package:
	./scripts/package.sh

clean:
	cargo clean
	rm -rf target/package "../esurfing-uplink-$(VERSION)"