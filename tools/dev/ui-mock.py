#!/usr/bin/env python3
"""ui-mock.py —— esurfing-uplink 多实例面板的假后端（Python 标准库，无第三方依赖）

用途：在没有 Go 侧的情况下联调 web/index.html + app.css + app.js。

用法：
    python tools/dev/ui-mock.py                  # 127.0.0.1:8899，用户名 admin / 密码 esurfing-uplink
    python tools/dev/ui-mock.py --port 9000
    python tools/dev/ui-mock.py --fail           # /api/state 一律 500，验证面板降级
    python tools/dev/ui-mock.py --no-password    # 模拟从没设过密码，走「首次设置」流程
    python tools/dev/ui-mock.py --root web       # 静态文件目录（默认仓库里的 web/）

端点（与 docs/API-2.2.0.md 一致）：
    GET  /                          → index.html（静态资源不需要会话）
    GET  /app.css, /app.js          → 静态文件
    GET  /api/session               → {authenticated, needs_setup, user, localhost}
    POST /api/session               → 登录，下发 esurfing_uplink_panel cookie
    POST /api/session/logout        → 退出并清 cookie
    POST /api/setup                 → 首次设置密码（仅回环可用，成功即下发会话）
    GET  /api/state                 → 全量视图（速率小幅波动，hist_* 各 60 点）
    GET  /api/log?instance=<id>&n=  → text/plain
    POST /api/instance/add|update|remove|enable|login|logout

除静态资源与 /api/session、/api/setup 外，所有 /api/* 在未登录时回 401。
"""

import argparse
import json
import os
import random
import secrets
import threading
import time
from datetime import datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse, parse_qs

# ---------------------------------------------------------------- 假数据模型

INSTANCE_SEQ = [3]          # 已用到的序号，new id = wan<N>
LOCK = threading.RLock()
STARTED = time.monotonic()
LOGIN_COOLDOWN_SEC = 20.0   # 与 Go 侧 manualLoginCooldown 对齐

# ---------------------------------------------------------------- 会话（登录门）

PANEL_USER = "admin"
PANEL_PASSWORD = "esurfing-uplink"  # --no-password 时置空，模拟「还没设置过密码」
SESSIONS = {}               # token -> 过期时间（monotonic）
SESSION_TTL_SEC = 43200     # 与 Go 侧 cookie Max-Age 一致
FAILED_LOGINS = {}          # ip -> {"count": int, "until": monotonic}
MAX_FAILED_LOGINS = 5
LOCKOUT_SEC = 120
COOKIE_NAME = "esurfing_uplink_panel"

# /api/state 里返回的日志文件路径，只是给面板显示用，mock 不会真的写它
if os.name == "nt":
    LOG_FILE = os.path.join(os.environ.get("LOCALAPPDATA", r"C:\ProgramData"),
                            "esurfing-uplink", "esurfing-uplink.log")
else:
    LOG_FILE = "/var/log/esurfing-uplink.log"


def now_str():
    return datetime.now().strftime("%Y-%m-%d %H:%M:%S")


# 适配自测页（只在 mock 里）：把面板塞进不同宽度的 iframe，量 scrollWidth、
# 触控高度、字号，并逐条列出来。它不是交付物，只用来生成自测表。
# 预览页（只在 mock 里）：/preview.html?w=390&h=844 → 顶部起显示该宽度的面板，便于截图。
PREVIEW_PAGE = """<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><title>面板预览</title>
<style>html,body{margin:0;padding:0;background:#0b0e12}
iframe{display:block;border:0;margin:0 auto}</style></head><body>
<script>
var q = location.search;
var w = parseInt((q.match(/w=(\\d+)/) || [])[1] || "390", 10);
var h = parseInt((q.match(/h=(\\d+)/) || [])[1] || "844", 10);
var f = document.createElement("iframe");
f.width = w; f.height = h; f.src = "/";
document.body.appendChild(f);
</script></body></html>"""

