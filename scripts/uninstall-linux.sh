#!/bin/sh
# esurfing-uplink 卸载脚本（Linux）
#
#   sudo ./uninstall-linux.sh              停止并删除服务与程序，保留账号配置
#   sudo ./uninstall-linux.sh --purge      连 /etc/esurfing-uplink（含已保存的账号）一起删
#        ./uninstall-linux.sh --dry-run    只列出会删什么，不实际动手（无需 root）
#   sudo ./uninstall-linux.sh --yes        不再询问确认
#
# 本客户端退出时**不发送登出请求**，网关上的会话大约三分钟后自然过期，
# 所以卸载完成后网络还能再用几分钟，这是正常的，不是没卸干净。
set -eu

DRY=0
PURGE=0
ASSUME_YES=0

for arg in "$@"; do
	case "$arg" in
		--dry-run) DRY=1 ;;
		--purge)   PURGE=1 ;;
		--yes|-y)  ASSUME_YES=1 ;;
		-h|--help) sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
		*) echo "未知参数: $arg（可用 --dry-run / --purge / --yes）" >&2; exit 2 ;;
	esac
done

BIN=/usr/local/bin/esurfing-uplink
CFG_DIR=/etc/esurfing-uplink
UNITS="/etc/systemd/system/esurfing-uplink.service /lib/systemd/system/esurfing-uplink.service"
LOCK="${TMPDIR:-/tmp}/esurfing-uplink-daemon.lock"

say() { printf '%s\n' "$*"; }
run() { if [ "$DRY" -eq 1 ]; then say "  would run: $*"; else "$@"; fi; }

have_unit() {
	for u in $UNITS; do [ -f "$u" ] && return 0; done
	return 1
}

# ---- 预演：先把将要发生的事说清楚 -----------------------------------------
if [ "$DRY" -eq 1 ]; then
	say "dry run — 不会做任何改动"
	if command -v systemctl >/dev/null 2>&1 && have_unit; then
		say "service            : esurfing-uplink.service ($(systemctl is-active esurfing-uplink.service 2>/dev/null || echo unknown))"
	else
		say "service            : not installed"
	fi
	for u in $UNITS; do
		[ -f "$u" ] && say "unit file to remove : $u"
	done
	[ -x "$BIN" ] && say "binary to remove   : $BIN ($(du -h "$BIN" | cut -f1))" || say "binary             : not installed"
	if [ -d "$CFG_DIR" ]; then
		say "config directory   : $CFG_DIR ($(du -sh "$CFG_DIR" | cut -f1)), purge: $([ "$PURGE" -eq 1 ] && echo yes || echo no)"
	else
		say "config directory   : absent"
	fi
	say "running processes  : $(pgrep -c -x esurfing-uplink 2>/dev/null || echo 0)"
	[ -f "$LOCK" ] && say "leftover lock file : $LOCK"
	exit 0
fi

if [ "$(id -u)" -ne 0 ]; then
	echo "请用 root（sudo）运行本脚本；只想看会删什么请加 --dry-run" >&2
	exit 1
fi

if [ "$ASSUME_YES" -eq 0 ]; then
	say "即将卸载 esurfing-uplink：停止并禁用服务、删除 $BIN、删除 systemd 单元。"
	if [ "$PURGE" -eq 1 ]; then
		say "同时会删除 $CFG_DIR（含已保存的账号与密码）。"
	else
		say "$CFG_DIR 会保留（含已保存的账号），重装后不用再输入；要一并删除请加 --purge。"
	fi
	printf '继续？[y/N] '
	read -r ans || ans=""
	case "$ans" in y|Y|yes|YES) ;; *) say "已取消"; exit 1 ;; esac
fi

# ---- 停止服务 --------------------------------------------------------------
if command -v systemctl >/dev/null 2>&1 && have_unit; then
	run systemctl disable --now esurfing-uplink.service || say "warn: systemctl disable 失败，继续"
else
	say "service: 没有安装 systemd 单元，跳过"
fi

# 兜底：服务没跑但有人手工起过 daemon
if pgrep -x esurfing-uplink >/dev/null 2>&1; then
	say "stopping leftover esurfing-uplink processes"
	pkill -x esurfing-uplink || true
	# Give the daemon time to end its portal sessions: it answers a signal
	# before the terms are done, and a SIGKILL in the middle of one leaves the
	# terminal bound to the gateway for about three minutes.
	i=0
	while pgrep -x esurfing-uplink >/dev/null 2>&1 && [ "$i" -lt 20 ]; do
		sleep 1
		i=$((i + 1))
	done
	pgrep -x esurfing-uplink >/dev/null 2>&1 && { pkill -9 -x esurfing-uplink || true; }
fi

# ---- 删除文件 --------------------------------------------------------------
for u in $UNITS; do
	if [ -f "$u" ]; then
		run rm -f "$u"
		say "removed $u"
	fi
done
command -v systemctl >/dev/null 2>&1 && systemctl daemon-reload || true

if [ -x "$BIN" ] || [ -f "$BIN" ]; then
	run rm -f "$BIN"
	say "removed $BIN"
fi

[ -f "$LOCK" ] && { run rm -f "$LOCK"; say "removed $LOCK"; }

if [ "$PURGE" -eq 1 ]; then
	if [ -d "$CFG_DIR" ]; then
		run rm -rf "$CFG_DIR"
		say "removed $CFG_DIR (账号配置已删除)"
	fi
elif [ -d "$CFG_DIR" ]; then
	say "kept $CFG_DIR (账号配置保留；要删请加 --purge)"
fi

say ""
say "卸载完成。"
say "提示：本客户端不发登出，网关会话约三分钟后过期，这段时间网络仍可用。"
say "官方客户端若还装着，可用它的方式重新登录；建议顺便确认一遍：ps -ef | grep -c '[c]ampusnet'"
