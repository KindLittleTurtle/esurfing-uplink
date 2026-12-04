#!/bin/sh
# esurfing-uplink 升级脚本（FreeBSD）
#   sudo ./upgrade-freebsd.sh            用本目录里的二进制替换已安装的版本
#        ./upgrade-freebsd.sh --dry-run  只说明会做什么（无需 root）
# 配置不动；旧二进制备份为 /usr/local/bin/esurfing-uplink.old。
set -eu

DRY=0
for arg in "$@"; do
	case "$arg" in
		--dry-run) DRY=1 ;;
		-h|--help) sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
		*) echo "未知参数: $arg（可用 --dry-run）" >&2; exit 2 ;;
	esac
done

BIN_SRC="$(dirname "$0")/esurfing-uplink-freebsd-amd64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink"
[ -f "$BIN_SRC" ] || { echo "找不到 esurfing-uplink 二进制" >&2; exit 1; }
RC_SRC="$(dirname "$0")/esurfing-uplink.rc"

BIN=/usr/local/bin/esurfing-uplink
OLD=$BIN.old
CFG=/usr/local/etc/esurfing-uplink/config.json
RC=/usr/local/etc/rc.d/esurfing-uplink

say() { printf '%s\n' "$*"; }
run() { if [ "$DRY" -eq 1 ]; then say "  would run: $*"; else "$@"; fi; }

if [ "$DRY" -eq 0 ] && [ "$(id -u)" -ne 0 ]; then
	echo "请用 root（sudo）运行本脚本；只看计划请加 --dry-run" >&2
	exit 1
fi
if [ "$DRY" -eq 0 ] && [ ! -x "$BIN" ]; then
	echo "没有已安装的 $BIN；首次安装请用 install-freebsd.sh" >&2
	exit 1
fi

say "升级 esurfing-uplink"
say "  新二进制 : $BIN_SRC"
say "  安装位置 : $BIN（旧版本备份到 $OLD）"
say "  配置     : $CFG（保持不动）"
say

# rc 的 stop_cmd 会先调用 `esurfing-uplink stop`，让 daemon 结束门户会话。
if [ -f "$RC" ]; then
	run service esurfing-uplink stop || say "warn: service stop 失败，继续"
fi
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

if [ -f "$RC_SRC" ]; then run install -m 0755 "$RC_SRC" "$RC"; fi
if [ -f "$RC" ]; then
	run service esurfing-uplink start || say "warn: service start 失败"
fi

if [ "$DRY" -eq 0 ]; then
	say ""
	say "已升级到：$("$BIN" version 2>/dev/null || echo '未知版本')"
	say "回退方法：sudo service esurfing-uplink stop && sudo mv $OLD $BIN && sudo service esurfing-uplink start"
fi
