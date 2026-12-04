# 构建与修改经验（Development notes）

这份文档不是使用说明，也不是协议说明，而是**动手改这个仓库时才会踩到的坑**。
每一条都是本项目真实踩过的：现象、原因、正确做法。看完再动手，能省掉一整晚。

- 想装/用：看 [README.zh-CN.md](../README.zh-CN.md)
- 想懂协议：看 [PROTOCOL.md](PROTOCOL.md)
- 想知道结论怎么来的：看 [REVERSE-ENGINEERING.md](REVERSE-ENGINEERING.md)
- 想自己编译：看 [BUILD.md](BUILD.md)

---

## 1. 构建流水线

```
scripts/build.sh ──► cargo fmt --check → cargo clippy -D warnings → cargo test --workspace
                     → cargo build --release（注入 ESURFING_UPLINK_BUILD_STAMP）
                     → target/release/esurfing-uplink(.exe)（交叉编译时在 target/<triple>/release/）
scripts/package.sh ─► ../esurfing-uplink-<version>/esurfing-uplink-<version>-<os>-<arch>.<zip|tar.gz>
                      （mktemp 暂存 → 拷二进制、脚本与文档 → zip/tar → SHA256SUMS.txt）
```

| 事实 | 说明 |
|---|---|
| 版本号唯一来源 | `crates/esurfing-uplink/src/cli.rs` 的 `pub const VERSION`，`build.sh` / `package.sh` 用 `sed` 从那里解析 |
| 构建时间 | 环境变量 `ESURFING_UPLINK_BUILD_STAMP`（UTC，`%Y-%m-%dT%H:%M:%SZ`），`cli.rs` 用 `option_env!` 在编译期读入；`esurfing-uplink version` 与 daemon 日志首行都会显示 |
| 戳记会复用 | cargo 不跟踪 `option_env!`：源码没变时不会重编，二进制里留着上一次编译的戳记。要立刻刷新戳记，先 `cargo clean -p esurfing-uplink` 或改一下 `cli.rs` |
| 产物大小 | windows-amd64 release ≈ 2.3 MB（`opt-level = "s"` + LTO + `strip`） |
| 中间目录 | `target/`；`package.sh` 用 `mktemp -d` + `trap` 清理，仓库保持干净 |
| 发布包位置 | 仓库**上一级**（`../esurfing-uplink-<version>/`），刻意不放进仓库，避免被 `git add` 或 `rm -rf target` 连带 |
| 依赖 | 全部来自 crates.io（ureq/serde/tiny_http/md-5/sha2/aes/uuid/chrono/…），首次构建需要网络；没有 vendored 目录 |
| 门禁 | `make check` = `cargo fmt --check` + `cargo clippy -D warnings` + `cargo test`；`./scripts/build.sh --strict` 在此之上再加一次 release 构建 |

