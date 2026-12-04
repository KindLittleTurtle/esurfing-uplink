#!/bin/sh
# esurfing-uplink 升级脚本（macOS）
#   sudo ./upgrade-macos.sh            用本目录里的二进制替换已安装的版本
#        ./upgrade-macos.sh --dry-run  只说明会做什么（无需 root）
# 配置目录不动；旧二进制备份为 /usr/local/bin/esurfing-uplink.old。
set -eu

DRY=0
for arg in "$@"; do
	case "$arg" in
		--dry-run) DRY=1 ;;
		-h|--help) sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
		*) echo "未知参数: $arg（可用 --dry-run）" >&2; exit 2 ;;
	esac
done

BIN_SRC="$(dirname "$0")/esurfing-uplink-darwin-amd64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink-darwin-arm64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink"
[ -f "$BIN_SRC" ] || { echo "找不到 esurfing-uplink 二进制" >&2; exit 1; }

BIN=/usr/local/bin/esurfing-uplink
OLD=$BIN.old
CFG=/usr/local/etc/esurfing-uplink/config.json
LABEL=io.esurfinguplink.daemon
PLIST=/Library/LaunchDaemons/$LABEL.plist

say() { printf '%s\n' "$*"; }
run() { if [ "$DRY" -eq 1 ]; then say "  would run: $*"; else "$@"; fi; }

if [ "$DRY" -eq 0 ] && [ "$(id -u)" -ne 0 ]; then
	echo "请用 root（sudo）运行本脚本；只看计划请加 --dry-run" >&2
	exit 1
fi
if [ "$DRY" -eq 0 ] && [ ! -x "$BIN" ]; then
	echo "没有已安装的 $BIN；首次安装请用 install-macos.sh" >&2
	exit 1
fi

say "升级 esurfing-uplink"
say "  新二进制 : $BIN_SRC"
say "  安装位置 : $BIN（旧版本备份到 $OLD）"
say "  配置     : $CFG（保持不动）"
say

# launchd 发的 SIGTERM 交给 supervise，它会先让 daemon 结束门户会话再退出。
if [ -f "$PLIST" ]; then
	run launchctl bootout system "$PLIST" || say "warn: launchctl bootout 失败，继续"
fi
# 兜底：手工起的进程，等它自己退出（它在发 term），最多 20 秒。
if [ "$DRY" -eq 0 ] && pgrep -x esurfing-uplink >/dev/null 2>&1; then
	say "等待仍在运行的 esurfing-uplink 退出"
	pkill -x esurfing-uplink || true
	i=0
	while pgrep -x esurfing-uplink >/dev/null 2>&1 && [ "$i" -lt 20 ]; do sleep 1; i=$((i + 1)); done
	pgrep -x esurfing-uplink >/dev/null 2>&1 && pkill -9 -x esurfing-uplink || true
fi

if [ "$DRY" -eq 0 ]; then
	cp -p "$BIN" "$OLD" 2>/dev/null || true
	chmod 0755 "$OLD" 2>/dev/null || true
fi
run install -m 0755 "$BIN_SRC" "$BIN"

if [ -f "$PLIST" ]; then
	run launchctl bootstrap system "$PLIST" || say "warn: launchctl bootstrap 失败"
fi

if [ "$DRY" -eq 0 ]; then
	say ""
	say "已升级到：$("$BIN" version 2>/dev/null || echo '未知版本')"
	say "回退方法：sudo launchctl bootout system $PLIST && sudo mv $OLD $BIN && sudo launchctl bootstrap system $PLIST"
fi
