#!/bin/sh
# esurfing-uplink 安装脚本（macOS）
#   sudo ./install-macos.sh
# 装到 /usr/local/bin，配置在 /usr/local/etc/esurfing-uplink，日志在
# /usr/local/var/log，由 launchd 以 supervise 方式常驻（掉线自动重启）。
# 账号要用 `esurfing-uplink instance add` 添加：一个实例 = 一块网卡 + 登录它的账号。
set -eu

BIN_SRC="$(dirname "$0")/esurfing-uplink-darwin-amd64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink-darwin-arm64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink"
[ -f "$BIN_SRC" ] || { echo "找不到 esurfing-uplink 二进制" >&2; exit 1; }

if [ "$(id -u)" -ne 0 ]; then
	echo "请用 root（sudo）运行本脚本" >&2
	exit 1
fi

BIN=/usr/local/bin/esurfing-uplink
CFG_DIR=/usr/local/etc/esurfing-uplink
CFG=$CFG_DIR/config.json
LABEL=io.esurfinguplink.daemon
PLIST=/Library/LaunchDaemons/$LABEL.plist
LOG=/usr/local/var/log/esurfing-uplink.log

install -d -m 0755 /usr/local/bin
install -m 0755 "$BIN_SRC" "$BIN"
install -d -m 0700 "$CFG_DIR"
install -d -m 0755 "$(dirname "$LOG")"

if [ ! -f "$CFG" ]; then
	"$BIN" -config "$CFG" init >/dev/null
fi

cat > "$PLIST" <<PLISTFILE
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key><string>$LABEL</string>
	<key>ProgramArguments</key>
	<array>
		<string>$BIN</string>
		<string>-config</string>
		<string>$CFG</string>
		<string>supervise</string>
	</array>
	<key>RunAtLoad</key><true/>
	<key>KeepAlive</key><true/>
	<key>StandardOutPath</key><string>$LOG</string>
	<key>StandardErrorPath</key><string>$LOG</string>
</dict>
</plist>
PLISTFILE
chmod 0644 "$PLIST"
chown root:wheel "$PLIST" 2>/dev/null || true

launchctl bootout system "$PLIST" >/dev/null 2>&1 || true
launchctl bootstrap system "$PLIST" || echo "warn: launchctl bootstrap 失败，请手动加载 $PLIST" >&2
launchctl enable "system/$LABEL" >/dev/null 2>&1 || true

echo "已安装并启动 $LABEL"
echo "状态: sudo launchctl print system/$LABEL | head -20    日志: tail -f $LOG"
echo "诊断: sudo $BIN -config $CFG doctor"
echo
echo "下一步：给一块网卡加上登录账号（实例）。"
echo "  查看网卡名: $BIN -config $CFG iface"
echo "  添加实例:   sudo $BIN -config $CFG instance add \\"
echo "                --name \"WAN 1\" --iface <网卡名> --account <宽带账号> --password-stdin"
echo "  一块网卡只能属于一个实例，一个账号也只能出现在一个实例里。"
