# 编译说明（Building from source）

`esurfing-uplink` 现在只有一个实现：仓库根目录的 Rust workspace。下面所有命令都在仓库根目录执行。

- `Cargo.toml` / `Cargo.lock` / `rust-toolchain.toml` 在根目录；
- 库代码在 `crates/esurfing-uplink-core`，可执行程序在 `crates/esurfing-uplink`；
- 控制面板的 `web/index.html`、`app.css`、`app.js` 仍在仓库根目录的 `web/` 里，用 `include_str!` 编进二进制。

## 1. 环境要求

| 项目 | 要求 | 说明 |
| --- | --- | --- |
| Rust | stable，`rust-version = "1.80"` | `rust-toolchain.toml` 把通道钉在 `stable`，装了 `rustup` 就自动对齐 |
| rustfmt / clippy | 必需 | `rustup component add rustfmt clippy`；`make fmt`、`make clippy`、`make check` 都依赖它们 |
| 链接器（Windows） | mingw-w64 gcc | 默认目标三元组 `x86_64-pc-windows-gnu`，不需要 Visual Studio / MSVC |
| 链接器（Linux） | `pkg-config` + OpenSSL 头文件 | native-tls 在 Linux 上走系统 OpenSSL，Debian/Ubuntu 装 `pkg-config libssl-dev`，Fedora 装 `openssl-devel` |
| 链接器（macOS / FreeBSD） | 系统自带 | macOS 用 Security.framework；FreeBSD 用 ports 里的 OpenSSL |
| 网络 | 仅首次构建 | 从 crates.io 拉依赖；之后有 `Cargo.lock` 锁定版本，可以离线重复构建 |

装工具链和检查环境：

```sh
rustup toolchain install stable --profile minimal
rustup component add rustfmt clippy
rustc -V          # rustc 1.8x.0
cargo -V
cargo fmt --version
cargo clippy -V
```

## 2. 最短路径

```sh
cargo build --release
```

产物是 `target/release/esurfing-uplink`（Windows 上是 `esurfing-uplink.exe`）。

日常用 `make`，它包了 `scripts/build.sh`，编出来的二进制带构建戳；`make check` 才是
格式 + lint + 测试的那道关卡：

```sh
make           # 构建 release（scripts/build.sh：先 verify-scripts.sh，再带构建戳编译）
make check     # fmt --check + clippy + test，不产出二进制
make test      # 只跑测试
make package   # 打发布包，见第 5 节
```

| 目标 | 作用 |
| --- | --- |
| `make` / `make all` | 构建 release，带构建戳；不跑检查与测试 |
| `make build` | 与 `make` 相同 |
| `make test` | `cargo test --workspace` |
| `make fmt` | `cargo fmt --all -- --check`，只检查不改文件 |
| `make clippy` | `cargo clippy --workspace --all-targets -- -D warnings` |
| `make check` | fmt + clippy + test，不产出二进制 |
| `make package` | 调用 `scripts/package.sh` 打发布包 |
| `make clean` | `cargo clean`，并清掉 `target/package/` 和上一轮的 `../esurfing-uplink-<version>` |

`scripts/build.sh` 的开关：

| 开关 | 作用 |
| --- | --- |
| （无） | 构建当前主机目标 |
| `--target <triple>` | 交叉编译到指定三元组，产物在 `target/<triple>/release/` |
| `--list-targets` | 列出脚本认识的十个目标 |
| `--check` | `cargo fmt --all -- --check` + `cargo clippy --workspace --all-targets -- -D warnings` |
| `--test` | `cargo test --workspace` |
| `--strict` | `--check` + `--test` + 构建 |

它每次开头都会先跑 `scripts/verify-scripts.sh`：`.cmd` / `.vbs` 必须是纯 ASCII（字节 < 127）加 CRLF、没有孤立的 LF，`*.sh` 必须过 `sh -n` 语法检查。脚本被改坏了就什么都不会编。

## 3. 手工编译与版本戳

```sh
cargo build --release
./target/release/esurfing-uplink version
# esurfing-uplink 2.2.24
```

发布用的二进制带构建戳，戳由环境变量传进去：

```sh
STAMP="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
ESURFING_UPLINK_BUILD_STAMP="$STAMP" cargo build --release
./target/release/esurfing-uplink version
# esurfing-uplink 2.2.24 (2026-06-01T14:25:25Z)
```

