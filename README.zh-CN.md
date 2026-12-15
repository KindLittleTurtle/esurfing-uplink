# EsurfingUplink

**一个常驻进程，让一台机器长期在线于中国电信校园网门户之后。**

校园网通常把门户放在出口前面：打开任意网页被重定向，用宽带账号（手机号）登录，
网关就放行这台终端，只要会话还在保活。本项目把这件事做成无人值守的服务，
同时管理多张网卡、每张网卡一个账号，各自握手、登录、保活，并带一个网页控制面板。

English documentation: [README.md](README.md)。

## 支持范围

实现的协议就是官方 **ESurfing（天翼校园）** 客户端所用的那一套：
`/ticket.cgi` 握手与取票、`/auth.cgi` 认证、一个保活地址和一个注销地址，
请求体用门户在握手时公布的算法（`Algo-ID`）加密。内置密钥表覆盖三类算法、
64 个可用标识：改写版 TEA 的 CBC 与 ECB，以及 double AES-128-CBC。

支持：

- 同族中国电信校园门户，且账号能被门户接受
- 一网卡一实例，一台机器多实例
- Windows / Linux / macOS / FreeBSD，amd64、arm64、arm、386

不支持：

- 其他厂商门户（Dr.COM、锐捷、深信服、华为）——协议不同
- 未实现的算法族（ZUC、SM4、SNOW3G、3DES）

## 安装

Windows（发布包 zip）：

```bat
install.cmd            :: 当前用户，装到 %LOCALAPPDATA%\EsurfingUplink，登录后自启
install.cmd /system    :: 整机安装，%ProgramFiles%，SYSTEM 计划任务
```

整机安装或以管理员身份升级后，计划任务允许电池供电时启动和继续运行，取消运行时限。
如果监护进程本身失败，默认每分钟重试一次，最多三次。已有的重试策略会保留。
旧版整机安装也可以在解压目录用管理员终端运行
`cscript //nologo _task-settings.vbs /apply`，只更新已有任务的设置，不启动客户端。

如果已禁用开机任务，普通升级会在停止客户端前退出。需要手动启动时，在解压目录执行
`upgrade.cmd /no-start`，升级完成后运行 `esurfing-uplink ui`。升级会断开当前会话，
并保留任务的禁用状态。自动重启时，脚本会用 `status --check-panel` 确认新版面板已响应。

Linux（发布包 tar.gz）：

```sh
sudo sh ./install-linux.sh
```

macOS 与 FreeBSD：`sudo sh ./install-macos.sh` 或 `sudo sh ./install-freebsd.sh`，
它们会放好二进制、建立配置并启动服务（`launchd` / `daemon(8)`）。想手工装也可以，
发布包里的 `*.plist` / `*.rc` 样例仍然保留。

## 首次运行

一个实例 = 一张网卡 + 一个从它登录的账号：

```sh
esurfing-uplink instance add --name "WAN 1" --iface "以太网" --account 13800000000 --password-stdin
esurfing-uplink status
```

学校信息（`school_id`、`domain`、`area`）和终端地址（`wlanuserip`、`wlanacip`、
接入控制器名）都会在首次登录成功时从门户自己的重定向里读出并存盘，因此
不需要手填任何与学校相关的内容。密码在 Windows 上用 DPAPI 加密，绝不回显。

然后打开面板，或先设置面板密码：

```sh
esurfing-uplink panel setpass --user admin
```

## 命令

| 命令 | 作用 |
|---|---|
| `init` | 写一个空的状态文件 |
| `instance add \| set \| remove \| list` | 管理网卡与账号 |
| `login` / `logout` | 立即登录 / 结束自己的会话 |
| `status` | 守护进程看到的，或从文件读出的摘要 |
| `doctor` | 逐实例诊断：密码、网卡、门户、控制器 |
| `daemon` | 前台运行管理器和控制面板 |
| `supervise` | 守护进程退出就重启（自启项跑的就是它） |
| `stop` | 请求正在运行的守护进程停止 |
| `ui` | 用浏览器打开控制面板 |
| `iface` | 列出网卡，以及已知的校园网判定 |
| `panel show \| setpass` | 面板地址与凭据 |
| `path show \| add \| remove` | 把程序目录加入 `PATH` |
| `version` / `help` | |

