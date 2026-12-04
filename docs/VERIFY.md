# 验证记录（2026-12-01）

> 这是一份**历史记录**：下列日志来自 1.3.x 时期。1.5.0 起 `mode` 字段已统一显示为
> `channel=cdc`，`esurfing-uplink ocr` / `selftest` 与网页门户、官方管道两条备用通道一并移除，
> 因此下文出现的 `OCR model`、`captcha endpoint`、`mode=cdc` 等字样属于当时的真实输出，未再改写。
>
> 2.2.24 起实现已整体换成 Rust（见 [ARCHITECTURE.md](ARCHITECTURE.md)）。本文记录的是
> **当时那个构建**在真机上的行为；凡日志中带版本号的，都是它自己打印的。哪些结论在
> Rust 构建上重跑过、哪些没有，见文末「换成 Rust 之后」。

## 结论：独立客户端已在真实账号上登录成功，不再需要官方客户端

用真实账号（宽带手机号，此处写作 `13800000000`）跑 `esurfing-uplink daemon`（mode=cdc）两次，两次都拿到不同算法族，
说明协议实现不是"碰巧对上某一条密钥"：

```
daemon starting (mode=cdc, interval=20s)
force-login: authenticating now
  portal assigned Algo-ID 7F224CA8-0DF5-47C6-9195-2D335E31D882 (unknown)
  algo … is not in the cipher table, asking for another assignment
  portal assigned Algo-ID 6C5CF775-8F43-4CAA-856E-2845431B4CC0 (triple modified-TEA CBC/Windows)
  portal issued ticket 51a7****
  portal accepted the login (keep every 5s via http://121.8.177.213:7001/keep.cgi)
force-login succeeded
network is online
```

第二次命中 `double AES-128-CBC/Windows`，同样 `portal accepted the login`。

连通性（每次都是独立 curl，不走校园网门户）：

```
http://connect.rom.miui.com/generate_204 -> 204
http://www.189.cn/                       -> 301
https://example.com/                     -> 200
```

会话持续时间：登录后逐分钟探测 6 次，会话始终在线：

```
21:45:28 204probe=204 example=200
21:46:29 204probe=204 example=200
21:47:31 204probe=204 example=200
21:48:32 204probe=204 example=000   (example.com 瞬时抖动，下次恢复 200)
21:49:40 204probe=204 example=200
21:50:41 204probe=204 example=200
```

旧的网页门户通道会在第 3 分钟被 AC 断开；cdc + `keep.cgi` 心跳（每 5 秒）没有出现这个问题。
运行期间 `ESurfingClient.exe` **没有运行**，网络完全由本客户端维持。

## 已安装形态

下表是 1.2.0 那次实测的安装结果（路径与自启方式到 2.2.24 仍未变，版本号已不同）：

| 项 | 值 |
|---|---|
| 程序 | `%LOCALAPPDATA%\\esurfing-uplink\\esurfing-uplink.exe`（当时 1.2.0） |
| 配置 | `C:\\ProgramData\\esurfing-uplink\\config.json`（密码 DPAPI 加密） |
| 自启 | `启动\\esurfing-uplink.lnk` → `wscript.exe "…\\esurfing-uplink-launch.vbs"`（无控制台窗口） |
| 日志 | `C:\\ProgramData\\esurfing-uplink\\esurfing-uplink.log`（单文件上限 2 MB，超限轮转） |

未登录 Windows 时不会拨号（用户级自启）。需要开机即拨号，用管理员身份再跑一次
`install.cmd /system` 注册计划任务即可（机器级安装还会放行入站 TCP 8765，供局域网看面板）。

## 手动命令

```
esurfing-uplink doctor                  # 只读体检
esurfing-uplink login                   # 立刻认证一次（不常驻）
esurfing-uplink daemon force-login      # 常驻并立刻重新认证
esurfing-uplink status                  # 看当前是否在线
```

> 2.x 起多实例：`status` / `login` / `logout` 都接受 `--instance <id>`，
> 不带就是全部实例；状态文件里是一个 `instances` 数组。

## 杀掉进程之后，网络多久断？

实验：`22:06:56` 杀掉 esurfing-uplink，之后每 2 秒探测 `/generate_204`。

```
t+0s   204
t+60s  204
t+138s 204
t+185s 204
t+187s 302   ← 开始被重定向到门户，说明终端已被网关注销
t+192s 302   ← 判定 DOWN
# 重启 daemon 后 3 秒恢复 204
```