FIT_PAGE = """<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><title>适配自测</title>
<style>
body{margin:0;padding:16px;background:#0b0e12;color:#dfe6ef;
     font:13px/1.6 ui-monospace,Consolas,monospace}
h1{font-size:15px;margin:0 0 4px}
p{margin:0 0 12px;color:#8b97a6}
pre{margin:0;padding:12px;background:#12161c;border:1px solid #26303c;
    border-radius:8px;white-space:pre-wrap;word-break:break-all}
iframe{position:absolute;left:-9999px;top:0;border:0}
</style></head><body>
<h1>面板适配自测</h1>
<p>每个尺寸各量一次「面板态」与「登录门态」；hscroll 必须是 no。</p>
<pre id="out">running...</pre>
<script>
var SIZES = [
  [360, 800, "phone-360"],
  [390, 844, "phone-390"],
  [414, 896, "phone-414"],
  [844, 390, "phone-land-844"],
  [768, 1024, "tablet-768"],
  [900, 700, "desk-900"],
  [1280, 800, "desk-1280"]
];
var out = document.getElementById("out");
var lines = [];

function sleep(ms) { return new Promise(function (r) { setTimeout(r, ms); }); }
function px(el, prop) {
  if (!el) return -1;
  return Math.round(parseFloat(getComputedStyle(el)[prop]) || 0);
}
function rect(el) {
  if (!el) return null;
  var r = el.getBoundingClientRect();
  if (r.height < 1) return null;
  return r;
}

function smallTargets(doc) {
  var nodes = doc.querySelectorAll("button, a, input, select, textarea");
  var small = 0, iconSmall = 0, worst = "";
  for (var i = 0; i < nodes.length; i++) {
    var el = nodes[i];
    if (el.classList.contains("skip-link")) continue;
    var r = el.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) continue;      // 隐藏的弹窗内容不计
    var tag = el.tagName.toLowerCase();
    var txt = (el.textContent || "").trim();
    var iconOnly = (tag === "button" || tag === "a") && !txt;
    if (r.height < 43.5 || (iconOnly && r.width < 43.5)) {
      small++;
      if (!worst) {
        worst = (el.id ? "#" + el.id : tag) + " " +
                Math.round(r.width) + "x" + Math.round(r.height);
      }
    }
  }
  return { small: small, worst: worst };
}

function measure(doc, win) {
  var de = doc.documentElement;
  var inner = win.innerWidth;
  var sc = de.scrollWidth;
  var prim = rect(doc.querySelector(".detail-actions .btn"));
  var more = rect(doc.querySelector(".detail-actions .icon-btn"));
  var row = rect(doc.querySelector(".inst-row"));
  var card = rect(doc.querySelector(".gate-card"));
  return {
    inner: inner,
    scroll: sc,
    hscroll: sc > inner + 1 ? "YES" : "no",
    over: sc - inner,
    primH: prim ? Math.round(prim.height) : -1,
    primIn: prim ? (prim.right <= inner + 1) : null,
    moreW: more ? Math.round(more.width) : -1,
    rowH: row ? Math.round(row.height) : -1,
    logoutH: px(doc.querySelector("#btn-logout"), "height"),
    newBtn: (function () {
      var b = doc.querySelector("#btn-new");
      return b ? Math.round(b.getBoundingClientRect().width) : -1;
    })(),
    bodyFS: px(doc.body, "fontSize"),
    inputFS: px(doc.querySelector(".input"), "fontSize"),
    gateW: card ? Math.round(card.width) : -1,
    gateSubmitH: px(doc.querySelector("#login-submit"), "height"),
    small: smallTargets(doc).small,
    worst: smallTargets(doc).worst
  };
}

async function run() {
  // 先在同一来源登录一次，让 iframe 里的面板处于「已登录」态
  try {
    await fetch("/api/session", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ user: "admin", password: "esurfing-uplink" })
    });
  } catch (e) {}
  for (var i = 0; i < SIZES.length; i++) {
    var w = SIZES[i][0], h = SIZES[i][1], label = SIZES[i][2];
    var f = document.createElement("iframe");
    f.width = w;
    f.height = Math.min(h, 900);
    document.body.appendChild(f);
    await new Promise(function (r) { f.onload = r; f.src = "/"; });
    await sleep(1200);
    var d = f.contentDocument, win = f.contentWindow;
    // 实例横条的右侧渐隐提示：应该只在「右边还有内容」时出现，滑到底就消失
    var strip = null;
    var list = d.querySelector(".inst-list");
    if (list) {
      var before = list.classList.contains("has-more");
      var cs = win.getComputedStyle(list);
      var mask = cs.maskImage || cs.webkitMaskImage || "none";
      var scrollable = list.scrollWidth - list.clientWidth;
      list.scrollLeft = list.scrollWidth;
      list.dispatchEvent(new win.Event("scroll"));
      await sleep(150);
      var after = list.classList.contains("has-more");
      list.scrollLeft = 0;
      list.dispatchEvent(new win.Event("scroll"));
      strip = { before: before, afterEnd: after, mask: mask === "none" ? "none" : "yes",
                scrollable: Math.round(scrollable) };
    }
    var mp = measure(d, win);
    if (strip) {
      mp.stripMore = strip.before;
      mp.stripAfterEnd = strip.afterEnd;
      mp.stripMask = strip.mask;
      mp.stripScroll = strip.scrollable;
    }
    lines.push(label + " panel " + JSON.stringify(mp));
    // 强制登录门态：光改 data-screen 不够，#gate 上还挂着 hidden（优先级更高）
    var gateEl = d.getElementById("gate");
    if (gateEl) gateEl.removeAttribute("hidden");
    var loginEl = d.getElementById("gate-login");
    if (loginEl) loginEl.removeAttribute("hidden");
    d.body.setAttribute("data-screen", "gate");
    await sleep(150);
    var g = measure(d, win);
    g.screen = "gate";
    lines.push(label + " gate  " + JSON.stringify(g));
    out.textContent = lines.join("\\n");
    f.remove();
  }
  out.textContent = lines.join("\\n") + "\\nDONE";
  // ?show=390 → 再挂一个「看得见」的 iframe，方便截图核验窄屏版式
  var SHOW = (location.search.match(/show=(\\d+)/) || [])[1];
  if (SHOW) {
    var v = document.createElement("iframe");
    v.width = SHOW;
    v.height = 780;
    v.style.position = "static";
    v.style.left = "auto";
    v.style.display = "block";
    v.src = "/";
    document.body.appendChild(v);
  }
  try {
    await fetch("/api/__fit", { method: "POST", body: lines.join("\\n") });
  } catch (e) {}
}
run();
</script></body></html>
"""


