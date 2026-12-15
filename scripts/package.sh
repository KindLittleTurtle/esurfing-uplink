#!/bin/sh
# package.sh - assemble the release archives for every published target.
#
#   ./scripts/package.sh                 # build every target, then package
#
# Archives land next to the repository, in ../esurfing-uplink-<version>/, together with
# SHA256SUMS.txt - the same layout the Go packaging used.
#
# The host builds its own platform with cargo. The other nine are cross-linked
# with zig: `cargo-zigbuild` turns `cargo build --target` into a zig call that
# ships its own libc for every target, so no cross compiler or SDK is needed.
#
#   cargo install cargo-zigbuild --locked
#   (zig 0.17 or newer on PATH, or set ESURFING_UPLINK_ZIG to the zig executable)
#
# A platform whose toolchain is missing is reported as skipped instead of
# failing the run, so a partial host still produces the archives it can.
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^pub const VERSION: &str = "\(.*\)";$/\1/p' crates/esurfing-uplink/src/cli.rs)
if [ -z "$VERSION" ]; then
	echo "package.sh: cannot read VERSION from crates/esurfing-uplink/src/cli.rs" >&2
	exit 1
fi

ROOT=$(cd .. && pwd)
OUT="$ROOT/esurfing-uplink-$VERSION"
WORK="$PWD/target/package"
rm -rf "$WORK"
mkdir -p "$WORK" "$OUT"

# One stamp for every binary in this release; `esurfing-uplink version` shows it.
STAMP=$(date -u +%Y-%m-%dT%H:%M:%SZ)
ESURFING_UPLINK_BUILD_STAMP="$STAMP"
export ESURFING_UPLINK_BUILD_STAMP

# A native Windows path, for tools that are not MSYS aware. TEMP and the zig
# caches are read by cc-rs and zig itself, which only understand the Windows
# form; an MSYS path there is silently mangled into C:\d\dsh\...
winpath() {
	if command -v cygpath >/dev/null 2>&1; then
		cygpath -w "$1"
	else
		printf '%s' "$1"
	fi
}

# Cross builds need a scratch area this user can write. TEMP is inherited from
# the service that started the shell and may point somewhere read-only, which
# makes cc-rs and zig fail with "Access is denied".
TMP=$(winpath "$WORK/tmp")
TEMP=$TMP
export TMP TEMP
mkdir -p "$TMP"

# zig keeps per-user caches under %LOCALAPPDATA%; point both at the work area so
# a cross build never depends on the profile directory being writable.
ZIG_GLOBAL_CACHE_DIR=$(winpath "$WORK/zig-global")
ZIG_LOCAL_CACHE_DIR=$(winpath "$WORK/zig-local")
export ZIG_GLOBAL_CACHE_DIR ZIG_LOCAL_CACHE_DIR

# Rust's standard library links CoreFoundation on macOS. Only the framework's
# link-time identity is needed: the binary is bound to the framework macOS
# itself provides, so a stub with the seven symbols std uses is enough.
MACOS_STUB="$PWD/scripts/macos-framework-stub/System/Library/Frameworks"
if command -v cygpath >/dev/null 2>&1; then
	MACOS_STUB_ARG=$(cygpath -w "$MACOS_STUB")
else
	MACOS_STUB_ARG=$MACOS_STUB
fi

if [ -n "${ESURFING_UPLINK_ZIG:-}" ]; then
	PATH="$(dirname "$ESURFING_UPLINK_ZIG"):$PATH"
	export PATH
fi

have_zig=no
if command -v cargo-zigbuild >/dev/null 2>&1 && command -v zig >/dev/null 2>&1; then
	have_zig=yes
fi

# UPX halves the binary on disk but it unpacks itself into memory at startup:
# measured on Windows amd64 idle, 2 093 056 -> 1 010 176 bytes on disk while
# resident memory grew from 8.2 to 9.6 MB and private commit from 1.7 to 3.7 MB.
# That is the wrong trade for a daemon that runs all day, so packing only
# happens when ESURFING_UPLINK_UPX names a upx binary to use. (The variable is not
# called UPX: upx reads UPX from the environment itself and rejects anything
# that is not one of its own switches.)
UPX_BIN=${ESURFING_UPLINK_UPX:-}
have_upx=no
if [ -n "$UPX_BIN" ] && [ -x "$UPX_BIN" ]; then
	have_upx=yes