实现上 `crates/esurfing-uplink/src/cli.rs` 用的是 `option_env!("ESURFING_UPLINK_BUILD_STAMP")`：变量不存在、为空或等于 `dev` 时，`version` 只打印版本号；否则打印 `版本号 (戳)`。`scripts/build.sh` 和 `scripts/package.sh` 都会导出 UTC 时间戳，所以 `make` 出来的二进制一定带戳，手工 `cargo build` 则不带。

交叉编译要先把目标装上，再给它配链接器：

```sh
rustup target add x86_64-unknown-linux-gnu
cargo build --release --target x86_64-unknown-linux-gnu
# 产物：target/x86_64-unknown-linux-gnu/release/esurfing-uplink
```

缺链接器时 Rust 会明确报 `linker ... not found`，按 5.3 节的表装对应工具链即可。日常用 `./scripts/build.sh --target <triple>`，它替你把 `ESURFING_UPLINK_BUILD_STAMP` 和检查都设好。

## 4. 开发循环

```sh
cargo fmt --all                                          # 格式化
cargo clippy --workspace --all-targets -- -D warnings    # 警告即错误
cargo test --workspace                                   # 单元测试，全部离线
```

单跑一组测试：`cargo test -p esurfing-uplink-core cdc_ -- --nocapture`。一次跑完检查 + 测试 + 构建：`./scripts/build.sh --strict`。

测试不碰真网关，靠 `tools/dev/` 里的假服务器：

```sh
python -u tools/dev/mock_portal.py 18080   # 假校园门户；第二个参数可选，指向一张验证码图片
python -u tools/dev/ui-mock.py             # 假控制面板后端，127.0.0.1:8899，admin / esurfing-uplink
```

`mock_portal.py` 在 `/__state` 上暴露内部状态，方便断言程序到底发出了什么；`ui-mock.py` 支持 `--port`、`--fail`、`--no-password`、`--root`，用来复现面板的失败态、无密码态和自定义静态目录。

## 5. 发布打包

### 5.1 版本号只有一个来源

`crates/esurfing-uplink/src/cli.rs`：

```rust
pub const VERSION: &str = "2.2.24";
```

`Makefile` 和 `scripts/package.sh` 都用 `sed` 从这一行把版本号抠出来，别处不再存一份。改版本只改这一行；`README`、`docs/`、`CHANGELOG.md` 里的版本号是给人看的，要手工同步。

### 5.2 release profile

`Cargo.toml` 的 `[profile.release]`：

| 选项 | 值 | 原因 |
| --- | --- | --- |
| `opt-level` | `"s"` | 优先体积；这是网络转发工具，不是计算密集负载 |
| `lto` | `true` | 跨 crate 内联，把泛型与 `include_str!` 的间接层消化掉 |
| `codegen-units` | `1` | 配合 LTO，产物更小 |
| `panic` | `"abort"` | 不需要展开表，异常路径也更简单 |
| `strip` | `true` | 去掉符号与调试信息 |

调试构建（`cargo build`）不受影响，仍然是默认 profile。

### 5.3 目标与产物

十个平台全部出包。`scripts/package.sh` 里有一张十个目标的表，本机平台用 `cargo build --release`，其余九个用 `cargo-zigbuild`：它把 `cargo build --target <triple>` 交给 zig，而 zig 自带各目标的 libc，所以不需要交叉编译器、也不需要各系统的 SDK。

| 三元组 | 产物 | 构建方式 |
| --- | --- | --- |
| `x86_64-pc-windows-gnu` | `esurfing-uplink-<version>-windows-amd64.zip` | 本机 `cargo build`（mingw-w64） |
| `i686-pc-windows-gnu` | `esurfing-uplink-<version>-windows-386.zip` | `cargo zigbuild` |
| `aarch64-pc-windows-gnullvm` | `esurfing-uplink-<version>-windows-arm64.zip` | `cargo zigbuild` + `-C link-arg=-lunwind` |
| `x86_64-unknown-linux-gnu` | `esurfing-uplink-<version>-linux-amd64.tar.gz` | `cargo zigbuild` |
| `aarch64-unknown-linux-gnu` | `esurfing-uplink-<version>-linux-arm64.tar.gz` | `cargo zigbuild` |
| `armv7-unknown-linux-gnueabihf` | `esurfing-uplink-<version>-linux-arm.tar.gz` | `cargo zigbuild` |
| `i686-unknown-linux-gnu` | `esurfing-uplink-<version>-linux-386.tar.gz` | `cargo zigbuild` |
| `x86_64-apple-darwin` | `esurfing-uplink-<version>-darwin-amd64.tar.gz` | `cargo zigbuild` + CoreFoundation stub |
| `aarch64-apple-darwin` | `esurfing-uplink-<version>-darwin-arm64.tar.gz` | 同上 |
| `x86_64-unknown-freebsd` | `esurfing-uplink-<version>-freebsd-amd64.tar.gz` | `cargo zigbuild` |