def make_hist(base, n=60, jitter=0.35):
    out = []
    for i in range(n):
        wave = 0.75 + 0.25 * random.random()
        if base <= 0:
            out.append(0)
        else:
            out.append(int(base * wave * (0.6 + 0.4 * random.random())))
    return out


def new_instance(iid, name, iface, account, enabled=True, online=True,
                 logged_in=True, campus=True, internet=True,
                 rx=0, tx=0, last_error=""):
    return {
        "id": iid,
        "name": name,
        "enabled": enabled,
        "account": account,             # 内部存明文，/api/state 再打码
        "iface": iface,
        "iface_mac": MACS.get(iface, ""),
        "campus": campus,
        "internet": internet if logged_in else False,
        "logged_in": logged_in,
        "online": online,
        "paused": not enabled,
        "last_ok": now_str() if logged_in else "",
        "last_error": last_error,
        "_rx": rx,
        "_tx": tx,
        "_rx_hist": make_hist(rx),
        "_tx_hist": make_hist(tx, jitter=0.5),
        "_last_sample": 0.0,
        "_last_login": 0.0,
    }


MACS = {
    "以太网 3": "c8:a3:62:50:d8:40",
    "以太网 4": "c8:a3:62:50:d8:41",
    "以太网 5": "3c:7c:3f:11:22:33",
    "WLAN": "d4:6a:6a:0e:9f:12",
    "USB 网卡": "00:e0:4c:68:01:9a",
}

ADAPTER_ORDER = ["以太网 3", "以太网 4", "以太网 5", "WLAN", "USB 网卡"]

ADAPTER_META = {
    "以太网 3": {"ipv4": "172.18.80.48", "campus": True, "reachable": True},
    "以太网 4": {"ipv4": "172.18.80.52", "campus": True, "reachable": True},
    "以太网 5": {"ipv4": "172.18.80.57", "campus": True, "reachable": True},
    "WLAN": {"ipv4": "192.168.1.7", "campus": False, "reachable": True},
    "USB 网卡": {"ipv4": "10.20.0.9", "campus": True, "reachable": False},
}

INSTANCES = [
    new_instance("wan1", "WAN 1", "以太网 3", "19000000001",
                 rx=1_240_000, tx=88_000),
    new_instance("wan2", "WAN 2", "以太网 5", "19000000002",
                 enabled=True, online=False, logged_in=True, internet=False,
                 rx=36_000, tx=4_200,
                 last_error="keepalive failed: portal returned 302 (session expired?)"),
    new_instance("wan3", "备用线路", "以太网 4", "19000000003",
                 enabled=False, online=False, logged_in=False, internet=False,
                 rx=0, tx=0),
]

LOGS = {}


