#!/bin/sh
# esurfing-uplink 安装脚本（FreeBSD）
#   sudo ./install-freebsd.sh
# 装到 /usr/local/bin，配置在 /usr/local/etc/esurfing-uplink，rc 脚本放在
# /usr/local/etc/rc.d，日志 /var/log/esurfing-uplink.log，由 daemon(8) 常驻。
# 账号用 `esurfing-uplink instance add` 添加：一个实例 = 一块网卡 + 登录它的账号。
set -eu

BIN_SRC="$(dirname "$0")/esurfing-uplink-freebsd-amd64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink"
[ -f "$BIN_SRC" ] || { echo "找不到 esurfing-uplink 二进制" >&2; exit 1; }
RC_SRC="$(dirname "$0")/esurfing-uplink.rc"

if [ "$(id -u)" -ne 0 ]; then
	echo "请用 root（sudo）运行本脚本" >&2
	exit 1
fi
[ -f "$RC_SRC" ] || { echo "找不到 esurfing-uplink.rc" >&2; exit 1; }

BIN=/usr/local/bin/esurfing-uplink
CFG_DIR=/usr/local/etc/esurfing-uplink
CFG=$CFG_DIR/config.json
RC=/usr/local/etc/rc.d/esurfing-uplink

install -d -m 0755 /usr/local/bin /usr/local/etc/rc.d
install -m 0755 "$BIN_SRC" "$BIN"
install -d -m 0700 "$CFG_DIR"
if [ ! -f "$CFG" ]; then
	"$BIN" -config "$CFG" init >/dev/null
fi

install -m 0755 "$RC_SRC" "$RC"

sysrc esurfing-uplink_enable=YES >/dev/null
service esurfing-uplink stop >/dev/null 2>&1 || true
service esurfing-uplink start || echo "warn: service start 失败，请检查 /var/log/esurfing-uplink.log" >&2

echo "已安装并启动 esurfing-uplink"
echo "状态: service esurfing-uplink status    日志: tail -f /var/log/esurfing-uplink.log"
echo "诊断: sudo $BIN -config $CFG doctor"
echo
echo "下一步：给一块网卡加上登录账号（实例）。"
echo "  查看网卡名: $BIN -config $CFG iface"
echo "  添加实例:   sudo $BIN -config $CFG instance add \\"
echo "                --name \"WAN 1\" --iface <网卡名> --account <宽带账号> --password-stdin"
echo "  一块网卡只能属于一个实例，一个账号也只能出现在一个实例里。"