四条与交叉编译有关的细节，都是踩过坑之后写下来的：

1. **装 zig 与 cargo-zigbuild**：`cargo install cargo-zigbuild --locked`，并把 zig 0.17 或更新的可执行文件放进 `PATH`（或用 `ESURFING_UPLINK_ZIG` 指过去）。脚本发现二者缺失时只把跨平台目标标成 `skipped`，本机平台照常出包。
2. **临时目录必须可写**：`TEMP` 常被服务上下文继承成只读位置，`ring` 的 cc-rs 会报 `Cannot create temporary file in C:\Windows\TEMP\: Permission denied`。脚本把 `TMP`/`TEMP` 指到 `target/package/tmp`，并把 zig 的两个缓存目录（`ZIG_GLOBAL_CACHE_DIR`、`ZIG_LOCAL_CACHE_DIR`）一并指到工作目录，免得去写 `%LOCALAPPDATA%`。
3. **`aarch64-pc-windows-gnullvm` 要 `-lunwind`**：gnullvm 目标按 MSVC 的 ABI 展开异常，zig 不自带那套 unwinder，不加就会在链接期报 `undefined symbol: _Unwind_Resume` / `_GCC_specific_handler`。脚本对该目标加 `RUSTFLAGS="-C link-arg=-lunwind"`，zig 会编出对应的 libunwind。
4. **macOS 需要 CoreFoundation 的链接描述**：std 会读时区，链接期要求 `-framework CoreFoundation`，而 zig 只带 `libSystem.tbd`。仓库里的 `scripts/macos-framework-stub/` 是这份 framework 的最小 `.tbd`（只列 std 用到的七个符号，`install-name` 指向 macOS 上真实存在的路径），脚本用 `-F` 指过去。目标机上用的仍然是系统自带的 CoreFoundation，包里不带任何 Apple 代码。不要图省事改成 `-Wl,-undefined,dynamic_lookup`，那会把真正缺符号的错误推到运行期。

规则是：能编就编，编不了就打印一行 `skipped: <原因>`，然后继续下一个目标，不会让整轮打包失败。产物统一落到仓库上一级的 `../esurfing-uplink-<version>/`，同级写一份 `SHA256SUMS.txt`。

**2.2.24 起十个平台都提供现成二进制**，都由同一条 `sh scripts/package.sh` 一次产出，`version` 里带同一个构建时间戳。

### 5.4 TLS 是纯 Rust 实现

`Cargo.toml` 里是 `ureq = { default-features = false, features = ["tls"] }`，也就是 rustls + webpki 根证书，证书库编译进二进制：

- 十个目标都不依赖系统 TLS（不需要 OpenSSL 头文件，也不依赖 SChannel/Security.framework）；
- 交叉编译因此不需要各平台的 TLS 开发包；
- 只支持 rustls 认可的协议参数（TLS 1.2/1.3、现代密码套件），这正是门户用的范围。

代价是多了一个含 C 源码的依赖 `ring`：它需要一个可写的临时目录（见 5.3 第 2 点），编出来之后运行期没有额外依赖。

### 5.5 包里有什么

每个压缩包里都是同一套文件：

| 内容 | 说明 |
| --- | --- |
| `esurfing-uplink` / `esurfing-uplink.exe` | 该目标的二进制 |
| `install.cmd`、`upgrade.cmd`、`uninstall.cmd`、`esurfing-uplink-launch.vbs`、`_shortcut.vbs`、`_task-settings.vbs` | 仅 Windows 包 |
| `install-linux.sh`、`uninstall-linux.sh` | 仅 Linux 包 |
| `esurfing-uplink.plist` | 仅 macOS 包（launchd） |
| `esurfing-uplink.rc` | 仅 FreeBSD 包（rc.d） |
| `README.md`、`README.zh-CN.md` | 两份说明书 |
| `CHANGELOG.md`、`LICENSE` | 变更记录与 MIT 许可证 |
| `config.sample.json` | 配置样例 |
| `docs/` | 整个文档目录（含 `BUILD.md`、`PROTOCOL.md` 等） |