结论：

1. **不像官方客户端那样立刻断**。官方客户端退出时会发 `term.cgi` 注销，所以一关就断；
   本客户端不发 term，杀掉进程后网关继续认为终端已认证。
2. 网关的会话在**约 187 秒（≈3 分钟）**后自然过期，届时报文被重定向到门户。
3. 这正好给了自愈窗口：`supervise` 在 1~30 秒内重启 daemon，实测重启后 **3 秒内**恢复在线。

这三条到 2.2.24 仍然成立（Rust 版同样不发 term，退出路径里只有 `esurfing-uplink stop` /
面板 `/api/shutdown` / SIGTERM 才会 `term`），但**没有在新构建上重跑过这组秒表**：
187 秒是网关行为，不是客户端行为，因此按原值保留。

## 控制面板

当时（1.2.0）的面板只绑定回环，接口也很少：

```
curl -s http://127.0.0.1:8765/api/status
{"account":"13800000000","mode":"cdc","online":true,"logged_in":false,
 "pid":24332,"uptime":"6s","version":"1.2.0","...":"..."}
GET /  -> 200, 4435 bytes
```

面板只绑定 `127.0.0.1`，接口有 `/api/status`、`/api/login`、`/api/log`、`/api/password`。

> 2.x 起面板默认监听 `0.0.0.0:8765`（LAN 里查看多条上行），改为会话 cookie 登录，
> 数据接口是 `/api/state`、`/api/log`、`/api/diag`、`/api/instance/*`；
> `GET /` 返回 `200`，未登录时 `/api/state` 返回 `401`。安全模型见
> [ARCHITECTURE.md](ARCHITECTURE.md) 的「Control panel security」。
> 上面的 `curl` 输出保留原始形态，不要拿它当现在的接口文档。

## 1.3.2 复验（正式化之后的回归）

重排目录之后重新构建、重装、重启，确认没有回归：

```
$ esurfing-uplink version
esurfing-uplink 1.3.2 (2026-12-01T14:25:25Z)

$ esurfing-uplink -config C:\\\\ProgramData\\\\esurfing-uplink\\\\config.json doctor
[ ok ] embedded OCR model: 336 ok / 12 mismatch on the built-in samples
[ ok ] password stored
[ ok ] account "…", mode "cdc", interval 20s
[ ok ] interface 以太网 3 ip=172.18.80.48 mac=c8:a3:62:50:d8:40 gw=172.18.87.254
[ ok ] internet reachable (already authenticated)
[ ok ] portal http://125.88.59.131:10001 (cdc 121.8.177.212:7001) discovered in 0ms
       terminal wlanuserip=172.18.80.48 wlanacip=183.3.151.148
[ ok ] captcha endpoint: 1738 bytes, recognised "aeDj"
[ ok ] cdc server 121.8.177.212:7001 reachable over tcp
```

替换二进制后由 supervise 重新拉起，面板状态：

```json
{"version":"1.3.2","online":true,"mode":"cdc","pid":28396,"uptime":"11s"}
```

再手工杀掉 daemon（pid 28396），supervise 在 0.3 秒内拉起新进程（pid 26148），
`network is online`，全程未发 `term`，会话未中断。

当时这道回归的最后一步是静态检查与凭据扫描：`go vet ./...`、`go test ./...`
（esurfing-uplink / cfg / portal / vendor / singleinstance）全绿；发布包逐字节扫描开发者账号与
密码字样，命中数为 **0**。

> 这两项在 Rust 构建上的等价物是
> `cargo clippy --workspace --all-targets -- -D warnings` 与
> `cargo test --workspace`（140 个测试），外加同一条发布包凭据扫描
> （扫描脚本见 [DEVELOPMENT-NOTES.md](DEVELOPMENT-NOTES.md) §3.8）。
> 上面 `doctor` 里的 OCR / captcha 两行属于 1.3.2，1.5.0 起已随备用通道一起删除，
> 现在的 `doctor` 打印的是密码是否就位、账号、网卡、连通性、门户与 cdc 可达性。

## 换成 Rust 之后（2.2.24）