fi

sha256() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | cut -d' ' -f1
	else
		shasum -a 256 "$1" | cut -d' ' -f1
	fi
}

zip_dir() {
	# This machine has no zip(1); Windows ships Compress-Archive, which only
	# understands Windows paths.
	if command -v zip >/dev/null 2>&1; then
		(cd "$1" && zip -q -r "$2" .)
	else
		if command -v cygpath >/dev/null 2>&1; then
			src=$(cygpath -w "$1")
			dst=$(cygpath -w "$2")
		else
			src=$1
			dst=$2
		fi
		pwsh -NoProfile -Command \
			"Compress-Archive -Path '$src/*' -DestinationPath '$dst' -Force" </dev/null
	fi
}

tar_dir() {
	# On Windows every file is 0666 to the archive tools: the MSYS chmod does not
	# reach the file system, so tar records modes that leave install.sh
	# unexecutable. Write the archive with Python there, where every member's
	# mode is set explicitly; on a Unix host plain tar is correct already.
	stage=$1
	archive=$2
	case "$(uname -s 2>/dev/null || echo unknown)" in
	MSYS* | MINGW* | CYGWIN*)
		python - "$stage" "$archive" <<'PY'
import os
import sys
import tarfile

stage, archive = sys.argv[1], sys.argv[2]
executable = ('.sh', '.py', '.pl', '.rc')

def mode_for(name, is_dir):
    if is_dir:
        return 0o755
    if name.endswith(executable):
        return 0o755
    return 0o644

with tarfile.open(archive, 'w:gz', format=tarfile.GNU_FORMAT) as tar:
    entries = []
    for root, dirs, files in os.walk(stage):
        dirs.sort()
        for name in sorted(dirs) + sorted(files):
            full = os.path.join(root, name)
            rel = os.path.relpath(full, stage).replace(os.sep, '/')
            entries.append((rel, full, os.path.isdir(full)))
    for rel, full, is_dir in entries:
        info = tar.gettarinfo(full, arcname=rel)
        info.mode = mode_for(rel, is_dir)
        info.uid = info.gid = 0
        info.uname = info.gname = 'root'
        if is_dir:
            tar.addfile(info)
        else:
            with open(full, 'rb') as handle:
                tar.addfile(info, handle)
