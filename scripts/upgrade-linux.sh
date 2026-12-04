#!/bin/sh
# esurfing-uplink 升级脚本（Linux）
#
#   sudo ./upgrade-linux.sh            用本目录里的二进制替换已安装的版本
#        ./upgrade-linux.sh --dry-run  只说明会做什么，不改动系统（无需 root）
#
# 账号配置 /etc/esurfing-uplink/config.json 不会被动；旧二进制留在
# /usr/local/bin/esurfing-uplink.old，想退回上一个版本时直接换回来即可。
set -eu

DRY=0
for arg in "$@"; do
	case "$arg" in
		--dry-run) DRY=1 ;;
		-h|--help) sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
		*) echo "未知参数: $arg（可用 --dry-run）" >&2; exit 2 ;;
	esac
done

BIN_SRC="$(dirname "$0")/esurfing-uplink-linux-amd64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink-linux-arm64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink"
[ -f "$BIN_SRC" ] || { echo "找不到 esurfing-uplink 二进制" >&2; exit 1; }

BIN=/usr/local/bin/esurfing-uplink
OLD="$BIN.old"
CFG=/etc/esurfing-uplink/config.json
UNIT=/etc/systemd/system/esurfing-uplink.service

say() { printf '%s\n' "$*"; }
run() { if [ "$DRY" -eq 1 ]; then say "  would run: $*"; else "$@"; fi; }

if [ "$DRY" -eq 0 ] && [ "$(id -u)" -ne 0 ]; then
	echo "请用 root（sudo）运行本脚本；只想看会做什么请加 --dry-run" >&2
	exit 1
fi

if [ "$DRY" -eq 0 ] && [ ! -x "$BIN" ]; then
	echo "没有已安装的 $BIN；首次安装请用 install-linux.sh" >&2
	exit 1
fi

have_unit=0
[ -f "$UNIT" ] && have_unit=1

say "升级 esurfing-uplink"
say "  新二进制 : $BIN_SRC ($(du -h "$BIN_SRC" | cut -f1), version $( (cd "$(dirname "$0")" && ./"$(basename "$BIN_SRC")" version 2>/dev/null) || echo unknown ))"
say "  安装位置 : $BIN（旧版本备份到 $OLD）"
say "  配置     : $CFG（保持不动）"
if [ "$have_unit" -eq 1 ]; then
	say "  服务     : esurfing-uplink.service（停止 → 换二进制 → 启动）"
else
	say "  服务     : 未安装 systemd 单元，只替换二进制"
fi
say

# 1) 先让服务停下来：systemd 的 SIGTERM 会让 daemon 结束门户会话，这一步不能跳。
if [ "$have_unit" -eq 1 ] && command -v systemctl >/dev/null 2>&1; then
	run systemctl stop esurfing-uplink.service || say "warn: systemctl stop 失败，继续"
elif [ "$have_unit" -eq 0 ]; then
	say "service: 没有 systemd 单元，跳过停止步骤"
fi

# 兜底：手工起过的进程，等它自己退出（它在发 term），最多 20 秒。
if pgrep -x esurfing-uplink >/dev/null 2>&1; then
	say "等待仍在运行的 esurfing-uplink 退出"
	if [ "$DRY" -eq 0 ]; then
		pkill -x esurfing-uplink || true
		i=0
		while pgrep -x esurfing-uplink >/dev/null 2>&1 && [ "$i" -lt 20 ]; do
			sleep 1
			i=$((i + 1))
		done
		pgrep -x esurfing-uplink >/dev/null 2>&1 && { say "warn: 仍未退出，强制结束"; pkill -9 -x esurfing-uplink || true; }
	fi
fi

# 2) 备份并替换二进制。
if [ "$DRY" -eq 0 ]; then
	cp -p "$BIN" "$OLD" 2>/dev/null || true
	chmod 0755 "$OLD" 2>/dev/null || true
fi
run install -m 0755 "$BIN_SRC" "$BIN"

# 3) 单元文件跟着当前版本重写，避免旧的启动参数残留。
if [ "$have_unit" -eq 1 ] || [ "$DRY" -eq 0 ]; then
	if [ "$DRY" -eq 1 ]; then
		say "  would rewrite: $UNIT"
	else
		cat > "$UNIT" <<UNITFILE
[Unit]
Description=Campus network automatic login (esurfing-uplink)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=$BIN -config $CFG daemon
Restart=always
RestartSec=10
User=root

[Install]
WantedBy=multi-user.target
UNITFILE
		say "rewrote $UNIT"
	fi
fi

if command -v systemctl >/dev/null 2>&1; then
	run systemctl daemon-reload || true
	if [ "$have_unit" -eq 1 ]; then
		run systemctl start esurfing-uplink.service || say "warn: systemctl start 失败，请检查 journalctl -u esurfing-uplink"
	fi
fi

if [ "$DRY" -eq 0 ]; then
	say ""
	say "已升级到：$("$BIN" version 2>/dev/null || echo '未知版本')"
	say "查看状态：systemctl status esurfing-uplink    日志：journalctl -u esurfing-uplink -f"
	say "回退方法：systemctl stop esurfing-uplink && mv $OLD $BIN && systemctl start esurfing-uplink"
fi
