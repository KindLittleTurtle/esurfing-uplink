#!/bin/sh
# esurfing-uplink 安装脚本（Linux）
#   sudo ./install-linux.sh
# 只安装二进制与 systemd 服务；账号要用 `esurfing-uplink instance add` 添加，因为
# 一个实例才是「一块网卡 + 登录它的账号」的组合，没有单账号的旧写法。
set -eu

BIN_SRC="$(dirname "$0")/esurfing-uplink-linux-amd64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink-linux-arm64"
[ -f "$BIN_SRC" ] || BIN_SRC="$(dirname "$0")/esurfing-uplink"
[ -f "$BIN_SRC" ] || { echo "找不到 esurfing-uplink 二进制" >&2; exit 1; }

if [ "$(id -u)" -ne 0 ]; then
  echo "请用 root（sudo）运行本脚本" >&2
  exit 1
fi

install -D -m 0755 "$BIN_SRC" /usr/local/bin/esurfing-uplink
mkdir -p /etc/esurfing-uplink
CFG=/etc/esurfing-uplink/config.json

if [ ! -f "$CFG" ]; then
  /usr/local/bin/esurfing-uplink -config "$CFG" init >/dev/null
fi

cat > /etc/systemd/system/esurfing-uplink.service <<UNIT
[Unit]
Description=Campus network automatic login (esurfing-uplink)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=/usr/local/bin/esurfing-uplink -config $CFG daemon
Restart=always
RestartSec=10
User=root

[Install]
WantedBy=multi-user.target
UNIT

systemctl daemon-reload
systemctl enable --now esurfing-uplink.service
echo "已安装并启动 esurfing-uplink.service"
echo "状态: systemctl status esurfing-uplink    日志: journalctl -u esurfing-uplink -f"
echo "诊断: sudo /usr/local/bin/esurfing-uplink -config $CFG doctor"
echo "提示: /usr/local/bin 已在 PATH 中，可直接运行 esurfing-uplink"
echo
echo "下一步：给一块网卡加上登录账号（实例）。"
echo "  查看网卡名: ip -br link    或    esurfing-uplink -config $CFG iface"
echo "  添加实例:   sudo esurfing-uplink -config $CFG instance add \\"
echo "                --name \"WAN 1\" --iface <网卡名> --account <宽带账号> --password-stdin"
echo "  一块网卡只能属于一个实例，一个账号也只能出现在一个实例里。"