PY
		;;
	*)
		(cd "$stage" && chmod 755 ./*.sh 2>/dev/null || true; tar -czf "$archive" .)
		;;
	esac
}

# Files every platform ships.
shared() {
	dest=$1
	cp README.md README.zh-CN.md CHANGELOG.md LICENSE config.sample.json "$dest/"
	cp -r docs "$dest/"
}

# build_target <triple> <how> <log>
#   how = native | zig | zig-unwind | zig-macos
build_target() {
	triple=$1
	how=$2
	logfile=$3

	# The target's standard library has to be unpacked before rustc can use it.
	if ! rustup target list --installed 2>/dev/null | grep -qx "$triple"; then
		rustup target add "$triple" >"$logfile" 2>&1 || return 1
	fi

	case "$how" in
	native)
		cargo build --locked --release --target "$triple" >"$logfile" 2>&1
		;;
	zig)
		cargo zigbuild --locked --release --target "$triple" >"$logfile" 2>&1
		;;
	zig-unwind)
		RUSTFLAGS="-C link-arg=-lunwind" \
			cargo zigbuild --locked --release --target "$triple" >"$logfile" 2>&1
		;;
	zig-macos)
		RUSTFLAGS="-C link-arg=-F$MACOS_STUB_ARG" \
			cargo zigbuild --locked --release --target "$triple" >"$logfile" 2>&1
		;;
	esac
}

# UPX shrinks the shipped executable, at the cost of unpacking it into memory at
# startup and of antivirus engines that dislike packed binaries. macOS is left
# alone: the system checks the code signature of the executable it launches, and
# an unsigned packed arm64 binary no longer verifies.
pack_executable() {
	os=$1
	arch=$2
	stage=$3
	exe=$4
	before=$(wc -c <"$stage/$exe" | tr -d ' ')
	if [ "$os" = darwin ]; then
		echo "  not packed: macos verifies the signature of the executable"
		return 0
	fi
	if [ "$have_upx" != yes ]; then
		echo "  plain binary: packing costs more memory than it saves on disk"
		return 0
	fi
	if "$UPX_BIN" --best -q "$(winpath "$stage/$exe")" >"$WORK/upx-$os-$arch.log" 2>&1; then
		after=$(wc -c <"$stage/$exe" | tr -d ' ')
		echo "  packed with upx: $before -> $after bytes"
	else
		echo "  kept the plain binary: upx declined (see target/package/upx-$os-$arch.log)"
	fi
	return 0
}

package_target() {
	triple=$1
	os=$2
	arch=$3
	format=$4
	how=$5
	name="esurfing-uplink-$VERSION-$os-$arch"
	echo "==> $name"

	case "$triple" in
	*windows*) exe="esurfing-uplink.exe" ;;
	*) exe="esurfing-uplink" ;;
	esac

	logfile="$WORK/build-$os-$arch.log"
	if [ "$how" != native ] && [ "$have_zig" != yes ]; then
		echo "  skipped: cargo-zigbuild and zig are needed for a cross build"
		return 0
	fi
	if ! build_target "$triple" "$how" "$logfile"; then
		# One line of the reason, then move on to the next platform.
		reason=$(grep -m1 -E "^error" "$logfile" | cut -c1-100 || true)
		echo "  skipped: ${reason:-build failed (see target/package/build-$os-$arch.log)}"
		return 0
	fi

	stage="$WORK/$name"
	rm -rf "$stage"
	mkdir -p "$stage"
	cp "target/$triple/release/$exe" "$stage/"
	pack_executable "$os" "$arch" "$stage" "$exe"
	shared "$stage"

	case "$os" in
	windows)
		cp scripts/install.cmd scripts/upgrade.cmd scripts/uninstall.cmd "$stage/"
		cp scripts/esurfing-uplink-launch.vbs scripts/_shortcut.vbs scripts/_task-settings.vbs "$stage/"
		;;
	linux) cp scripts/install-linux.sh scripts/upgrade-linux.sh scripts/uninstall-linux.sh "$stage/" ;;
	darwin)
		cp scripts/install-macos.sh scripts/upgrade-macos.sh scripts/uninstall-macos.sh "$stage/"
		cp scripts/esurfing-uplink.plist "$stage/"
		;;
	freebsd)
		cp scripts/install-freebsd.sh scripts/upgrade-freebsd.sh scripts/uninstall-freebsd.sh "$stage/"
		cp scripts/esurfing-uplink.rc "$stage/"
		;;
	esac

	archive="$OUT/$name.$format"
	rm -f "$archive"
	case "$format" in
	zip) zip_dir "$stage" "$archive" ;;
	*) tar_dir "$stage" "$archive" ;;
	esac

	sum=$(sha256 "$archive")
	size=$(wc -c <"$archive" | tr -d ' ')
	echo "  -> $name.$format ($size bytes)"
	echo "$sum  $name.$format" >>"$WORK/SHA256SUMS.txt"
	return 0
}

package_target x86_64-pc-windows-gnu windows amd64 zip native
package_target i686-pc-windows-gnu windows 386 zip zig
package_target aarch64-pc-windows-gnullvm windows arm64 zip zig-unwind
package_target x86_64-unknown-linux-gnu linux amd64 tar.gz zig
package_target aarch64-unknown-linux-gnu linux arm64 tar.gz zig
package_target armv7-unknown-linux-gnueabihf linux arm tar.gz zig
package_target i686-unknown-linux-gnu linux 386 tar.gz zig
package_target x86_64-apple-darwin darwin amd64 tar.gz zig-macos
package_target aarch64-apple-darwin darwin arm64 tar.gz zig-macos
package_target x86_64-unknown-freebsd freebsd amd64 tar.gz zig
package_target x86_64-unknown-linux-musl openwrt amd64 tar.gz zig

cp "$WORK/SHA256SUMS.txt" "$OUT/SHA256SUMS.txt"
echo
echo "version: esurfing-uplink $VERSION ($STAMP)"
echo "archives in: $OUT"
cat "$OUT/SHA256SUMS.txt"
