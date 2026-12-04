#!/bin/sh
# build.sh - build the client for one target.
#
#   ./scripts/build.sh                     # the host, release profile
#   ./scripts/build.sh --target <triple>   # another target
#   ./scripts/build.sh --list-targets      # the targets a release ships
#   ./scripts/build.sh --test              # cargo test --workspace
#   ./scripts/build.sh --check             # cargo fmt --check and clippy -D warnings
#   ./scripts/build.sh --strict            # check, test, then the build
#
# The version comes from crates/esurfing-uplink/src/cli.rs, the single place the client
# declares it. The build stamps ESURFING_UPLINK_BUILD_STAMP into the binary, which is
# what makes `esurfing-uplink version` print `esurfing-uplink <ver> (<stamp>)`.
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^pub const VERSION: &str = "\(.*\)";$/\1/p' crates/esurfing-uplink/src/cli.rs)
if [ -z "$VERSION" ]; then
	echo "build.sh: cannot read VERSION from crates/esurfing-uplink/src/cli.rs" >&2
	exit 1
fi

# Windows hands the shell a different path for /usr/bin/sha256sum, so probe.
sha256() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | cut -d' ' -f1
	else
		shasum -a 256 "$1" | cut -d' ' -f1
	fi
}

TARGETS="x86_64-pc-windows-gnu i686-pc-windows-gnu aarch64-pc-windows-msvc
x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu armv7-unknown-linux-gnueabihf
i686-unknown-linux-gnu x86_64-apple-darwin aarch64-apple-darwin
x86_64-unknown-freebsd"

TARGET=""
MODE="build"
for arg in "$@"; do
	case "$arg" in
	--target)
		TARGET=1
		;;
	--list-targets)
		echo "$TARGETS"
		exit 0
		;;
	--test) MODE=test ;;
	--check) MODE=check ;;
	--strict) MODE=strict ;;
	-h | --help)
		sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
		exit 0
		;;
	-*)
		echo "build.sh: unknown option $arg" >&2
		exit 2
		;;
	*)
		if [ "$TARGET" = "1" ]; then
			TARGET="$arg"
		else
			echo "build.sh: unexpected argument $arg" >&2
			exit 2
		fi
		;;
	esac
done
if [ "$TARGET" = "1" ]; then
	echo "build.sh: --target needs a triple" >&2
	exit 2
fi

# The installers ship byte-for-byte as they are, so check them first.
if [ -x scripts/verify-scripts.sh ]; then
	sh scripts/verify-scripts.sh >/dev/null
fi

run_checks() {
	echo "  -> cargo fmt --check"
	cargo fmt --all -- --check
	echo "  -> cargo clippy -D warnings"
	cargo clippy --workspace --all-targets -- -D warnings
}

run_tests() {
	echo "  -> cargo test"
	cargo test --workspace
}

case "$MODE" in
check) run_checks ;;
test) run_tests ;;
strict)
	run_checks
	run_tests
	;;
esac

STAMP=$(date -u +%Y-%m-%dT%H:%M:%SZ)
ESURFING_UPLINK_BUILD_STAMP="$STAMP"
export ESURFING_UPLINK_BUILD_STAMP

if [ -n "$TARGET" ]; then
	echo "  -> cargo build --release --target $TARGET"
	cargo build --release --target "$TARGET"
	case "$TARGET" in
	*windows*) BIN="target/$TARGET/release/esurfing-uplink.exe" ;;
	*) BIN="target/$TARGET/release/esurfing-uplink" ;;
	esac
else
	echo "  -> cargo build --release"
	cargo build --release
	case "$(uname -s)" in
	MINGW* | MSYS* | CYGWIN*) BIN="target/release/esurfing-uplink.exe" ;;
	*) BIN="target/release/esurfing-uplink" ;;
	esac
fi

if [ ! -f "$BIN" ]; then
	echo "build.sh: cargo reported success but $BIN is missing" >&2
	exit 1
fi
SIZE=$(wc -c <"$BIN" | tr -d ' ')
echo "  -> $BIN ($SIZE bytes, sha256 $(sha256 "$BIN"))"
echo "  version: esurfing-uplink $VERSION ($STAMP)"
echo
echo "package it with: ./scripts/package.sh"