`SHA256SUMS.txt` 不放进包里：它写在包外面，与所有归档同级（`../esurfing-uplink-<version>/SHA256SUMS.txt`），一行一个归档的 SHA-256，校验下载完整性不需要 clone 仓库。

安装脚本是从仓库原样复制进去的（字节级一致），不是打包时另写一份；`scripts/verify-scripts.sh` 在打包前保证它们仍是 ASCII + CRLF。Windows 包用 `zip(1)` 打包，没有 `zip` 的环境退回 `pwsh -Command Compress-Archive`；其他平台是 `tar.gz`。

打完可以快速体检一遍，确认包里没有把真实账号带出去（只对 zip 有效）：

```sh
python - <<'PY'
import zipfile
z = zipfile.ZipFile("../esurfing-uplink-2.2.24-windows-amd64.zip")
for n in z.namelist():
    b = z.read(n)
    if n.endswith("config.json"):
        print("unexpected config.json:", n)
    for needle in (b'"password"', b'"username"'):
        if needle in b:
            print("check", n, needle)
print(len(z.namelist()), "entries")
PY
```

### 5.6 Linux 脚本的可执行位

`tar` 会保留文件模式，包里的 `install-linux.sh` / `uninstall-linux.sh` 本来就是可执行位。解压后如果权限丢了（比如经过某些下载器），直接 `sudo sh ./install-linux.sh` 也能跑。

### 5.7 Windows 安装脚本一览

| 脚本 | 用途 | 常用参数 |
| --- | --- | --- |
| `install.cmd` | 安装 | 不带参数：装到当前用户的 `%LOCALAPPDATA%`，加开机启动快捷方式；`/system`：装到 `%ProgramFiles%` 并注册 SYSTEM 计划任务；`/quiet`：不交互；`/no-start`：装完不启动 |
| `upgrade.cmd` | 原地升级，自动重启前先检查任务是否允许启动，重启后验证面板构建版本 | `/dry-run` 仅预览，`/no-start` 停止并升级后留给用户手动启动 |
| `uninstall.cmd` | 卸载 | `/dry-run`、`/purge`（连配置和日志一起删）、`/yes`（跳过确认） |
| `esurfing-uplink-launch.vbs` | 当前用户的启动快捷方式通过它无窗口启动，SYSTEM 任务直接运行 `supervise` | — |
| `_shortcut.vbs` | 生成 `.lnk` 快捷方式，由 `install.cmd` 调用 | — |
| `_task-settings.vbs` | 配置整机任务的电池、时限和失败重试策略，安装和升级时调用 | `/apply` 更新现有任务，`/check-start` 只读检查能否启动，`/test` 在内存中验证示例任务 |

脚本认这些环境变量，自动化部署时可以预置：

| 变量 | 作用 |
| --- | --- |
| `ESURFING_UPLINK_DEST` | 安装目录 |
| `ESURFING_UPLINK_CFG` | 配置文件路径，默认 `%ProgramData%` 下的 `esurfing-uplink` 目录 |
| `ESURFING_UPLINK_STARTUP` | 是否创建开机启动项 |
| `ESURFING_UPLINK_NO_START` | 装完不自动启动 |

提权只弹一次：脚本先试一次自我抬升，用一份临时 helper 以管理员身份重跑自己并带上 `ESURFING_UPLINK_ELEVATED=1`，真正的安装逻辑在提权后的进程里完成，不会再弹第二次 UAC。全部是 `.cmd` / `.vbs`，没有 `.ps1`，所以不受 PowerShell 执行策略影响。

### 5.8 控制面板资源（`web/`）

`crates/esurfing-uplink-core/src/web.rs` 里：

```rust
pub const INDEX_HTML: &str = include_str!("../../../web/index.html");
```

`app.css`、`app.js` 同理。也就是说面板是**在编译期**嵌进二进制的：改了 `web/` 里的任何文件都必须重新 `cargo build --release`，运行期改文件不会有任何效果。测试时刷新页面记得强刷（`Ctrl+F5`），否则浏览器会继续用缓存里的旧面板。

## 6. 常见问题

