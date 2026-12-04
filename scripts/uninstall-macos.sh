#!/bin/sh
# esurfing-uplink 卸载脚本（macOS）
#   sudo ./uninstall-macos.sh            停止并删除 launchd 任务与程序，保留配置
#   sudo ./uninstall-macos.sh --purge    连 /usr/local/etc/esurfing-uplink 一起删
#        ./uninstall-macos.sh --dry-run  只列出会删什么（无需 root）
#   sudo ./uninstall-macos.sh --yes      不再询问确认
set -eu

DRY=0
PURGE=0
ASSUME_YES=0
for arg in "$@"; do
	case "$arg" in
		--dry-run) DRY=1 ;;
		--purge)   PURGE=1 ;;
		--yes|-y)  ASSUME_YES=1 ;;
		-h|--help) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
		*) echo "未知参数: $arg（可用 --dry-run / --purge / --yes）" >&2; exit 2 ;;
	esac
done

BIN=/usr/local/bin/esurfing-uplink
OLD=$BIN.old
CFG_DIR=/usr/local/etc/esurfing-uplink
LABEL=io.esurfinguplink.daemon
PLIST=/Library/LaunchDaemons/$LABEL.plist

say() { printf '%s\n' "$*"; }
run() { if [ "$DRY" -eq 1 ]; then say "  would run: $*"; else "$@"; fi; }

if [ "$DRY" -eq 1 ]; then
	say "dry run — 不会做任何改动"
	[ -f "$PLIST" ] && say "launchd job  : $PLIST" || say "launchd job  : not installed"
	[ -x "$BIN" ] && say "binary       : $BIN ($(du -h "$BIN" | cut -f1))" || say "binary       : not installed"
	if [ -d "$CFG_DIR" ]; then
		say "config       : $CFG_DIR ($(du -sh "$CFG_DIR" | cut -f1)), purge: $([ "$PURGE" -eq 1 ] && echo yes || echo no)"
	else
		say "config       : absent"
	fi
	exit 0
fi

if [ "$(id -u)" -ne 0 ]; then
	echo "请用 root（sudo）运行本脚本；只看会删什么请加 --dry-run" >&2
	exit 1
fi

if [ "$ASSUME_YES" -eq 0 ]; then
	say "即将卸载 esurfing-uplink：停止并移除 launchd 任务、删除 $BIN。"
	if [ "$PURGE" -eq 1 ]; then say "同时会删除 $CFG_DIR（含已保存的账号与密码）。"
	else say "$CFG_DIR 会保留（含已保存的账号），重装后不用再输入；要一并删除请加 --purge。"; fi
	printf '继续？[y/N] '
	read -r ans || ans=""
	case "$ans" in y|Y|yes|YES) ;; *) say "已取消"; exit 1 ;; esac
fi

if [ -f "$PLIST" ]; then
	run launchctl bootout system "$PLIST" || say "warn: launchctl bootout 失败，继续"
	run rm -f "$PLIST"
	say "removed $PLIST"
fi

if pgrep -x esurfing-uplink >/dev/null 2>&1; then
	say "等待仍在运行的 esurfing-uplink 退出"
	pkill -x esurfing-uplink || true
	i=0
	while pgrep -x esurfing-uplink >/dev/null 2>&1 && [ "$i" -lt 20 ]; do sleep 1; i=$((i + 1)); done
	pgrep -x esurfing-uplink >/dev/null 2>&1 && pkill -9 -x esurfing-uplink || true
fi

[ -f "$OLD" ] && { run rm -f "$OLD"; say "removed $OLD"; }
if [ -x "$BIN" ] || [ -f "$BIN" ]; then run rm -f "$BIN"; say "removed $BIN"; fi

if [ "$PURGE" -eq 1 ] && [ -d "$CFG_DIR" ]; then
	run rm -rf "$CFG_DIR"
	say "removed $CFG_DIR (账号配置已删除)"
elif [ -d "$CFG_DIR" ]; then
	say "kept $CFG_DIR (账号配置保留；要删请加 --purge)"
fi

say ""
say "卸载完成。"