`-config <文件>` 可以出现在命令行任意位置。

## 控制面板

默认 `http://127.0.0.1:8765/`（状态文件里的 `ui_addr`）。面板显示每个实例的状态、
网卡、账号、速率和最近一次错误，可以新增、编辑、启用、登录和退出。没设置面板密码时
只允许本机访问，第一次访问就是创建凭据。

## 配置

状态文件包含文件级键（`ui_addr`、`check_interval_sec`、`log_path`、`panel_user`、
`panel_password`）和实例列表。一个实例带 `id`、`name`、`enabled`、`username`、
`password`、`interface`、`interface_mac`、`wlanuserip`、`wlanacip`、`cdc_server`、
`portal_url`、`school_id`、`domain`、`area`、`keepalive_sec`、`probe_interval_sec`、
`probe_urls`、`check_net_url`。

默认值：检查间隔 20 秒，保活 60 秒，探测间隔 10 秒，面板监听 `0.0.0.0:8765`。
所有与学校相关的字段默认为空，靠登录时发现。

| 环境变量 | 含义 |
|---|---|
| `ESURFING_UPLINK_LOG` | 日志文件路径 |
| `ESURFING_UPLINK_BUILD_STAMP` | 构建时间戳，写进版本行 |

## 工作原理

`supervise` → `daemon` → 每个实例一个 worker。worker 按名字和 MAC 钉住自己的网卡，
找出门户与控制器的地址，握手取票，登录，按门户给的间隔保活，并探测外网以便发现
会话死了。失败分类处理：被拒绝等三十分钟，链路断了按间隔重试，网卡不见了就等它回来。
状态文件改动后守护进程一两秒内重载。

## 目录结构

```
crates/esurfing-uplink-core/   配置、状态、网卡、速率、门户协议
crates/esurfing-uplink/        命令行、管理器、worker、面板资源
web/                           面板的 html / css / js（编译进二进制，gzip 压缩）
scripts/                       构建、打包、安装、升级、卸载、服务脚本
docs/                          架构、协议、构建说明、验证记录
```

## 从源码编译

```sh
rustup toolchain install stable --profile minimal
# workspace 就在仓库根目录
cargo build --release
cargo test --workspace
./scripts/build.sh --strict    # fmt + clippy + 测试 + release
./scripts/package.sh           # 本机能链接的所有平台
```

交叉编译走 `cargo zigbuild`，需要 zig 在 `PATH` 里；macOS 还需要
`scripts/macos-framework-stub/` 里的框架存根。完整矩阵见 [docs/BUILD.md](docs/BUILD.md)。

## 下载

每个版本带十个归档：windows amd64/386/arm64、linux amd64/arm64/arm/386、
darwin amd64/arm64 和 freebsd amd64，以及 `SHA256SUMS.txt`。包内安装脚本在各平台一样。

## 安全说明

Windows 上密码用 DPAPI（机器级）加密后以 base64 存进状态文件；其他系统按原样存储。
面板是明文 HTTP：只监听回环，或放在能终止 TLS 的反向代理后面。守护进程以安装者身份运行，
整机安装时以 SYSTEM 运行。

## 卸载

Windows 用 `uninstall.cmd`（加 `/purge` 连状态一起删），Linux 用 `uninstall-linux.sh`，
macOS / FreeBSD 用 `uninstall-macos.sh` / `uninstall-freebsd.sh`。每个平台都有对应的
`upgrade` 脚本（`upgrade.cmd`、`upgrade-linux.sh`、`upgrade-macos.sh`、
`upgrade-freebsd.sh`）：它会先停服务、把旧二进制留成 `.old`、替换后重启。

## 参与贡献

`cargo fmt`、`cargo clippy --all-targets`、`cargo test --workspace` 必须干净。
协议观测比重构更有价值：如果门户的回答不一样，请说出它到底回答了什么。

## 许可证

MIT，见 [LICENSE](LICENSE)。

本项目是独立客户端，与中国电信没有隶属、赞助或支持关系。请只在你有权使用的网络上使用。