**`cargo: command not found`** —— 没装工具链。走 `rustup`（<https://rustup.rs>），然后重开终端。

**`linker 'cc' not found` / `linker 'x86_64-w64-mingw32-gcc' not found`** —— 目标三元组对应的链接器不在 `PATH` 上。Windows 上就是没装 mingw-w64；交叉编译到别的平台要装对应工具链（5.3 节的表）。

**`error[E0463]: can't find crate for 'core'`** —— 目标平台的标准库没装：`rustup target add <triple>`。

**`make clippy` 报一堆 `-D warnings` 错误** —— 这是故意的，警告当错误处理。先看具体警告再改；只想看清单就裸跑 `cargo clippy --workspace --all-targets`。

**`cargo fmt --all -- --check` 失败** —— 有文件没格式化，跑 `cargo fmt --all` 再提交。

**Linux 上编译报找不到 OpenSSL** —— 缺开发头文件，装 `pkg-config` 和 `libssl-dev`（Debian/Ubuntu）或 `openssl-devel`（Fedora）。

**`install-linux.sh: Permission denied`** —— 用 `sudo sh ./install-linux.sh`，或者先 `chmod +x`。

**下载的 exe 被 SmartScreen / 杀软拦** —— 没有代码签名，未知发布者的未签名二进制会被提示。校验包里的 `SHA256SUMS.txt` 后再放行。

**面板没自动弹浏览器** —— 手动开 `http://127.0.0.1:8765/`；端口被占用时程序会在日志里写明换了哪个端口。

**mock 门户的行为和预期不一样** —— `curl http://127.0.0.1:18080/__state` 看它当前的状态机在哪一步，再对照 `crates/esurfing-uplink-core/src/portal/` 里的实现。

## 7. 哪些代码是平台相关的

绝大部分逻辑（认证协议、状态机、HTTP 面板、配置读写）与平台无关，平台差异被收在这几个文件里：

| 文件 | Windows | Linux | macOS / BSD |
| --- | --- | --- | --- |
| `crates/esurfing-uplink-core/src/netif.rs` | `windows-sys` 的 `GetAdaptersInfo`，外加 PowerShell 的 `Get-NetRoute` / `Get-NetIPConfiguration` 取默认路由所在的网卡（跳过 VPN、虚拟网卡） | 读 `/proc/net/route` | 调 `route(8)` 或 `netstat(1)` |
| `crates/esurfing-uplink-core/src/netspeed.rs` | MIB 接口表取收发字节 | 读 `/sys/class/net/<if>/statistics/` 的 `rx_bytes`、`tx_bytes` 和 `speed` | `netstat -ibn` |
| `crates/esurfing-uplink-core/src/secret.rs` | DPAPI（机器范围）加密口令与 TOTP 种子 | 文件权限 0600 | 文件权限 0600 |
| `crates/esurfing-uplink-core/src/singleinstance.rs` | 命名互斥体 | `flock` | `flock` |
| `crates/esurfing-uplink-core/src/wintext.rs` | 控制台按 ANSI 代码页解码（中文 Windows 常见） | — | — |

改这几个文件时注意：`#[cfg]` 分支必须都能编译，交叉编译一遍（`./scripts/build.sh --target <triple>`）比只在本机 `cargo build` 更保险。

## 面板资源与可选的 UPX 压缩

`web/` 里的三个文件是唯一副本，`crates/esurfing-uplink-core/build.rs` 在编译期把它们
deflate 进 `OUT_DIR`，`web.rs` 用 `include_bytes!` 收进来，运行时以
`Content-Encoding: gzip` 直接发出，因此二进制里只占约 30 KB，守护进程不需要
自带解压器。改了 `web/` 之后 `cargo build` 会自动重新压缩（`rerun-if-changed`）。

默认发布的是**未加壳**的二进制。UPX 能把 Windows 包从 2 093 056 字节压到
1 010 176 字节，但解压发生在每次启动、占用常驻内存：同一台机器上空闲 RSS 从
8.2 MB 升到 9.6 MB，私有提交从 1.7 MB 升到 3.7 MB（数据见
[docs/VERIFY.md](VERIFY.md#226-smaller-still)）。需要小体积时显式打开：

```sh
ESURFING_UPLINK_UPX=/path/to/upx ./scripts/package.sh
```

macOS 的二进制一律不加壳（系统会校验可执行文件的签名），UPX 5.0.2 也不支持
`win64/arm64`。