提交前的最小闭环：

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
./scripts/build.sh --strict && ./scripts/package.sh
# 打包后一定做一次凭据扫描（见 §3.8）
```

> `package.sh` 会给每个能链接的目标各打一个包，并把对应的 sha256 追加进
> `../esurfing-uplink-<version>/SHA256SUMS.txt`；本机链不出来的目标打印 `skipped: …` 后跳过。

---

## 2. 目录职责

| 路径 | 职责 | 改动注意 |
|---|---|---|
| `crates/esurfing-uplink/src/cli.rs` | 命令行、子命令分发、`daemon` / `supervise` / `stop` / `path`、版本常量 | 所有命令入口都在这里，不要再把命令逻辑塞回仓库根 |
| `crates/esurfing-uplink/src/main.rs` | 只调用 `cli::run` | 保持十几行，不要在这里加逻辑 |
| `crates/esurfing-uplink/src/manager.rs` | 状态文件 + worker 生命周期、2 秒 watch、状态快照 | `reconcile()` 已串行化，别在别处再加一把"实例锁" |
| `crates/esurfing-uplink/src/worker.rs` | 单实例登录循环、保活、探测、测速采样器 | worker 方法一次只持一把锁 |
| `crates/esurfing-uplink/src/ui.rs` | 控制面板 HTTP 层（tiny_http）、会话、`/api/*` | 鉴权见 §3.19 |
| `crates/esurfing-uplink/src/support.rs` | 日志、面板客户端、退避、`campus_link` 等公共函数 | 纯函数尽量留在这里，方便单测 |
| `crates/esurfing-uplink-core/src/portal/` | 门户协议：`cdc.rs`、`crypto.rs`、`keytable.rs`、`discover.rs`、`campus.rs` | 改协议只动这里，别把网络细节漏进 `crates/esurfing-uplink` |
| `crates/esurfing-uplink-core/src/netif.rs` | 默认路由/网卡/IP/MAC 探测 | 平台分支在同一文件里，见 §3.17 |
| `crates/esurfing-uplink-core/src/cfg.rs` | 单个实例的配置、BOM 处理、DPAPI 字段 | 见 §3.3 |
| `crates/esurfing-uplink-core/src/state.rs` | 实例列表：唯一性校验、2.1.x 迁移、状态文件读写 | 唯一性规则只在这里写一次（§3.18） |
| `crates/esurfing-uplink-core/src/web.rs` + `web/` | 用 `include_str!` 内嵌的控制面板资源 | 改完必须重新编译（§5.3） |
| `crates/esurfing-uplink-core/src/wintext.rs` | Windows 控制台与子进程输出的编码 | 只在 Windows 生效 |
| `crates/esurfing-uplink-core/src/singleinstance.rs` | 命名互斥 / flock | daemon 与 supervise 都要用它 |
| `crates/esurfing-uplink-core/src/secret.rs` | 密码保护：Windows DPAPI / 其他平台兜底 | 见 §3.19 第 4 点 |
| `crates/esurfing-uplink-core/src/logfile.rs` | 日志文件与 2 MiB 轮转 | 轮转是"超限即换新文件"，不做压缩 |
| `crates/esurfing-uplink-core/src/netspeed.rs` | 实时速率采样 | 见 §3.16 |
| `tools/dev/` | 本地假门户、假面板后端 | 不允许出现真实凭据 |

---

## 3. 修改时会踩的坑

### 3.1 “能上网”不等于“接在校园网里”

只要探测地址可达就判定“已连接校园网”，在手机热点上必然误判：daemon 会认为链路正常、
一次认证都不做，然后用户换回网线时才发现从未登录。

判断必须落在**地址段**上：门户告诉你的终端地址（`wlanuserip`）决定了你在哪个网段，
本校区是 `172.18.0.0/16`；热点是 `172.20.10.x` / `192.168.43.x`。再叠加一层“从该地址
连通门户 TCP”的证明（`portal::bind_probe` 绑源地址拨号），才能同时排除热点的 IP 段和
“同段但不同网”的假阳性。

调试手法：`esurfing-uplink status` 打印每个实例的 `campus` 行（成功时是 `interface ip= mac= gw=`，
失败时是具体原因，例如“没有网卡落在 172.18.80.48 的 /16 内，当前有 …”）；
`esurfing-uplink iface list` 的 `campus` 列给出 `yes` / `no` / `?` / `?*` 四态（见 §3.22）。

### 3.2 `.cmd` / `.vbs` 必须 ASCII + CRLF

**现象**：双击后满屏 `'动登录' 不是内部或外部命令`、`'cho.'`、`'园网账号'`。

**原因**：脚本是 GBK 编码 + LF 换行，cmd.exe 按行解析时把中文多字节行劈碎，
行尾的 LF（而不是 CRLF）也会让解析错位。

**做法**：`.cmd` / `.vbs` 一律**纯 ASCII 内容 + CRLF**，提示语用英文。
批量改完必须跑 `scripts/verify-scripts.sh`（`make check` 也会先跑它）：
它要求两个条件同时成立——每个字节 `< 127`，且每个 `\n` 前面都是 `\r`（lone LF 计数必须为 0），
同时对 `*.sh` 做 `sh -n` 语法检查。

写文件时统一：

```python
p.write_bytes(text.replace('\n', '\r\n').encode('ascii'))
```

历史上还有一条 `.ps1` 的 BOM 规则（`encoding="utf-8-sig"`），2.0.1 起安装器里已经没有
`.ps1`，那条规则作废，写 `.cmd` 时**不要**加 BOM。

### 3.3 `config.json` 不能带 BOM

**现象**：daemon 启动即退，日志里是配置解析失败（`parse … config.json: …`），
文件第一个字节是 `EF BB BF`。

**原因**：PowerShell 5.1 的 `Set-Content -Encoding UTF8` **会写 BOM**；用 Windows 记事本
“另存为 UTF-8”也会。

**做法**：写配置时显式用不带 BOM 的编码，例如
`[System.IO.File]::WriteAllText($p, $json, (New-Object System.Text.UTF8Encoding($false)))`。
同时 `cfg::strip_bom` 与 `state::load` 都做了兜底（`utf8_bom_is_stripped`、
`load_strips_a_utf8_bom` 两个测试盯着），读用户输入时也要剥掉首行 BOM，
否则账号会变成 `<BOM>账号`，认证静默失败。

### 3.4 提权传递不能手工加引号

**现象**：安装脚本请求提权后 PowerShell **闪退**，什么都没装，`%TEMP%` 也没有日志。

**原因**：把路径手工包了引号再交给 `Start-Process -ArgumentList`，PowerShell 又拼一层，
子进程拿到非法的 `-File ""path""` 就立刻退出。

**做法**（`install.cmd` 现在就是这么写的）：用 `-FilePath` 传裸路径，
参数表用 `@('-NoProfile','-ExecutionPolicy','Bypass','-Command', …)` 逐项给，
不要自己拼一整个带引号的命令行；再打开 `Start-Transcript`（默认写 `%TEMP%\\esurfing-uplink-install.log`），
这样即使窗口秒退也有现场可查。

### 3.5 测试安装必须隔离启动项

**现象**：用临时目录做安装测试，结果**真实安装目录里正在跑的 daemon 被杀**，
甚至把真实启动快捷方式指向了临时目录。

**做法**（两条保护，缺一不可）：

- `-Dest` 必须同时给 `-StartupDir`，否则直接报错退出；且 `-Dest` 模式**不创建**开始菜单快捷方式；
- 停进程只停路径匹配的那一个（按 `Path` 过滤，取不到 `Path` 的一律跳过）。

### 3.6 Windows 文本编码是两件事

**现象**：`esurfing-uplink status` 打印 `interface : ̫ 3`（应为「以太网 3」）。

**原因**：两个独立问题叠加：

1. 捕获：`powershell Get-NetIPConfiguration` / `Get-NetRoute` 按机器 ANSI 代码页（936/GBK）
   输出，程序按 UTF-8 解析 ⇒ **内部字符串已经坏了**；
2. 输出：我们写 UTF-8，而 cmd/PowerShell 窗口按 936 渲染。

**做法**：`crates/esurfing-uplink-core/src/wintext.rs` 同时解决两者：

- 调用 PowerShell 前先加前缀
  `[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $OutputEncoding=…UTF8;`，
  捕获后再用 `decode_acp`（`MultiByteToWideChar` 按 `GetACP()` 转码）兜底；
- 程序启动调 `wintext::use_utf8()`（`SetConsoleOutputCP(65001)`），
  仅在**已连接控制台**时生效——输出被重定向到文件/管道时保持 UTF-8，日志不受影响。

> 判断编码修好没有，别用眼睛看终端（终端本身可能是 GBK）：
> 把输出重定向到文件，再用 `python -c "b=open('out','rb').read(); print(b[:40])"` 看字节，
> 「以太网」应当是 `e4 bb a5 e5 a4 aa e7 bd 91`。

单测：`decode_facts_reads_the_powershell_object`、`decode_facts_reports_no_route_for_link_local_or_empty`、
`acp_is_a_sane_code_page`、`legacy_code_page_bytes_do_not_panic`。

### 3.7 门户 HTTP 客户端不能继承系统代理

**现象**（Go 时代实测）：接了 VPN/代理的机器上，未认证时登录总是超时。

**原因**：HTTP 客户端默认会读 `HTTP_PROXY` / `HTTPS_PROXY`，而未认证时代理主机同样不可达。

**现状**：Rust 版用 `ureq`，默认**不**读环境变量里的代理，这条坑自动消失了。
但这是一条**有意的约束**：不要为了“顺手支持代理”给它加 `Proxy::try_from_env()` /
`AgentBuilder::proxy_from_env()`，否则同一台机器上又会出现“登录只在没装 VPN 的机器上成功”。

### 3.8 凭据不能出现在任何产物里

**现象**：发布包里搜到了账号密码——就在我自己写的「凭据扫描 0 命中」那句话里。

**做法**：

- 代码、文档、测试夹具一律用 `13800000000` / `your-password` 占位；
- 打包后强制扫描（任何一项非 0 就不能发）：

```python
import zipfile, tarfile

def scan_zip(path):
    with zipfile.ZipFile(path) as z:
        return [n for n in z.namelist()
                if b"<your-account>" in z.read(n) or b"<your-password>" in z.read(n)]

def scan_tar(path):
    out = []
    with tarfile.open(path) as t:
        for m in t.getmembers():
            if m.isfile():
                f = t.extractfile(m)
                body = f.read() if f else b""
                if b"<your-account>" in body or b"<your-password>" in body:
                    out.append(m.name)
    return out

print("credential hits:", scan_zip("esurfing-uplink-2.2.24-windows-amd64.zip"))
```

- 真机配置留在 `%ProgramData%\\esurfing-uplink\\config.json`（密码 DPAPI 加密），**不进仓库**。

### 3.9 错误类型别在传递中被抹掉

**现象**（1.4.x 多通道时代）：账号被门户拒绝（`13018000`）后，daemon 仍然每 20 秒重试，有锁号风险。

**原因**：把多条通道的错误合并之后，最外层用了一个通用错误包装，
`errors.Is(err, ErrRejected)` 匹配不到哨兵，退避逻辑以为那只是“普通失败”。

**做法**：Rust 版用枚举表达语义：`Error::Rejected`（凭据级拒绝）、`Error::Config`、
`Error::NotCampus`、`Error::AdapterGone`、`Error::AlreadyOnline`、`Error::TerminalBound` 等，
`support::backoff_for(err, fails, interval)` 只看 **类型**，不看消息文本：

```rust
if e.is_rejected() || matches!(e, Error::Config(_)) { 最长 30 分钟 }
else if fails > 3 { 至少 5 分钟 }
else { 检查间隔 }
```

推论两条：**新加错误时先想清楚它属于哪一类**（用 `Error::Msg` 兜底会让退避失效）；
`Error::not_campus()` 之外，历史实现还会把以 `ERR_NOT_CAMPUS` 开头的 `Msg` 也当作
“不在校园网”，这是给跨进程/日志回传留的后门，别滥用。

### 3.10 端口/进程/锁：三处容易漏

- **单实例**：开机有两条路径（计划任务 + 启动快捷方式），daemon 必须
  `support::singleinstance_acquire(state_path)`；默认配置沿用历史锁名，
  自定义 `-config` 路径会派生出不同的锁名（`default_profile_keeps_the_historical_name`、
  `a_custom_profile_does_not_collide_with_the_default` 两个测试盯着），
  这样两个安装、以及测试沙箱互不干扰。
- **supervise 与已有 daemon**：`supervise` 自己不持锁，它拉起子进程 `daemon`；
  子进程发现锁已被占用会以 `another daemon is already running; exiting` 退出（非 0），
  supervise 把它当成“异常退出”按 1→2→5→10→30 秒重试。所以**不要在已有 daemon 时
  手工再起一个 supervise**：日志会反复出现“the daemon died without ending its session”，
  那不是会话问题，是单实例在正常工作。要停就先 `esurfing-uplink stop`。
- **进程可枚举性**：受限 job/沙箱里 `tasklist` 与 `CreateToolhelp32Snapshot` 可能只看到
  十几个进程（实测 16/365）。判断“是否在跑”不要枚举进程，用面板的 `/api/ping`
  （`support::panel_ping`）或 `/api/state`。

### 3.11 会话余温约 187 秒

本客户端退出**不发 `term`**（官方客户端会发）。实测杀掉进程后：
t+185s 仍在线，t+187s 开始 302 跳门户，t+192s 判定离线，重启客户端 3 秒恢复。

影响两件事：① 卸载/重启后不要以为立刻断网；② **不要**用「断网了没有」
来判断进程是否生效，用 `generate_204` 探针 + 日志时间戳。
（数据与测法见 [VERIFY.md](VERIFY.md)。）

### 3.12 面板按钮只能靠最小间隔节流

**现象**（Go 时代）：日志里 10 秒内 5 次 `login succeeded`。用户连点「立即重新认证」，
每次登录都会在 AC 侧重绑终端，突发很像滥用，可能触发风控甚至锁号。

**现状**：面板的 `/api/instance/login` 只是把 worker 唤醒（`set_paused(false)` + `kick()`），
真正的节流在 worker 循环里：任意两次尝试之间至少隔 `MIN_RELOGIN_GAP`（15 秒，
失败后若外网可达还会翻倍），登录失败另有 `backoff_for`。所以连点不会产生连发登录，
但也**不再返回 429 / `retry_in`**——前端不要依赖这两个字段，按“已受理”处理即可。
要验证这条行为，看日志时间戳，不要看点击次数。

### 3.13 批处理无法自己提权，别假装能

`cmd.exe` 没有“请求管理员”的内置能力：UAC 只能由 `ShellExecute(..., "runas")` 触发，
而它只存在于 PowerShell、VBScript、`mshta` 或编译代码里。所以 `install.cmd`
**先判断自己是否已在管理员环境**（`net session >nul 2>&1`），再决定装法：

- 已在管理员环境（或带 `/system` 且允许提权）→ `%ProgramFiles%\\esurfing-uplink` +
  `schtasks /sc onstart /ru SYSTEM`（开机即拨号），并加一条 TCP 8765 的入站防火墙规则；
- 普通用户 → `%LOCALAPPDATA%\\esurfing-uplink` + 启动文件夹快捷方式（登录后拨号，零弹窗）。

需要机器级安装时，文档让用户“右键 → 以管理员身份运行”。安装器里已经**没有** `.ps1`。

另外一条：`find` 在 MSYS 的 PATH 下会解析到 GNU `find`，批处理里 `echo x | find /i y`
会报 `find: 'I:/' No such file or directory`。批处理里做字符串判断就用 `if /i "a"=="b"`
或变量子串，不要调外部工具。

### 3.14 提权必须只有一层

`cmd.exe` 没有请求管理员的 API，唯一可行的做法是让 PowerShell 帮它发起提权：

```
powershell -NoProfile -ExecutionPolicy Bypass -Command "$p = Start-Process -FilePath '%HELPER%' -Verb RunAs -Wait -PassThru; exit $p.ExitCode"
```

`-FilePath` 指向一个临时 helper `.cmd`（内容就是 `set "ESURFING_UPLINK_ELEVATED=1"` +
`call "原脚本" /system …`），因为 `Start-Process` 直接对 `.cmd` 传参数容易在引号上出错。

**必须配一个禁止二次提权的标记**，否则提权没成功（UAC 被拒、或被策略吞掉）时子进程会再
弹一次，形成**窗口风暴**——实测触发过：命令窗口一个接一个出现，只能按标题
`taskkill /F /FI "WINDOWTITLE eq esurfing-uplink upgrade*"` 全部杀掉。正确写法是父进程在拉起前
`set "ESURFING_UPLINK_ELEVATED=1"`（子进程继承），子进程一看到这个标记就直接报错退出。

### 3.15 `setx PATH` 会毁掉 PATH，别用

`setx PATH "..."` 有两个硬伤：值超过 1024 字符会被**截断**，而且写入时把 `REG_EXPAND_SZ`
降级成 `REG_SZ`，于是 `%USERPROFILE%\\...` 这类条目再也不会展开。正确做法是用注册表 API
改写 `HKCU\\Environment\\Path` 并保持 `REG_EXPAND_SZ`——这就是 `esurfing-uplink path add|remove|show`
存在的原因（`cli.rs` 里 `#[cfg(windows)]` 直接调
`RegOpenKeyExW` / `RegQueryValueExW` / `RegSetValueExW`）。

顺带两个 API 细节：

- 打开键要分用途：读用 `KEY_READ`(0x20019)，写用 `KEY_WRITE`(0x20006)。
  用 `KEY_WRITE` 打开的句柄**不能**读值（`RegQueryValueEx` 返回 5）。
- 改完要 `SendMessageTimeout(HWND_BROADCAST, WM_SETTINGCHANGE, …)`，否则新开的终端仍读旧值。

调试笔记：在本仓库的开发沙箱里，**直接由工具启动的子进程没有注册表写权限**
（`RegOpenKeyEx` 返回 5），但由 shell 脚本再拉起的孙进程可以写——所以
`cargo run -- path add` 能成功、而直接运行编译好的 exe 可能失败。这是沙箱的进程限制，
不是代码问题；真实安装（计划任务/用户登录）在沙箱外，不受影响。

### 3.16 测速（`netspeed.rs`）的两个坑

1. **Windows 的 `MIB_IF_ROW2` 是 8 字节对齐的固定结构**：行距 1352（0x548），
   `InOctets` 在 0x4B8、`OutOctets` 在 0x500。用 4 字节步进去读 `ULONG64` 会得到
   `429496729600000000` 这种错位值——看到它就说明步进错了。标定办法：一边跑
   `Get-NetAdapterStatistics`，一边用探针打印各偏移的 u64，找出与 PowerShell 对得上的那个。
2. **第一次采样只能是基线**：采样线程启动时必须先把“已有基线”标记为真，否则第一秒的
   tick 又会被当成基线丢掉，`status` 只等 1.1 秒就永远打印 0 B/s。这个 bug 在真机上表现为
   “下载时也显示 0”，很容易误判成读错了网卡。
3. 造负载来验证：`curl -o /dev/null https://mirrors.aliyun.com/ubuntu/ls-lR.gz`（约 40 MB、几秒），
   然后把采样放在后台任务里跑，下载放前台；同时用 `curl -w "%{speed_download}"` 拿到真实速率做对照。
   注意 `curl … &` 在这种非交互 shell 里可能立刻结束，测不到负载——用后台任务跑采样、前台跑下载更可靠。

另外，采样器是在登录**解析出网卡之后**才启动的（`Worker::ensure_speed`），
一台从未尝试登录的实例没有采样线程，面板显示 0 是正常的，不是采样坏了。

### 3.17 新增一个平台要改哪些文件

交叉编译报“找不到某个函数”时，缺的不是工具链而是**平台实现**。平台相关能力都在
`#[cfg(...)]` 分支里，加一个目标平台要同时补这些：

| 能力 | 文件 | 需要实现的分支 |
| --- | --- | --- |
| 默认路由/网卡/IP/MAC | `crates/esurfing-uplink-core/src/netif.rs` | Windows（`GetAdaptersInfo` + PowerShell）；Linux（`/proc/net/route`）；BSD/macOS（`route -n get default` 再退 `netstat -rn`） |
| 实时速率 | `crates/esurfing-uplink-core/src/netspeed.rs` | Windows MIB 行；Linux `/sys/class/net/<if>/statistics/{rx,tx}_bytes` 与 `speed`；BSD/macOS `netstat -ibn` |
| 单实例锁 | `crates/esurfing-uplink-core/src/singleinstance.rs` | Windows 命名互斥；Unix `flock` |
| 密码保护 | `crates/esurfing-uplink-core/src/secret.rs` | Windows DPAPI（机器作用域）；其他平台退回状态文件权限 |
| 控制台编码 | `crates/esurfing-uplink-core/src/wintext.rs` | 仅 Windows 生效，其他平台直通 |
| 面板浏览器 | `crates/esurfing-uplink/src/cli.rs` | `rundll32` / `open` / `xdg-open` |
| PATH 命令 | `crates/esurfing-uplink/src/cli.rs` | 仅 Windows（注册表），其他平台只打印提示 |

两个具体经验：

- 共享结构体（`netif::Info`）必须放在**没有 `cfg` 的文件/块**里。第一版把它留在
  `cfg(windows)` 与 `cfg(unix)` 两块里，加 BSD 时会同时出现“重复定义”和“找不到类型”，
  看起来很矛盾。
- BSD 没有 `GetIfTable2`，也没有稳定的 `sysctl` 等价物：默认路由用 `route -n get default`
  （失败再读 `netstat -rn`），速率用 `netstat -ibn`。后者列布局随版本变化（FreeBSD 多
  `Idrop`），所以解析必须**按表头文字定位列**，不能写死下标；
  `netstat_counters_freebsd_handles_the_idrop_column` 与
  `netstat_counters_macos_prefer_the_link_row` 用两段真实输出做回归。

### 3.18 多实例（2.2.0）

2.2.0 之前是“一份配置 = 一个账号 = 一个 daemon”，双路上行靠复制配置文件加两个进程。
现在一个进程管多个**实例**（一块网卡 + 一个账号）。下面五点是落地时真正踩到的。

**1）唯一性规则只写一遍，HTTP 层只负责翻译。** 状态文件从“一个账号”变成 `instances`
数组，校验全在 `state.rs`：`ERR_ADAPTER_TAKEN`（这块网卡已被别的实例占用）、
`ERR_ACCOUNT_TAKEN`（这个账号已被占用）、`ERR_NO_ADAPTER`、`ERR_NO_ACCOUNT`、`ERR_NOT_FOUND`。
`ui.rs` 只做错误翻译（`state_err`）：分别映射成 409/400/404，并带上
`field`（`iface` / `account` / `id`），面板据此高亮出错的那个输入框。
等价判断千万别写在 handler 里——否则命令行就绕过面板了。

**2）网卡身份既比 MAC 也比名字。** 锁定同时存名字与 MAC，比较规则是“两边都有 MAC 就比
MAC，否则比名字”（`state::same_adapter`）。第一版只写了 MAC 那一支，于是用名字手工加一条
（`--iface "以太网 1"`）能和已按 MAC 锁定同一块网卡的实例共存，等于绕过了唯一性。
`add_rejects_a_duplicate_adapter`、`update_refuses_a_duplicate_adapter_or_account`
两个测试盯着这条。

**3）一个 daemon、多个 worker。** `manager.reconcile()` 在启动时跑一次，之后每 2 秒
比对状态文件 mtime，增、删、改实例都走它：新实例起一个 worker，删掉的 worker 结束，
改过的重启。每个 worker 自己持有 cdc 客户端、票据、保活与测速采样器，互不共享会话状态；
共享的只有日志，行前缀靠 `mgr.logf(Some(&id), …)` → `"[id] msg"`。推论：删实例必须让它
从状态文件里消失并被 reconcile 看见，只删内存里的 entry 会让旧 worker 继续拿已经不属于
它的网卡拨号。

**4）`include_str!` 的路径是相对**源文件**的。** 面板资源在仓库根的 `web/`，
`crates/esurfing-uplink-core/src/web.rs` 里写的是 `include_str!("../../../web/index.html")`；
挪动 `web/` 或者搬动 `web.rs` 都会在编译期报 `couldn't read …: No such file or directory`。
好处是资源与二进制同源，代价是改完 html/css/js 必须重新 `cargo build`（§5.3）。

**5）从 MSYS 调 cmd 传 `/` 开头的参数会被吃。** 测安装器旗标时，
`cmd.exe //c scripts\\install.cmd /system` 里的 `/system` 可能被 cmd 当成自己的开关，
脚本还没起来命令行就变形了。可靠写法是
`Start-Process -ArgumentList '/c','call "…\\install.cmd" /system'`，把整条命令作为
**一个**参数交给 cmd。

### 3.19 面板鉴权（`0.0.0.0` 监听之后）

面板默认监听所有网卡（`DEFAULT_PANEL_ADDR = "0.0.0.0:8765"`），前提是每个数据接口都在会话后面。
落地时踩到的四件事：

**1）`has_flag` 要写完整旗标。** `run_panel` 里判 `--password-stdin` 时曾少写两个减号，
写成 `has_flag(args, "password-stdin")`，结果该分支永远不成立，脚本化调用一律撞到
“没有终端可读密码”。`has_flag` 是精确比较，不会替你补前缀——写旗标时把 `--` 一起写。

**2）会话令牌只存在内存里，重启即失效。** 令牌是 64 个 hex 字符，cookie 是 `HttpOnly` +
`SameSite=Lax` + 12 小时（`PANEL_SESSION_SECS`）。daemon 一重启（例如面板点了「重启守护进程」）
所有会话作废，前端会拿到 `401`——所以前端必须把 `401` 当“会话过期，回登录屏”，
而不是当“面板离线”。这两件事在 UI 上长得完全一样，但一个能自动恢复、另一个只会一直转圈。

**3）首个密码只能从本机设置。** `POST /api/setup` 用 `req.is_loopback()` 判定，
非回环直接拒绝；已配置再调返回冲突。这样局域网里的人没法抢先认领一个刚装好、还没设密码的
面板。反过来说：如果用户从另一台机器打开面板看到“未设置密码”，那不是 bug，而是设计。

**4）别让面板把打码值回传。** 快照只给 `account` 字段且已打码（`support::mask_account`），
`password` 从不出现；编辑表单里密码框留空表示“不改”。这条一旦破了，等于把账号明文写进
浏览器历史与缓存。另外 `/api/*` 统一发 `Cache-Control: no-store`，否则某些浏览器会把登录后的
`state` 响应拿来离线展示。密码比较是 SHA-256 + 常量时间（`state::ct_eq`，
`panel_password_is_stored_protected_and_checked_in_constant_time`、`ct_eq_compares_without_short_circuiting`）。

### 3.20 `Error-Code 102` 是"你已经在线了"，不是失败

我们的客户端从不发 `term`（登出），所以网关会按会话超时（实测约 187 秒）自己过期。
在这个窗口内重启 daemon，登录会被门户用 `Error-Code 102` 拒绝——链路是通的，只是
不允许第二条会话。早期版本把它当成失败，日志里刷 `login failed: … Error-Code 102`，
还会按退避重试，看起来像账号出了问题。

现在 `cdc.rs` 把 102 包成 `Error::AlreadyOnline`，worker 收到后按“链路是否真的能上网”
给出两种说法（`ALREADY_ONLINE_OFFLINE` / `ALREADY_ONLINE_OFFLINE_BOUND`），
措辞里明确“网关仍然把这个终端绑在另一个账号上，对方一登录就立刻生效，否则大约三分钟后
绑定过期”。排查口诀：**看到 102 先看能不能上网**，能上网就什么都不用做。

顺带一个同源的坑：迁移旧配置时保留了 `ui_addr=127.0.0.1:8765`，于是升级上来的机器
面板只监听回环，而新装的是 `0.0.0.0:8765`。现在迁移会丢弃这个旧值
（`load_drops_the_legacy_loopback_panel_address`）；机器级安装还会加一条 TCP 8765 的入站
防火墙规则，否则端口开着、LAN 也连不上。

### 3.21 面板登录态是“两次提问”

`GET /api/session` 一次回答三件事：`authenticated`（有有效 cookie）、`needs_setup`
（还没设过密码）、`localhost`（请求来自本机）。前端按这个三元组决定首屏：
已登录 → 面板；未设密码且在本机 → 首次设置表单；未设密码且非本机 → 只读提示；
设过密码但没登录 → 登录表单。**不要在服务端把首屏逻辑写死成重定向**，面板是单页，
重定向会把用户甩到一个不存在的路径上。

### 3.22 可达不等于同在

“能连上控制器”曾被当成“在校园网里”，于是插着手机热点也显示已接入。控制器是公网主机，
从任何地方都能连上；唯一能回答“这块网卡是否在校园网段内”的证据是**终端地址**——由 AC 分配，
只在它拦到你的时候才会出现，或由一次成功登录换回来。

所以判定拆成三件事：`known`（这个判断有没有依据）、`campus`（在不在 /16 里）、
`reachable`（弱证据：TCP 能连上）。对外表达时必须三态：`yes` / `no` / `?`；
把 `?` 画成 `no` 会造成同样的错误（2.2.7 就干过），画成 `yes` 就是这一条。
`campus_verdict_does_not_call_reachability_campus` 与
`campus_verdict_does_not_call_an_unredirected_answer_not_campus` 两个测试盯着。

顺带一条性能纪律：这个判定被面板每秒轮询，任何“顺手做个 HTTP 探测”的念头都要先算账——
把跳转探测塞进判定里，最坏情况是每个网卡 24 秒。现在的做法是：只有拿到跳转参数才做，
且 `1200 ms` 超时封顶。

### 3.23 旗标解析了不等于参数生效

`instance set --wlanacip 1.2.3.4` 曾经什么都不做：解析器把值写进 `patch.wlanacip`，
却没有在 `State::update` 的“被 claim 的字段”里生效（实现是 `Option`：`None` 表示不改），
于是一条看似成功的命令静默无效，日志里还会打印“请用这条命令钉住地址”的提示。

两条防线：给每个新旗标配一条 `update_*` 级测试（断言写进去了，且别的字段没被清掉，
例如 `update_keeps_unset_fields`、`update_stores_the_terminal_addresses`）；
以及在“我们建议用户做什么”和“那条命令真的做了什么”之间做一次端到端验证，别只信解析。

### 3.24 空主机名不是协议问题

`no Host in request URL` 这个错误见过两次，两次都不是服务器的问题，而是我们自己拼出了一个空主机：

- `cdc_server` 为空时，`"http://" + "" + "/ticket.cgi"` 就是 `http:///ticket.cgi`；
- 模板里少写一段也是同样的症状（`http://%s:7001` 传空值）。

所以**先看地址，再看报文**。现在的做法是：`discover_portal_with` 在 `cdc_server` 为空时用
内置候选列表（`121.8.177.212:7001`、`14.146.227.141:7001`）逐个做 TCP 探测，
而且**必须用实例的源地址去连**（`bind_probe(local_ip, …)`）——否则多上行机器上会随便挑
一条默认路由，探到的“通”不代表这条上行能用。探测全失败就明确报
`cannot determine the cdc server address; set "cdc_server" in the instance …`，
不要再让 URL 层替我们报错。`CdcClient` 也加了一道空 `server` 的拦截
（`cdc_client_refuses_an_empty_server`）。

顺带记住另一条：早期版本会从官方客户端的 `ConnectSetting.ini` 抄服务器地址，所以这条路径在
Windows 上一直“碰巧能用”，迁到 Linux 才暴露。**现在这个文件完全不读了**（见 §3.25）。

### 3.25 不要读别的程序的配置文件

早期版本从官方客户端的 `Config\\ConnectSetting.ini` 抄 `wlanacip`、`wlanuserip`、服务器地址。
它省事，但那是别人的运行时状态：值可能是过期的（本机那份里还留着旧网卡的 MAC），
而且读它本身就越界了。现在三条来源全部落到我们自己手里：实例配置
（`--wlanacip` / `--wlanuserip` / `--cdc-server` / `--portal-url`）、未认证跳转 URL、
登录响应里的 `wlanuserip`。拿不到就诚实地报“未知”，并让第一次登录把它学回来
（`mgr.learn_terminal`）。

### 3.26 IV 写错要多块载荷才看得出来

双 AES 的解密层一度用全零 IV。单块回复照常解析，因为坏掉的那一块恰好是填充；
只有回复长过两块时，开头的 32 字节——也就是 `<response>` 的起点——才变成乱码。表现是
`portal returned Error-Code 0: <乱码></ticket><expire>…</expire></response>`：尾部完全正常，头部全坏。

两条可复用结论：

- 加解密回环测试必须至少覆盖**多块**明文（三段长度不同的 XML 就够），单块向量抓不到 IV 错误
  （`ciphers_round_trip_long_payloads` 就是为此写的）；
- 报错里出现“半截正确的 XML”时，先怀疑 IV/偏移这类**逐块传播**的错误，而不是编码或哈希。

顺带说明为什么这件事藏了这么久：请求方向（加密）一直是对的，服务器照常接受并回 200，
只有我们自己解不开响应；而真门户那次“AES 取票成功”其实是正则在一段乱码里恰好匹配到
32 个 hex 字符。

### 3.27 换一个 client-id 连握手都过不去

终端在会话存活期间是绑在**那个会话的 client-id** 上的。实测同一台机器：

```
随机 client-id      -> ticket.cgi 回 Error-Code 12（不给算法模块）
会话持有者的 id     -> 握手成功、正常发票
```

所以“断开”只有一个合法做法：用**自己的** id 和票去 term。没票时另起一个客户端取新票再 term，
终止的是一条不存在的会话——面板显示成功、网络照旧，这就是 2.2.16 以前的假成功。
2.2.18 起没有自己的票就直说（`ERR_NO_OWN_SESSION`）：

> the gateway still holds a session for this terminal and it expires about three
> minutes after the other client stopped

同一道理也解释了“新实例为什么顶不掉旧会话”：它连握手都拿不到算法分配，门户根本没给它建立
会话的机会。（曾经观察到“顶掉”官方客户端，是那次官方客户端停在确认框、尚无活跃会话，
我们属于“创建”而不是“顶替”。）Rust 版对应 `Error::TerminalBound`
（`handshake_reports_a_terminal_that_belongs_to_another_session`）。

### 3.28 票据属于“发起会话的那个 client-id”

同一台终端、同一时刻，用两个不同的 `client-id` 去 `ticket.cgi` 取票，会拿到**两张不同的票据**：

```
client A ticket=9c1b27696d2cbece148fd88978467a4a
client B ticket=38d37ed61c338fa6d47d1c58f610ff3c
```

而 `term.cgi` 只认真实会话那张票。由此推出两条容易踩错的结论：

- 断开一个会话，必须用**创建它时那张票 + 那个 client-id**，随手新建一个客户端去取票再 term，
  终止的是另一条（不存在的）会话，网关照旧留着你的；
- 票据**不进状态文件**（2.2.19 起回退了这个做法）。理由：进程只要能被礼貌地停掉，
  退出时就会自己 term；把票据写盘反而多了一份长期凭据，还得处理“文件还在、会话早没了”的失效票。
  代价是**硬杀**（`taskkill /f`、断电、蓝屏）之后没有人能替你 term，只能等网关约三分钟超时——
  所以安装/升级/卸载脚本都先调 `esurfing-uplink stop`，再 `taskkill` 兜底。

判断依据也在日志里：`portal issued ticket` 后面跟的 `client-id` 就是这张票的归属者。

### 3.29 长驻进程要能被“礼貌地”停掉，否则会话没人收尸

我们这类守护进程的退出路径必须分两类对待：

| 方式 | 能不能做清理 |
|---|---|
| `esurfing-uplink stop`（面板 `POST /api/shutdown`） | 能，退出前逐个 term |
| Ctrl+C / Ctrl+Break（同一控制台） | 能，同上 |
| `systemctl stop` / SIGTERM | 能，同上 |
| `taskkill /f`、`schtasks /end`、断电 | **不能**，进程被直接干掉 |

Windows 上 `TerminateProcess` 没有回调；`schtasks /end` 走的就是它。所以：

- 所有“停掉服务再换文件”的脚本（`install.cmd`、`upgrade.cmd`、`uninstall.cmd`）都先调
  `stop`，等两三秒再 `taskkill` 兜底；
- 退出时 term 要**并发 + 超时**（每实例一次网络往返；`Manager::shutdown` 给 8 秒总预算
  `terminate_workers(&ws, Duration::from_secs(8))`），否则一个卡住的实例会让整个退出流程吊死；
- 别把清理逻辑挂在析构上：进程被硬杀时析构也不执行，只有信号路径才可靠
  （`support::install_signal_handler`）。

### 3.30 拔网线不是登录失败，热更新要比整份配置

两件在 Windows 上真的踩到的事：

**一、网卡消失是一个状态，不是一个错误。** `netif::list()` 只返回“有 IPv4 的可用网卡”，
所以“网卡被拔了”和“网卡在但还没拿到地址”在它眼里一模一样。要分开，必须再用
`netif::present(name, mac)` 查全部网卡（含 down 的）：

| 情况 | 判定 | 正确的反应 |
|---|---|---|
| 网卡不存在（拔线、禁用、USB 拔掉） | `Error::AdapterGone` | 记一条“等它回来”，每 2 秒重试 |
| 网卡在、没有地址 | `missing_pinned` / `describe_pin` | 按错误退避，正常重试 |
| 有地址但不在校园网段 | `describe_campus_error` | 不登录，等人修网络 |

用错误退避（1s→30s 递增）去等一根网线是错的：插回去之后要等半分钟才恢复，
面板看起来像坏了。另外**不要**把这种情况显示成“登录失败”——账号没问题，是物理层没了。

**二、热更新要比较整份配置。** 一开始 `reconcile()` 只比较账号、密码、名字、网卡四个字段，
于是改 `cdc_server` / `wlanacip` / `check_net_url` 不会触发重新认证。我因此踩过一次：
测试配置把 `cdc_server` 指到本地假门户，进程却还在用旧值连真门户，用占位账号真的登录成功了一次。
现在用 `Config` 的相等比较（`manager::config_changed(a, b)`），任何字段变化都重新认证。

### 3.31 本地假门户是唯一能测“断网/102/断开”的办法

本机的上行就是被测链路：真去断开、真去等票据被拒，会把自己的 API 连接一起打掉。
`tools/dev/` 下有两个 Python 假服务，端口都在回环上，碰不到校园网一个字节：

```sh
python -u tools/dev/mock_portal.py 18080            # 假门户：登录页 + 未认证跳转
curl -s 127.0.0.1:18080/__state                     # 看 attempts / seen / cookie
python -u tools/dev/ui-mock.py --port 8899          # 假面板后端（admin / esurfing-uplink）
```

要点：

- `mock_portal.py` 的第一个参数是端口（默认 18080），第二个参数可选一张验证码图片；
  `/__state` 是它自己的观测端点，联调时先看 `attempts` 是不是 0——0 说明请求**没有打到**假门户，
  很可能程序用的还是配置里缓存的 `portal_url`（把 `portal_url` / `wlanuserip` / `wlanacip`
  删掉再试）。
- `ui-mock.py` 用来单独调前端：`--fail` 让接口报错，`--no-password` 模拟“还没设密码”，
  `--root` 指定静态资源目录。
- 每个用例都换一个新的状态文件目录（也就换了配置、日志与锁名），测完 `rm -rf`。
- 在线态下“登录返回成功”不代表认证成功，必须以 `generate_204` 复核为准。

### 3.32 自洽的往返测试证明不了协议正确

`encrypt` 和 `decrypt` 用同一份错误实现，往返测试永远通过。TEA-ECB 就这样把三层 key 的顺序
写反了（ECB 是 `k[0]→k[1]→k[2]`，CBC 才是 `k[2]→k[1]→k[0]`），自测全绿、真服务器对每次请求都回
`Error-Code 1 with an empty body`。

- 对称加密要有**固定向量**：从厂商实现（`re/oss/esc__tea_triple_ecb.c`）导出一两条密文钉进测试，
  顺序错了立刻红（`tea_triple_ecb_matches_the_reference_vectors`）。
  只做 round trip 等于没测。
- 另一条教训：把失败归因到最省事的解释会掩盖 bug。当时看到 `Error-Code 1` 就猜“终端已有会话”，
  于是把它映射成“已在线”——真正的密文错误就这样被藏了两个版本，还让在线链路显示成已登录。
  错误码的含义必须由**协议文档或实测**确认，不能由“听起来合理”决定。
- 最重要的回归是 `cdc_encrypted_flow`：假门户发一个 ZSM 帧分配算法，然后验证客户端
  （1）真的解开了请求，（2）在**十六进制密文**上重算了 `CDC-Checksum`，（3）用的是被分配的
  那个 Algo-ID。早期的假阳性是“登录成功但根本没碰过门户”。

### 3.33 别把“Windows 上能拿到的东西”当成普遍前提

`wlanacip`（BRAS/AC 地址）和 `wlanuserip` 早期是从官方客户端的 `ConnectSetting.ini`
里抄来的——那是 Windows 专用安装器的副产物（**现已彻底移除**，见 §3.25）。Linux 上不存在
这个文件，于是：

- `discover_portal_with` 把“拿不到 wlanacip”当成致命错误，Linux 直接无法登录；
- 面板的网卡列表用“参考网段”判断校园网，取不到就一律判定“不在校园网”，
  用户看到的是“探测不到校园网”，实际上只是没有参考地址。

两条修法值得记住：

1. **先问这个参数到底进不进协议**。cdc 的 ticket 报文里只有 `ipv4`/`mac`/`gwip`，
   `wlanacip` 只出现在 URL query 里，服务器按源 IP 识别终端。所以它是可选的，
   缺失不该阻断登录。
2. **“未知”和“否”必须分开表达**。`campus=false` 会让界面给出错误结论；用
   `known=false` 表示未知，并把判定依据（参考地址）写进日志。

排查顺序：`esurfing-uplink status` 看每个实例的 `campus` 行，
`esurfing-uplink iface list` 看每块网卡的 `campus` 列（`yes`/`no`/`?`/`?*`）。

### 3.34 没有跳转，不等于“不在校园网”

`portal::probe_campus_redirect` 的跳转探测是为了在没有终端地址时补出 `wlanuserip`/`wlanacip`
（官方 `JudgeCampusNet` 就是这么干的）。但它有一个必须写进代码的陷阱：

- 旧会话还没过期时（Windows 上刚切到 Linux、网关 187 秒余温、另一台机器仍在保活），
  访问检测地址会直接 200，**没有任何跳转**。
- 如果把“没跳转”当成 `campus=false`，面板会在明明能上网的时候报“不在校园网段”，
  用户会以为客户端坏了。

所以 `campus_verdict_with_redirect` 只在**拿到跳转参数**时才说 `campus=true, source=redirect`；
没跳转一律 `known=false`，只保留 `reachable`。判断“要不要登录”时也不靠它：真正的开关是
`probe_internet()`——能上网就不用登录，断网才登。

同类错误的另一个版本是 §3.22（可达 ≠ 同在）：两处都是**把弱证据当结论**。

### 3.35 锁定必须真的锁住，而且不能只靠“默认路由”

给双网卡做多路上行时踩到的三点：

1. **回退会毁掉语义。** 第一版锁定后仍是“找不到就挑第一块可用网卡”，在双线机器上
   等于随机选线，门户会把终端重绑到另一条链路上。现在锁定时只报告原因，不回退
   （`support::campus_link` 里 `filter_pinned` 之后的空列表直接转成 `describe_pin` 错误）。
2. **单实例锁当时按 profile 分。** 两路上行需要两个 daemon 时，一个全局互斥会把
   第二个直接挡掉，所以改成按配置文件路径派生锁名（默认 profile 保留旧名字）。2.2.0 换成
   一个 daemon 管多个实例后，锁又回到“一份状态文件一把”，多路能力下沉到实例层（见 §3.18）。
3. **169.254.x 不是可用路由。** DHCP 还没回来时网卡会拿到 APIPA 地址，`status`
   的 `default` 行会显示它，看起来像“有网”。现在 `usable_ipv4` 直接判定为尚无可用路由
   （`usable_ipv4_rejects_the_placeholders`）。

调试手势：`esurfing-uplink iface list`（`*` 标出被实例占用的那块）、`esurfing-uplink status`
（`campus` / `adapter` 分行看，`campus` 行给出实际使用的 ip/mac/gw）。

### 3.36 探针频率决定“多久才知道网断了”

keepalive 只证明**校园网控制器还记得我们**；上行到公网断了它照样成功。所以“外网
可不可达”唯一的信号是 `probe_internet()`，它的节流和在线时的空闲等待叠加，最坏要一分钟
面板才翻成“不可达”——用户的原话是“等了很久才知道外网断了”。

现在两者都由 `probe_interval_sec` 决定（默认 10，范围 2..300，`cfg` 加载时会夹紧）：
在线等待取 `min(interval*3, probe_gap)`，探针节流取 `probe_gap()`。改这个常数时注意两点：

- 最小值别低于 2 秒：探针本身是流量，双上行机器上乘以实例数；
- `watch_delay` 的分支顺序要看住：不可达时仍然取 `min(5s, interval)`，因为那是
  “刚登录、想尽快翻成可达”的路径，不该被新常数拖慢。

### 3.37 改了实例配置必须先把旧会话结掉

`reconcile()` 发现配置变了，第一版只做 `drop_session(); kick()`——内存清干净了，
但门户那边的会话还挂着。于是新配置发起登录，门户对同一终端回 `Error-Code 102`
（“你已经在线了”），面板看起来“改了没生效”，账号/服务器根本没换。

正确顺序是：**用旧会话自己的票据 `term` 掉，再重新登录**。票据属于创建它的
client-id，所以只有旧 worker 手上那张能终结旧会话；用新配置新客户端取的新票只能
终结一条不存在的会话（见 §3.28）。落地成 `Worker::reload_after_config_change()`：
同步清状态（`logged_in` / `gateway` / `internet_at` / `last_attempt`，让节流不拦第一次尝试），
把 `term` 丢进后台线程（watch 循环不能被门户拖住），然后 `kick()`。

日志应该成对出现：

```
[wan1] instance settings changed; re-authenticating
[wan1] ended the old session; signing in again with the new settings
[wan1] portal accepted the login (keep every 5s)
```

如果只看到第一条，说明当时没有自己的会话（`no session of our own was open; signing in
with the new settings`），或者 term 失败（`could not end the old session: …`）。

---

## 4. 改动流程（照做即可）

1. `git switch -c fix/<topic>`；
2. 改代码；
3. `cargo fmt --all`；
4. `cargo clippy --workspace --all-targets -- -D warnings`（CI 门禁就是 `-D warnings`，本地别放过）；
5. `cargo test --workspace`（涉及网络逻辑的测试全部用本地假服务，**不碰真实校园网**）；
6. 需要回归真机时，用**假账号**或 `tools/dev/mock_portal.py`；
7. `./scripts/build.sh --strict`（fmt + clippy + test + release 构建），再 `./scripts/package.sh`，
   然后跑 §3.8 的凭据扫描；
8. 更新 `CHANGELOG.md`（新增/修复/变更/破坏性变更分开写）与相关文档
   （`README.md`、`README.zh-CN.md`、`docs/` 下同主题的那一篇）；
9. 提交：`fix(scope): …` / `feat(scope): …`，正文写清现象与根因；
10. 需要就地部署时，把 `../esurfing-uplink-<version>/` 里的归档解到分发目录——安装脚本、
    配置样例和文档都在同一个包里，不要只拷 exe。

**红线**：不要用真实账号做“试探性”认证/登出；不要停官方服务；不要在
未确认能自救时断开当前网络（否则会话失效、后续排查全部失联）。

---

## 5. 常见改动落点

### 5.1 新增/修改认证通道

| 步骤 | 文件 |
|---|---|
| 定义实现 | `crates/esurfing-uplink-core/src/portal/cdc.rs`（当前唯一通道）暴露 `handshake` / `get_ticket` / `login` / `keep` / `term` |
| 守护接线 | `crates/esurfing-uplink/src/worker.rs` 的 `login()`；成功后再 `probe_internet(true)` 复核连通性 |
| 配置校验 | `crates/esurfing-uplink-core/src/cfg.rs`、`config.sample.json`、两份 README |
| 测试 | `crates/esurfing-uplink-core/src/portal/*.rs` 的 `#[cfg(test)]` 模块用本地假服务；worker 侧用替身函数避免真网络 |

> 1.5.0 删掉了网页门户（验证码 + RSA）与官方控制管道两条备用通道：前者对本校园账号
> 返回 `13018000`（限定客户端拨号方式），后者要求官方客户端以管理员身份在跑。
> 代码里**不留**可切换的通道开关，配置里也没有 `mode` 字段了。

### 5.2 修改报文/算法（cdc）

- 加解密只在 `crates/esurfing-uplink-core/src/portal/crypto.rs`，算法表在
  `crates/esurfing-uplink-core/src/portal/keytable.rs`（自动生成，勿手改）；
- 改完必须补/跑 `tea_triple_cbc_round_trip`、`tea_triple_ecb_matches_the_reference_vectors`、
  `ciphers_round_trip_long_payloads`、`every_key_and_iv_fits_its_family`、`cdc_encrypted_flow`；
- 手工核对密文时记住：**大写 hex**，`CDC-Checksum = UPPER(MD5(hexBody))`（作用在密文上），
  TEA 解密时 `s` 是从 `0xC6EF3720` 递减（写成 `s -= 0x61C88647` 才是对的，写反会得到
  「自洽但错误」的结果）。

### 5.3 改控制面板

- 页面不是字符串常量：`web/index.html`、`web/app.css`、`web/app.js` 由
  `crates/esurfing-uplink-core/src/web.rs` 的 `include_str!` 打进二进制，
  `crates/esurfing-uplink/src/ui.rs` 只负责路由和 `/api/*` handler；改完静态文件必须重新编译并硬刷新
  （§3.18 第 4 点）；
- 状态字段由 worker 的 `view()` / `idle_view()` 产出、`Manager` 汇总成快照再序列化：
  加字段要同时改这些和 `web/app.js` 的渲染；
- 新动作：加 `/api/xxx` handler，页面按钮调用；有可能触发登录的动作必须考虑节流
  （§3.12）；删除实例要走状态层（让 `reconcile()` 看见），不要只改内存。

---

## 6. 调试手法

| 想确认 | 命令/方法 |
|---|---|
| 配置里到底存了什么 | `esurfing-uplink doctor`（只读，不会改网络） |
| 卡在哪一步 | `Get-Content C:\\ProgramData\\esurfing-uplink\\esurfing-uplink.log -Tail 40` |
| 现在的状态快照 | 面板 `/api/diag?download=1`（含网卡、探测、日志尾部） |
| 门户/AC 参数 | 面板 `/api/state` 的 `instance`、`portal`、`cdc`、`ip` 字段 |
| 门户是否能发现 | `esurfing-uplink doctor` 的 `portal … discovered in Nms` 一行 |
| 网卡归属与校园网判定 | `esurfing-uplink iface list`（`*` = 已被实例占用，`campus` 列 `yes`/`no`/`?`/`?*`） |
| 速率是否真的在动 | `esurfing-uplink status` 的吞吐行，或面板曲线；配合 §3.16 的 `curl` 造负载 |
| 假门户联调 | `python -u tools/dev/mock_portal.py 18080`，然后 `curl 127.0.0.1:18080/__state` 看 `attempts`、`seen`、`cookie` |
| 只调前端 | `python -u tools/dev/ui-mock.py --port 8899`（`admin` / `esurfing-uplink`） |
| 编译/测试失败 | `cargo test --workspace <名字> -- --nocapture`；`cargo clippy --workspace --all-targets` |

> ⚠️ 假门户联调时，`attempts: 0` 说明请求**没有打到假门户**——很可能程序用了
> 缓存的 `portal_url`，把配置里 `portal_url`/`wlanuserip`/`wlanacip` 删掉再试。
> 在线态下 `resultCode 0` 不代表认证成功，必须以 `generate_204` 复核为准。

---

## 7. 故障速查

| 日志里出现 | 含义 | 处置 |
|---|---|---|
| `no default route found` / `interface … has no IPv4 address` | 开机瞬间还没默认路由 | 自动重试；持续出现则查网卡/驱动 |
| `another daemon is already running; exiting` | 单实例触发 | 正常；用 `esurfing-uplink status` 看活着的那个。若是 `supervise` 在循环重试，先 `esurfing-uplink stop`（§3.10） |
| `the portal refused this account although the internet is not reachable: …` | 门户 102：终端被别的会话占着 | 等约三分钟，或让持有终端的账号登录一次（§3.20） |
| `no session of our own was open; signing in with the new settings` | 改配置时旧会话已经不在了 | 正常；本次会直接用新配置登录 |
| `cannot determine the cdc server address; set "cdc_server" in the instance …` | 候选地址全部探测失败 | 检查是否在校园网内，或在实例里显式指定 `cdc_server` |
| `portal returned Error-Code 1 with an empty body` | cdc 报文被拒（旧版本会误判成功） | 已修；若复现说明加密/算法不匹配（§3.32） |
| `the locked adapter is not present: …` | 锁定的网卡被拔掉/禁用 | 插回或 `instance set <id> --iface <name>` 重新指定（§3.30） |
| `too many failed sign-ins` / 面板 401 | 面板密码错误或会话过期 | 会话过期就重新登录；密码错有 2 分钟封禁 |

---

## 8. 已知限制

- **Linux / macOS / FreeBSD 未在真机验证**：二进制交叉编译通过、逻辑与 Windows 共用，
  但网关行为、开机时序、`systemd` 单元与 launchd plist 只做过语法与流程检查。
- **单通道**：1.5.0 起只有 cdc。历史上的网页门户（验证码 + RSA，会话约 3 分钟且无
  keepalive）与官方控制管道（`PortalConnect`，需官方客户端以管理员在跑）已移除，
  相关源码与文档保留在 `re/` 与 `docs/REVERSE-ENGINEERING.md` 里，供换校复用时参考。
- **算法池有未收录的 id**：算法由服务器按 client-id 从池里分配，池里存在本工具
  密钥表未收录的 id——遇到就换 client-id 重新握手（代码已自动处理，最多 16 次，
  `HANDSHAKE_ATTEMPTS`）。
- **票据不落盘**：进程被硬杀时没有人替你 `term`，只能等网关约三分钟超时（§3.11、§3.28）。

---

## 9. 版本与记录规范

- 版本号只改 `crates/esurfing-uplink/src/cli.rs` 的 `VERSION`，构建脚本从那里解析文件名；
- `CHANGELOG.md` 按版本倒序，小节内用「新增 / 修复 / 变更 / 破坏性变更」分组；
- 每个修复在提交正文里写：**现象 → 根因 → 修法 → 验证方式**，别只写「fix bug」；
- 文档里的数字（sha256、字节数、会话余温秒数）必须来自当次实测，不要凭记忆填。