def seed_logs():
    for inst in INSTANCES:
        lines = []
        t = datetime.now() - timedelta(minutes=12)
        stages = [
            ("INFO", "instance %s starting (iface=%s)" % (inst["id"], inst["iface"])),
            ("INFO", "portal discovered at 172.18.80.1 (cdc enabled)"),
            ("INFO", "login attempt #1 account=%s" % inst["id"]),
            ("INFO", "challenge solved (algo=triple modified-TEA CBC)"),
            ("INFO", "login succeeded, keepalive every 5s"),
            ("INFO", "keepalive ok (2ms)"),
            ("INFO", "keepalive ok (3ms)"),
        ]
        for level, msg in stages:
            t += timedelta(seconds=random.randint(3, 40))
            lines.append("%s [%s] %s %s" % (t.strftime("%Y-%m-%d %H:%M:%S"),
                                            inst["id"], level, msg))
            if inst["last_error"] and level == "keepalive ok (3ms)":
                t += timedelta(seconds=9)
                lines.append("%s [%s] ERROR %s" % (t.strftime("%Y-%m-%d %H:%M:%S"),
                                                   inst["id"], inst["last_error"]))
        LOGS[inst["id"]] = lines


def append_log(iid, level, msg):
    LOGS.setdefault(iid, []).append("%s [%s] %s %s" % (now_str(), iid, level, msg))
    LOGS[iid] = LOGS[iid][-400:]


# ---------------------------------------------------------------- 速率模拟

def simulate():
    """每秒推进一次：速率做小幅随机游走，hist 追加采样点。"""
    t = time.monotonic()
    for inst in INSTANCES:
        if t - inst["_last_sample"] < 0.8:
            continue
        inst["_last_sample"] = t
        if inst["online"]:
            rx = max(0, inst["_rx"] * (0.82 + 0.36 * random.random()))
            tx = max(0, inst["_tx"] * (0.8 + 0.4 * random.random()))
            inst["_rx"], inst["_tx"] = rx, tx
        else:
            inst["_rx"], inst["_tx"] = 0.0, 0.0
        inst["_rx_hist"].append(int(inst["_rx"]))
        inst["_tx_hist"].append(int(inst["_tx"]))
        inst["_rx_hist"] = inst["_rx_hist"][-60:]
        inst["_tx_hist"] = inst["_tx_hist"][-60:]


def mask_account(account):
    s = account or ""
    if len(s) <= 4:
        return s
    head = min(3, len(s) - 4)
    return s[:head] + "****" + s[-4:]


def find_instance(iid):
    for inst in INSTANCES:
        if inst["id"] == iid:
            return inst
    return None


def adapter_owner(iface):
    for inst in INSTANCES:
        if inst["iface"] == iface:
            return inst["id"]
    return None


def account_owner(account, skip_id=None):
    for inst in INSTANCES:
        if inst["account"] == account and inst["id"] != skip_id:
            return inst["id"]
    return None


def state_payload():
    simulate()
    out_instances = []
    down = up = 0
    online = 0
    for inst in INSTANCES:
        down += int(inst["_rx"])
        up += int(inst["_tx"])
        if inst["online"]:
            online += 1
        out_instances.append({
            "id": inst["id"],
            "name": inst["name"],
            "enabled": inst["enabled"],
            "account": mask_account(inst["account"]),
            "iface": inst["iface"],
            "iface_mac": inst["iface_mac"],
            "campus": inst["campus"],
            "internet": inst["internet"],
            "logged_in": inst["logged_in"],
            "online": inst["online"],
            "paused": inst["paused"],
            "last_ok": inst["last_ok"],
            "last_error": inst["last_error"],
            "speed": {
                "rx_bps": int(inst["_rx"]),
                "tx_bps": int(inst["_tx"]),
                "rx_total": sum(inst["_rx_hist"]),
                "tx_total": sum(inst["_tx_hist"]),
                "link_rx_bps": 100_000_000,
                "link_tx_bps": 100_000_000,
                "hist_rx": inst["_rx_hist"],
                "hist_tx": inst["_tx_hist"],
                "sampled_at": datetime.now().astimezone().isoformat(timespec="seconds"),
            },
        })

    adapters = []
    for name in ADAPTER_ORDER:
        meta = ADAPTER_META[name]
        owner = adapter_owner(name)
        adapters.append({
            "name": name,
            "ipv4": meta["ipv4"],
            "mac": MACS[name],
            "campus": meta["campus"],
            "reachable": meta["reachable"],
            "bound_to": owner or "",
            "usable": owner is None,
        })

    return {
        "version": "2.2.0-mock",
        "build": "2026-12-03T01:20:00Z",
        "uptime_sec": int(time.monotonic() - STARTED),
        "host": "DESKTOP-MOCK",
        "totals": {
            "down_bps": down,
            "up_bps": up,
            "instances": len(INSTANCES),
            "online": online,
        },
        "instances": out_instances,
        "adapters": adapters,
        "log_path": str(LOG_FILE),
    }


# ---------------------------------------------------------------- 写操作