| 检查 | 在哪次构建上做的 | 说明 |
|---|---|---|
| 真实账号登录、两次不同算法族、6 次逐分钟保活 | 1.3.x（当时构建） | 未在 Rust 构建上用真实账号重跑；结论按历史记录保留 |
| 杀掉进程后约 187 秒失联、重启 3 秒恢复 | 1.x（当时构建） | 网关行为；Rust 版退出路径未变，未重测秒表 |
| 命令逐条对照：`version` / `doctor` / `status` / `iface list` / `panel show` / `path show` | 2.2.24 Rust 构建 vs 上一版二进制 | 同一输入下 stdout 与退出码逐条比对一致；时间戳类字段除外 |
| 单元测试 | 2.2.24 Rust 构建 | `cargo test --workspace` 140 个测试全绿，全部使用本地假服务，不碰真实校园网 |
| 发布包凭据扫描 | 2.2.24 归档 | 命中 0 |
| Linux / macOS / FreeBSD 真机 | 未做 | 只做了交叉编译与流程检查，见 [DEVELOPMENT-NOTES.md](DEVELOPMENT-NOTES.md) §8 |

> 上表里凡是"未在 Rust 构建上重跑"的条目，都属于**需要真实账号或真实网关**的测量：
> 做它们意味着用真实账号反复认证，红线上不允许（每个修复都只能用假账号或本地假门户验证）。
> 需要新数据时，按「杀掉进程之后」那一节的探测方法重跑一遍，并把秒表结果替换掉本节的历史值。

## Footprint (2.2.25)

Measured on the development machine (Windows 11, x86_64), both builds reading
their own state file, with the control panel bound to a loopback port that is
not the production one. The Go reference is `v2.2.23` built with
`go build -trimpath -ldflags "-s -w -X main.buildStamp=reference"`.

| measurement | Go 2.2.23 | Rust 2.2.25 |
|---|---|---|
| idle, 0 instances: RSS / private commit | 12.3 MB / 47.5 MB | 7.7 MB / 1.6 MB |
| one instance, no portal: RSS avg (peak) | 16.2 MB (18.2 MB) | 8.8 MB (8.9 MB) |
| one instance, no portal: private commit | 52.8 MB | 2.1 MB |
| start to the panel answering `/api/ping` | 136 ms | 152 ms |
| process CPU over the first 45 s | 78 ms | 94 ms |
| Windows amd64 binary | 8 487 936 B | 2 196 480 B |

Five-minute trend, one instance retrying a portal that is not there (samples
every 5 s):

| t | Go RSS / private / threads | Rust RSS / private / threads |
|---|---|---|
| 5 s | 14.2 MB / 48.9 MB / 10 | 8.6 MB / 2.1 MB / 13 |
| 60 s | 18.1 MB / 52.9 MB / 12 | 8.9 MB / 2.0 MB / 13 |
| 300 s | 19.3 MB / 53.6 MB / 12 | 9.05 MB / 2.0 MB / 13 |

How to repeat it: `esurfing-uplink -config <own state> init`, set `ui_addr` to a free
loopback port and `log_path` to `""`, add one instance whose `cdc_server`,
`portal_url`, `check_net_url` and `probe_urls` all point at `http://127.0.0.1:1/`
(so no request ever leaves the machine), start `daemon`, take the pid from
`/api/ping`, and sample `WorkingSet64`, `PrivateMemorySize64`, `Threads.Count`
and `TotalProcessorTime` from PowerShell. A leaked thread or a growing heap
shows up as a monotonic climb in the table above; both Rust figures are flat.

### 2.2.26: smaller still

Same machine, same method, Windows amd64 binary:

| measurement | 2.2.25 | 2.2.26 |
|---|---|---|
| binary on disk | 2 196 480 B | 2 093 056 B |
| panel bytes carried in the binary | 114 867 B | 30 765 B |
| idle RSS / private commit | 7.7 MB / 1.6 MB | 8.2 MB / 1.7 MB |

The panel is deflated at build time (5 932 -> 2 003, 30 113 -> 7 560 and
78 822 -> 21 202 bytes) and served with `Content-Encoding: gzip`.

Packing the same binary with UPX 5.0.2 (`upx --best`) trades disk for memory:

| | plain | packed |
|---|---|---|
| binary on disk | 2 093 056 B | 1 010 176 B |
| idle RSS | 8.2 MB | 9.6 MB |
| idle private commit | 1.7 MB | 3.7 MB |

That is why the release archives carry the plain executable and packing is
opt-in (`ESURFING_UPLINK_UPX=<upx> ./scripts/package.sh`). UPX cannot pack
`win64/arm64` at all, and macOS binaries are left alone because the system
verifies the signature of the executable it launches.