class ApiError(Exception):
    def __init__(self, status, message, field="", retry_in=0):
        super().__init__(message)
        self.status = status
        self.message = message
        self.field = field
        self.retry_in = retry_in


def op_add(body):
    name = str(body.get("name") or "").strip()
    iface = str(body.get("iface") or "").strip()
    account = str(body.get("account") or "").strip()
    password = str(body.get("password") or "")

    if not iface:
        raise ApiError(400, "网卡不能为空", "iface")
    if iface not in ADAPTER_META:
        raise ApiError(400, "找不到网卡 %s" % iface, "iface")
    owner = adapter_owner(iface)
    if owner:
        raise ApiError(409, "网卡 %s 已被实例 %s 绑定" % (iface, owner), "iface")
    if not account:
        raise ApiError(400, "账号不能为空", "account")
    other = account_owner(account)
    if other:
        raise ApiError(409, "账号 %s 已被实例 %s 使用" % (mask_account(account), other), "account")

    INSTANCE_SEQ[0] += 1
    iid = "wan%d" % INSTANCE_SEQ[0]
    inst = new_instance(
        iid,
        name or iface,
        iface,
        account,
        enabled=True,
        online=True,
        logged_in=True,
        campus=ADAPTER_META[iface]["campus"],
        rx=random.randint(20_000, 400_000),
        tx=random.randint(2_000, 40_000),
    )
    INSTANCES.append(inst)
    seed_one_log(iid, iface, password)
    return {"ok": True, "id": iid}


def seed_one_log(iid, iface, password):
    LOGS[iid] = [
        "%s [INFO] instance %s created (iface=%s, password=%s)"
        % (now_str(), iid, iface, "set" if password else "empty"),
        "%s [INFO] login attempt #1" % now_str(),
        "%s [INFO] login succeeded, keepalive every 5s" % now_str(),
    ]


def op_update(body):
    iid = str(body.get("id") or "").strip()
    inst = find_instance(iid)
    if not inst:
        raise ApiError(404, "实例 %s 不存在" % iid)
    if "iface" in body:
        iface = str(body.get("iface") or "").strip()
        if not iface:
            raise ApiError(400, "网卡不能为空", "iface")
        if iface not in ADAPTER_META:
            raise ApiError(400, "找不到网卡 %s" % iface, "iface")
        owner = adapter_owner(iface)
        if owner and owner != iid:
            raise ApiError(409, "网卡 %s 已被实例 %s 绑定" % (iface, owner), "iface")
        inst["iface"] = iface
        inst["iface_mac"] = MACS.get(iface, "")
        meta = ADAPTER_META[iface]
        inst["campus"] = meta["campus"]
    if "account" in body:
        account = str(body.get("account") or "").strip()
        if not account:
            raise ApiError(400, "账号不能为空", "account")
        other = account_owner(account, skip_id=iid)
        if other:
            raise ApiError(409, "账号 %s 已被实例 %s 使用" % (mask_account(account), other), "account")
        inst["account"] = account
    if "name" in body:
        name = str(body.get("name") or "").strip()
        if not name:
            raise ApiError(400, "名称不能为空", "name")
        inst["name"] = name
    if "password" in body and body.get("password"):
        append_log(iid, "INFO", "password updated")
    append_log(iid, "INFO", "config updated")
    return {"ok": True, "id": iid}


def op_remove(body):
    iid = str(body.get("id") or "").strip()
    inst = find_instance(iid)
    if not inst:
        raise ApiError(404, "实例 %s 不存在" % iid)
    INSTANCES.remove(inst)
    LOGS.pop(iid, None)
    return {"ok": True, "id": iid}


def op_enable(body):
    iid = str(body.get("id") or "").strip()
    inst = find_instance(iid)
    if not inst:
        raise ApiError(404, "实例 %s 不存在" % iid)
    if "enabled" not in body:
        raise ApiError(400, "缺少 enabled 字段", "enabled")
    enabled = bool(body.get("enabled"))
    inst["enabled"] = enabled
    inst["paused"] = not enabled
    append_log(iid, "INFO", "auto-login %s" % ("resumed" if enabled else "paused"))
    if not enabled:
        inst["online"] = False
        inst["logged_in"] = False
        inst["internet"] = False
    return {"ok": True, "id": iid}


def op_login(body):
    iid = str(body.get("id") or "").strip()
    inst = find_instance(iid)
    if not inst:
        raise ApiError(404, "实例 %s 不存在" % iid)
    gap = time.monotonic() - inst["_last_login"]
    if inst["_last_login"] and gap < LOGIN_COOLDOWN_SEC:
        raise ApiError(429, "操作过于频繁，请稍后再试", "", int(LOGIN_COOLDOWN_SEC - gap) + 1)
    inst["_last_login"] = time.monotonic()
    inst["logged_in"] = True
    inst["online"] = True
    inst["internet"] = True
    inst["last_ok"] = now_str()
    inst["last_error"] = ""
    append_log(iid, "INFO", "manual login succeeded")
    return {"ok": True, "id": iid}


def op_logout(body):
    iid = str(body.get("id") or "").strip()
    inst = find_instance(iid)
    if not inst:
        raise ApiError(404, "实例 %s 不存在" % iid)
    inst["logged_in"] = False
    inst["online"] = False
    inst["internet"] = False
    inst["enabled"] = False
    inst["paused"] = True
    append_log(iid, "INFO", "logged out; auto-login paused")
    return {"ok": True, "id": iid}


OPS = {
    "/api/instance/add": op_add,
    "/api/instance/update": op_update,
    "/api/instance/remove": op_remove,
    "/api/instance/enable": op_enable,
    "/api/instance/login": op_login,
    "/api/instance/logout": op_logout,
}


# ---------------------------------------------------------------- HTTP 层

CONTENT_TYPES = {
    ".html": "text/html; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".js": "application/javascript; charset=utf-8",
}

ROOT = ""
FAIL_STATE = False
FIT_RESULT = ""
VERBOSE = True


class Handler(BaseHTTPRequestHandler):
    server_version = "esurfing-uplink-ui-mock/1.0"
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        if VERBOSE:
            sys_stderr("%s %s" % (self.address_string(), fmt % args))

    # -- helpers
    def send_bytes(self, status, body, ctype, headers=None):
        if isinstance(body, str):
            body = body.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        for key, value in (headers or []):
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def send_json(self, status, obj, headers=None):
        self.send_bytes(status, json.dumps(obj, ensure_ascii=False),
                        "application/json; charset=utf-8", headers)

    def send_api_error(self, status, message, field="", retry_in=0):
        payload = {"ok": False, "error": message}
        if field:
            payload["field"] = field
        if retry_in:
            payload["retry_in"] = retry_in
        self.send_json(status, payload)

    # -- 会话（登录门）
    def cookies(self):
        raw = self.headers.get("Cookie") or ""
        jar = {}
        for part in raw.split(";"):
            if "=" in part:
                key, value = part.split("=", 1)
                jar[key.strip()] = value.strip()
        return jar

    def session_token(self):
        return self.cookies().get(COOKIE_NAME, "")

    def is_authed(self):
        token = self.session_token()
        if not token:
            return False
        with LOCK:
            until = SESSIONS.get(token)
            if not until:
                return False
            if time.monotonic() >= until:
                SESSIONS.pop(token, None)
                return False
        return True

    def is_local(self):
        host = self.client_address[0] if self.client_address else ""
        return host in ("127.0.0.1", "::1", "::ffff:127.0.0.1")

    def new_session(self):
        token = secrets.token_hex(24)
        SESSIONS[token] = time.monotonic() + SESSION_TTL_SEC
        return token

    def session_cookie(self, token):
        return ("Set-Cookie",
                "%s=%s; Path=/; HttpOnly; SameSite=Lax; Max-Age=%d" % (COOKIE_NAME, token, SESSION_TTL_SEC))

    def clear_cookie(self):
        return ("Set-Cookie", "%s=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0" % COOKIE_NAME)

    # -- routes
    def do_GET(self):
        path = urlparse(self.path).path
        query = parse_qs(urlparse(self.path).query)

        if path in ("/", "/index.html"):
            return self.send_static("index.html")
        if path == "/fit.html":
            return self.send_bytes(200, FIT_PAGE, "text/html; charset=utf-8")
        if path == "/preview.html":
            # 只给截图用：把面板塞进指定宽度的 iframe，从页面顶部开始显示
            return self.send_bytes(200, PREVIEW_PAGE, "text/html; charset=utf-8")
        if path == "/api/__fit":
            with LOCK:
                return self.send_bytes(200, FIT_RESULT or "", "text/plain; charset=utf-8")
        if path == "/app.css":
            return self.send_static("app.css")
        if path == "/app.js":
            return self.send_static("app.js")

        # 公开端点：前端靠它决定进面板 / 登录 / 首次设置
        if path == "/api/session":
            authed = self.is_authed()
            with LOCK:
                return self.send_json(200, {
                    "authenticated": authed,
                    "needs_setup": PANEL_PASSWORD == "",
                    "user": PANEL_USER if authed else "",
                    "localhost": self.is_local(),
                })

        # 其余 /api/* 一律要会话
        if path.startswith("/api/") and not self.is_authed():
            return self.send_api_error(401, "sign in to use the control panel", "session")

        if path == "/api/state":
            if FAIL_STATE:
                return self.send_api_error(500, "mock: /api/state 被 --fail 强制置为 500")
            with LOCK:
                return self.send_json(200, state_payload())

        if path == "/api/log":
            iid = (query.get("instance") or [""])[0]
            try:
                n = int((query.get("n") or ["200"])[0])
            except ValueError:
                n = 200
            n = max(1, min(n, 5000))
            with LOCK:
                if iid and iid != "all" and not find_instance(iid):
                    return self.send_api_error(404, "实例 %s 不存在" % iid)
                if iid and iid != "all":
                    lines = LOGS.get(iid, [])
                else:
                    lines = []
                    for k, v in LOGS.items():
                        lines.extend(v)
                    lines.sort()
            body = "\n".join(lines[-n:]) + ("\n" if lines else "")
            return self.send_bytes(200, body, "text/plain; charset=utf-8")

        if path == "/api/diag":
            # 诊断包：默认内联 JSON，?download=1 时加 Content-Disposition 让浏览器原生下载
            with LOCK:
                snap = state_payload()
                tail = []
                for k in sorted(LOGS):
                    tail.extend(LOGS[k])
                tail.sort()
                body = {
                    "generated_at": now_str(),
                    "version": snap["version"],
                    "build": snap["build"],
                    "uptime_sec": snap["uptime_sec"],
                    "state_path": "C:\\ProgramData\\esurfing-uplink\\state.json",
                    "log_path": snap["log_path"],
                    "ui_addr": "%s:%d" % (self.server.server_address[0],
                                          self.server.server_address[1]),
                    "instances": snap["instances"],
                    "adapters": snap["adapters"],
                    "host": snap["host"],
                    "log_tail": tail[-200:],
                }
            text_body = json.dumps(body, ensure_ascii=False, indent=2) + "\n"
            headers = []
            if (query.get("download") or [""])[0] == "1":
                headers.append((
                    "Content-Disposition",
                    'attachment; filename="esurfing-uplink-diag-%s.json"'
                    % datetime.now().strftime("%Y%m%d-%H%M%S"),
                ))
            return self.send_bytes(
                200,
                text_body.encode("utf-8"),
                "application/json; charset=utf-8",
                headers=headers,
            )

        return self.send_api_error(404, "mock 没有实现 %s" % path)

    def do_HEAD(self):
        return self.do_GET()

    def do_POST(self):
        path = urlparse(self.path).path
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""

        # fit.html 把自测结果回传到这里，方便用 curl 取（只给自测用）
        if path == "/api/__fit":
            global FIT_RESULT
            with LOCK:
                FIT_RESULT = raw.decode("utf-8", "replace")
            return self.send_json(200, {"ok": True})

        # 登录 / 首次设置本身就是「拿会话」的入口，不能先要求会话
        if path == "/api/session":
            return self.post_session(raw)
        if path == "/api/setup":
            return self.post_setup(raw)
        if path == "/api/session/logout":
            token = self.session_token()
            with LOCK:
                SESSIONS.pop(token, None)
            return self.send_json(200, {"ok": True}, headers=[self.clear_cookie()])

        if not self.is_authed():
            return self.send_api_error(401, "sign in to use the control panel", "session")

        try:
            body = json.loads(raw.decode("utf-8") or "{}")
            if not isinstance(body, dict):
                raise ValueError("body 必须是 JSON 对象")
        except Exception as exc:  # noqa: BLE001
            return self.send_api_error(400, "请求体不是合法 JSON：%s" % exc)

        op = OPS.get(path)
        if not op:
            return self.send_api_error(404, "mock 没有实现 %s" % path)

        with LOCK:
            try:
                result = op(body)
            except ApiError as exc:
                return self.send_api_error(exc.status, exc.message, exc.field, exc.retry_in)
        return self.send_json(200, result)

    def parse_json_body(self, raw):
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
            if not isinstance(body, dict):
                raise ValueError("body 必须是 JSON 对象")
            return body, None
        except Exception as exc:  # noqa: BLE001
            return None, "请求体不是合法 JSON：%s" % exc

    def post_session(self, raw):
        body, err = self.parse_json_body(raw)
        if err:
            return self.send_api_error(400, err)
        ip = self.client_address[0] if self.client_address else "?"
        user = str(body.get("user") or "")
        password = str(body.get("password") or "")
        with LOCK:
            # 连错 5 次封 2 分钟，按来源 IP（与 Go 侧一致）
            st = FAILED_LOGINS.get(ip) or {"count": 0, "until": 0.0}
            left = st["until"] - time.monotonic()
            if left > 0:
                return self.send_api_error(429, "too many failed attempts; try again later",
                                           retry_in="%ds" % int(left + 0.999))
            if PANEL_PASSWORD == "":
                return self.send_api_error(409, "the panel has no password yet; set one from this machine",
                                           "password")
            if user != PANEL_USER or password != PANEL_PASSWORD:
                st["count"] += 1
                if st["count"] >= MAX_FAILED_LOGINS:
                    st["count"] = 0
                    st["until"] = time.monotonic() + LOCKOUT_SEC
                    FAILED_LOGINS[ip] = st
                    return self.send_api_error(429, "too many failed attempts; try again later",
                                               retry_in="%ds" % LOCKOUT_SEC)
                FAILED_LOGINS[ip] = st
                return self.send_api_error(401, "wrong user name or password", "password")
            FAILED_LOGINS.pop(ip, None)
            token = self.new_session()
        return self.send_json(200, {"ok": True, "user": PANEL_USER}, headers=[self.session_cookie(token)])

    def post_setup(self, raw):
        if not self.is_local():
            return self.send_api_error(403, "the panel password can only be created from this machine")
        body, err = self.parse_json_body(raw)
        if err:
            return self.send_api_error(400, err)
        global PANEL_USER, PANEL_PASSWORD
        user = str(body.get("user") or "admin").strip() or "admin"
        password = str(body.get("password") or "")
        with LOCK:
            if PANEL_PASSWORD != "":
                return self.send_api_error(409, "the panel already has a password")
            if len(password) < 6:
                return self.send_api_error(400, "the password must be at least 6 characters", "password")
            PANEL_USER = user
            PANEL_PASSWORD = password
            token = self.new_session()   # 首设成功直接给会话，不用再登录一次
        return self.send_json(200, {"ok": True, "user": PANEL_USER}, headers=[self.session_cookie(token)])

    def send_static(self, name):
        full = os.path.join(ROOT, name)
        if not os.path.isfile(full):
            return self.send_bytes(404, "missing: %s" % name, "text/plain; charset=utf-8")
        with open(full, "rb") as fh:
            data = fh.read()
        ext = os.path.splitext(full)[1].lower()
        return self.send_bytes(200, data, CONTENT_TYPES.get(ext, "application/octet-stream"))


def sys_stderr(msg):
    import sys
    # Windows 控制台默认 GBK，中文横幅会乱码；能改就改，改不了也不影响服务
    try:
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    except Exception:  # noqa: BLE001
        pass
    sys.stderr.write(msg + "\n")
    sys.stderr.flush()


def main():
    global ROOT, FAIL_STATE, VERBOSE, PANEL_PASSWORD

    here = os.path.dirname(os.path.abspath(__file__))
    default_root = os.path.abspath(os.path.join(here, "..", "..", "web"))

    ap = argparse.ArgumentParser(description="esurfing-uplink 面板的假后端")
    ap.add_argument("--port", type=int, default=8899)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--root", default=default_root, help="web 目录（默认 ../../web）")
    ap.add_argument("--fail", action="store_true", help="让 /api/state 返回 500，用于验证面板降级")
    ap.add_argument("--no-password", action="store_true",
                    help="模拟还没设过密码，走「首次设置」流程")
    ap.add_argument("--quiet", action="store_true", help="不打印每个请求")
    args = ap.parse_args()

    ROOT = os.path.abspath(args.root)
    FAIL_STATE = args.fail
    VERBOSE = not args.quiet
    if args.no_password:
        PANEL_PASSWORD = ""

    if not os.path.isfile(os.path.join(ROOT, "index.html")):
        sys_stderr("警告：%s 里没有 index.html" % ROOT)

    seed_logs()

    httpd = ThreadingHTTPServer((args.host, args.port), Handler)
    httpd.daemon_threads = True
    url = "http://%s:%d/" % (args.host, args.port)
    sys_stderr("esurfing-uplink ui-mock  %s" % url)
    sys_stderr("静态目录 %s%s" % (ROOT, "  [--fail：/api/state 恒 500]" if FAIL_STATE else ""))
    if PANEL_PASSWORD == "":
        sys_stderr("登录门：还没设密码 → 打开面板会走「首次设置」（仅回环可用）")
    else:
        sys_stderr("登录门：用户名 %s / 密码 %s" % (PANEL_USER, PANEL_PASSWORD))
    sys_stderr("实例：%s" % ", ".join(i["id"] for i in INSTANCES))
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        sys_stderr("\n已停止")
    finally:
        httpd.server_close()


if __name__ == "__main__":
    main()