# 中国电信校园网门户（ESurfing / CDC）认证协议逆向报告

本文件记录对本机已安装客户端 `天翼校园客户端 3.5.68.25011401`（校园网所配的
中国电信客户端）的静态逆向结果，以及据此实现的自动认证方案。所有结论均来自本机二进制与真实服务器响应，不含猜测。

## 1. 目标与安装结构

- 目标安装包 `GDWebUIV3.5.68.25011401.exe`：47,052,648 B，PE32，仅 7 个导入（NSIS 安装器外壳），
  真实载荷在 46,994,616 B 的 overlay 中；安装后落在 `C:\Program Files (x86)\Chinatelecom_GDPortal`。
- 关键组件：
  - `ESurfingClient.exe` —— 界面进程（Chromium WebEmbed，`cwe.dll` + `node.dll`）
  - `ESurfingSvr.exe` —— LocalSystem 服务，负责门户协议
  - `Mods\PortalServer.zxm` / `DialServer.zxm` / `Helper.zxm` —— 加密模块（自定义 XTEA + LZMA）
  - `SelfDebugTool\SelfDebugDll.dll` —— 未经加密的门户客户端（明文宽字符串）
  - `view\js\*.js`、`view\*.html` —— `!#CWERD#` 私有加密，未解出（对结论无影响）

## 2. ZXM 模块格式与解密（已完全解出）

文件头：`dword0 = 0x004D585A`（"ZXM\0"），`dword1 ^ dword0` 的高 4 位 = 算法号（=2），
低 28 位 = 解压后长度；`byte[8]` = 附加头长度。

- 密文起点 `off = 8 + byte[8]`（PortalServer/Helper 为 14，DialServer 为 9），长度截到 8 的倍数。
- 分组算法是**自定义 XTEA**（例程 `ESurfingSvr.exe!0x4260b0`），32 轮，单位 8 字节：

```
f(x,s) = ((x<<4) ^ (x>>5)) + (x ^ s)
解密: s = 32*0x9E3779B9
      v1 -= f(v0,s) + key[(s>>11)&3];  s -= 0x9E3779B9
      v0 -= f(v1,s) + key[s&3]
```

  （汇编写作 `add s, 0x61C88647`，即 `s -= 0x9E3779B9`；这一方向写错会导致全部解不开。）
- 每个 8 字节块调用两次，**先 `key[4..7]` 再 `key[0..3]`**，密钥（前 8 dword）：

```
0x79714E39, 0x542D6935, 0x63324D36, 0x68473943,
0x45476832, 0x23413B7E, 0x546A525A, 0x493D4941
```

- 解密后跳过前导字节即为裸 LZMA1（lc=3 lp=0 pb=2 dict=16 MB）：PortalServer skip=2 → 454,145 B，
  Helper skip=2 → 184,320 B，DialServer skip=7 → 114,177 B，均为 PE32 DLL。
- 脚本：`re/zxm5.py`（仓库内）；产物 `PortalServer.dec.bin`（真正的门户客户端模块，运行脚本后生成，体积大未入库）。

## 3. ZSM 模块（服务端下发）

`Algo-ID` 由服务端按 `Client-ID` 分配（同一 Client-ID 每次返回逐字节相同的 ZSM，池子只有 40~60 个 id），
客户端无法指定。ZSM 帧结构：

```
"001" | u8 len1 | hex签名(len1 = 64/96/128) | u8 len2 | Algo-ID(36) |
5 字节 LZMA props | u32le packed | 密文
packed: 高 4 位 = 类型(0..3)，低 28 位 = 解压后长度
```

- 类型 0 = 原地链式 XOR（`buf[i] ^= buf[i+1]` 倒序）；类型 2 = 上述 XTEA 两次/块（本校园为此类型），
  密钥是一组静态常量（与 client-id 无关）。
- 解出的内容是一个 PE32 DLL（`guangsu team` 制作），导入 IPHLPAPI/WS2_32，内含
  `InnerCommInfo.dll` / `InnerDSAssist.dll` / `InnerConcernedFunction.dll` 与
  `GET /cgi-bin/luci`、`Host: %u.%u.%u.%u` 等字符串 —— 它是**环境探测/合规采集模块**，
  不是报文加密器；`ESurfingSvr.log` 里可以看到服务端把它写成 `zxmAlogic.zxm` 再当 ZXM 模块装载。
- 结论：CDC 报文体不需要客户端额外加密。

## 4. CDC 门户协议（与官方客户端同协议）

- 服务器只有两台：`121.8.177.212:7001`、`14.146.227.141:7001`（`keep.cgi` 在 `121.8.177.213:7001`）。
- 请求头（缺一个就 `Error-Code: 13`）：

```
Connection: close
User-Agent: CCTP/WinSVR5/1068        # 必须以 CCTP 开头，且要带版本号
Algo-ID: <ZSM 里的 UUID>
Client-ID: <客户端 UUID>
CDC-Checksum: <UPPER(MD5(hexBody))>     # 逆向确认：PortalServer 内部 MD5(0x1000AB00) + "%02x"
CDC-SchoolId: 1000
CDC-Domain: portal.example
CDC-Area: 020
Content-Type: text/xml               # 用 form-urlencoded 会得到 502
```

- 报文体是 XML（`PortalServer.dec.bin!0x1003AF10` 逐元素追加生成，元素顺序固定），
  但**上线前必须按 Algo-ID 加密并转成大写 hex**，见 §7：

```xml
<?xml version="1.0" encoding="UTF-8"?><request>
  <user-agent>…</user-agent><client-id>…</client-id><local-time>…</local-time>
  <host-name>…</host-name><ipv4>…</ipv4><ipv6></ipv6><mac>…</mac><ostag>…</ostag><gwip>…</gwip>
</request>
```

  登录报文再加 `<ticket>…</ticket><userid>…</userid><passwd>…</passwd>`（`cdc-http-pap` = 明文口令）。
  `<userid>` 是**宽带登录手机号**（天翼校园账号本身就是手机号），不是学号：
  服务端对非手机号会返回 `subcode 105`（`-3` 分支），日志文案是“请使用手机号码作为宽带登录账号”。
- 实际流程（已跑通，见 §7）：
  1. `ticket.cgi?wlanuserip=&wlanacip=`，body = 全 0 UUID → `Error-Code: 200` + ZSM（取 Algo-ID）；
  2. Algo-ID 不在密钥表就换 `Client-ID` 重新握手；
  3. 加密后的 ticket 报文 → `ticket.cgi` → `<ticket>` + `<expire>`；
  4. 加密后的登录报文 → `auth.cgi` → `<keep-retry>` + `<keep-url>` + `<term-url>`；
  5. 每 `keep-retry` 秒 `keep.cgi`（实测 5 秒）→ `<interval>`；
  6. 主动下线才用 `term.cgi`（本项目退出时**不发** term，会话由网关约 187 秒后自然过期）。

## 5. qs Web 门户（历史通道：1.4.x 实现过，1.5.0 起从客户端移除）

`http://125.88.59.131:10001`（或 `:10002`）`/qs/index_gz.jsp?wlanacip=…&wlanuserip=…`

- 登录：`POST /ajax/login`，字段 `loginKey` / `wlanuserip` / `wlanacip`；
  `loginKey = hex(RSA_PKCS1_v1_5(e=65537, 1024bit, '{"userName":"…","password":"…","rand":"…"}'))`
- 结果码：`0` / `13002000` = 成功；`11063000` = 验证码错误；`13018000` = 一人一号多终端，请用客户端。
- 验证码：`GET /common/image_code.jsp`（JPEG 103×40，4 位字母数字，绑 JSESSIONID，强制校验）。
  本项目内置 348 原型 1-NN 分类器：单字符 96.5%，整串 87.4%（留一法），
  失败自动换图重试，6 次尝试下整体成功率约 99.999%。

## 6. 其它结论

- `%APPDATA%\ChinatelecomJSPortal\Config\config.xml` 存 `<Portal>`、`<PortalPassword>`（32 字符密文）、
  `<AutoLoginConfig Val="0">`（官方客户端自带"自动登录"开关，默认关闭）。
- `plugin\ServerModule.dll` 用命名管道 `\\.\pipe\ESurfingClientPipe` 传 XML 命令
  （`<M><OpS>Portal</OpS><OpT>Portal</OpT><OpC>…</OpC><P>…</P></M>`），
  日志里已见 `ClientStart` / `CheckEnv` / `PortalDisConnect` / `PostCommandFromClient`，
  但登录命令名未知，本项目**不使用**该通道（避免误触发下线）。
- 官方客户端进程的内存非管理员不可读，`view\js` 私有加密未解，均不影响本方案。

## 7. CDC 报文的加密层（2026-12-01 定位，这是全部问题的答案）

早期我在 `ticket.cgi`/`auth.cgi` 上遇到的 `Error-Code: 1` **不是**参数或 ticket 的问题，
而是**请求体不是明文 XML**：

- 握手后服务端为每个 `Client-ID` 分配一个 **Algo-ID**（ZSM 帧里那 36 字符 UUID），
  客户端必须用**该 Algo-ID 对应的算法**加密 XML，再编码成**大写十六进制**后 POST。
- `CDC-Checksum` 是**这段 hex 文本**的 `UPPER(MD5(...))`，不是明文 XML 的。
- 响应体同样是 hex 密文，解密后才是 `<response>…</response>`。
- 因此：明文 body 一律 `Error-Code: 1` + `Content-Length: 0`；
  未知/不在表内的 Algo-ID 一律 `Error-Code: 200` + ~23 KB ZSM（服务端重新下发算法模块）。

加密算法与密钥在 `PortalServer.dec.bin` 里没有常量表——它们来自另一个开源实现
（BadGhost520/ESurfingClient-CVersion）的 `KeyData.c`：95 条 `(Algo-ID → 算法族, key, iv)`，
其中 83 条带密钥。本项目把该表移植成 `internal/portal/keytable.go`，实现了三种族：

| 族 | 说明 |
|---|---|
| `triple modified-TEA CBC` | 48 字节 key 分三层，每层 4 个 dword 先 bswap；8 字节块 + 8 字节 IV；加密顺序 k[2]→k[1]→k[0] |
| `triple modified-TEA ECB` | 同上，无 IV；但**加密顺序是 k[0]→k[1]→k[2]**（与 CBC 相反），解密顺序 k[2]→k[1]→k[0] |
| `double AES-128-CBC` | 32 字节 key（key1‖key2），16 字节 IV 两层共用 |

**服务端按 client-id 随机分配 Algo-ID**，池子里混有表里没有的 id，所以客户端必须先握手、
查表、命中才继续；未命中就换一个 `Client-ID` 重新握手（实测 2~4 次必命中）。
ticket 是**服务端下发**的（`<response><ticket>…</ticket><expire>…</expire></response>`），
登录成功响应里再给出 `<keep-retry>`（实测 5 秒）与 `<keep-url>`。

错误码换算：内部 `subcode` 对外暴露成 `subcode + 140000`
（`140013` 算法 ID 失效、`140015` 校验值错误、`140100` 账号或密码错误…）。

## 9. 官方客户端控制管道（历史：1.5.0 起从客户端移除，仅作资料保留）

服务端 `ESurfingSvr.exe` 在 `\\.\pipe\ESurfingClientPipe` 上接受 XML 命令。命令字面量**不在**
`ESurfingSvr.exe` 也不在 `plugin\ServerModule.dll` 里——它们只存在于解密后的
`Mods\PortalServer.zxm`（即 `PortalServer.dec.bin`），因此早期字符串扫描找不到。

### 9.1 报文封装

```
<M><OpS>%s</OpS><OpT>%s</OpT><OpC>%s</OpC><P>%s</P></M>
```

- `OpS` 固定 `Portal`，`OpT` 固定 `Portal`（`NetModule` / `Helper` 用于其它子系统）。
- 状态应答形如 `<M><OpS>..</OpS><OpT>..</OpT><OpC>..</OpC><P><Code>%d</Code><SubCode>%d</SubCode></P></M>`。
- 模板 VA：请求 0x10013818、应答 0x10013d90（均位于 `plugin\ServerModule.dll`）。

### 9.2 已知 OpC 全表（来自 `PortalServer.dec.bin` 宽字符串，VA 0x100634b0 附近连续排布）

| OpC | 作用 |
|---|---|
| `ClientStart` | 客户端上线初始化（日志里每个 10 秒的 CheckWifi 之外的首条命令） |
| `ClientStartComplete` | 初始化完成回执 |
| `CheckEnv` | 取适配器/MAC/IP（日志 `Index 4, Name … MAC …, ip …`） |
| `PortalConnect` | **发起认证**——界面上点"确认登录"发就是这条，服务端随即打出 `portal auth start` |
| `PortalDisConnect` | 断开认证 |
| `GetTerminalData` / `SetTerminalData` | 读写终端参数（只读探测用 GetTerminalData） |
| `TerminalTermSend` / `TerminalTermReturn` | 注销流程 |
| `PostCommandFromClient` | 通用命令通道，`P` 里带 `<command>…</command><data>…</data>`（例：`SetUserAppdataPath`） |
| `StopCheckNetRegularlyTask` | 停止定时网络检测 |
| `ConnectSettingIni` | 重新加载 `Config\ConnectSetting.ini` |

其它宽字符串（`NetStateMessageResp`、`CheckWifiResp`、`Plume`、`Inspect`、`CloseInspectProc`、
`AppErr`、`HttpError`、`ConnError`）是应答/内部状态名。

### 9.3 PortalConnect 的 P 负载

`PortalServer.dec.bin` 内 `P.user`(0x1005d780) / `P.password`(0x1005d790) 两个配置键，以及
`<user>%s</user><password>%s</password></P></M>`（0x1005f5a4）模板，共同确定：

```
<M><OpS>Portal</OpS><OpT>Portal</OpT><OpC>PortalConnect</OpC>
   <P><user>13800000000</user><password>your-password</password></P></M>
```

服务端自己完成 ticket.cgi → auth.cgi → keep.cgi 全流程，等价于人工点击，但不需要界面。

### 9.4 权限

交互用户的普通令牌访问该管道会被拒绝（实测 `Access is denied`，即使请求的只是
`FILE_READ_DATA|FILE_WRITE_DATA`）。开机任务以 **SYSTEM** 运行，具备权限；手工测试需
管理员 PowerShell 手工测试（旧版本的 `esurfing-uplink vendor-pipe probe` 已在 1.5.0 移除）。

## 10. 实时上下行速率（不是协议，是本地计数器）

官方界面上那两个上下行数字**不经过任何网络协议**，也不问服务器：`plugin\NetwordUtil.dll`
每秒一次调用 IP Helper 的 `GetIfTable2()`，把网卡字节计数器做差分。

Ghidra（REA 接入 Ghidra 12.2 后复核，镜像 sha256 `870c4534…d6a3e`）：

| 位置 | 内容 |
|---|---|
| `PluginInit` @0x10017dd0 | 用 `(**(code**)*这)(name, fn)` 逐条注册插件回调 |
| `StartCurNetSpeedAndFlow` → `FUN_10017e80` | 单例 `[0]=[1]=0xFFFFFFFF`（聚合模式）、**`[2]=1000`（采样间隔 ms）**、清零计数、建线程 `FUN_1000d2a0` |
| 采样体 `FUN_1000cf20` | `do { GetIfTable2(&t); 算速率; FreeMibTable(t) } while (!stop)` |
| 聚合规则 | 只累计 `ifType < 0x18`（以太网等）或 `== 0x47`（IEEE 802.11）的行 |
| 速率公式 | `Δ字节 × 1000 ÷ 经过毫秒` ⇒ bytes/s；超过 `0x1111111111` 视为异常并清零 |
| `GetCurNetSpeedAndFlow` → `FUN_10017f80` | 读单例里的收发速率并回传给界面 |

`ServerModule.dll` 里的 `Speed.leaveTime / Speed.oldRate / Speed.newRate / Speed.totalTime …`
只是“会话时长 + 平均速率”的记账键，与实时显示无关。

### 我们怎么实现

`internal/netspeed` 用同一套计数器，1 秒采样：

- Windows：`GetIfTable2`，`MIB_IF_TABLE2` 表体在 `p+8`，**行距 1352 字节（0x548）**；
  已实测标定的偏移：`InterfaceIndex` @0x008、`Alias`(WCHAR[257]) @0x01C、
  `TransmitLinkSpeed` @0x4A8、`ReceiveLinkSpeed` @0x4B0、**`InOctets` @0x4B8、
  `OutOctets` @0x500**。注意 `ULONG64` 成员按 8 字节对齐（0x4A4/0x4AC 那种 4 字节步进读到的是错位垃圾）。
- Linux：`/sys/class/net/<if>/statistics/{rx,tx}_bytes`，链路速率取 `/sys/class/net/<if>/speed`（Mbit/s）。
- 口径与官方一致：**bytes/s**；计数器回绕或网卡重置时把新值当作增量（不会出现负值或尖峰）。
- 呈现：`esurfing-uplink status` 多一行 `throughput`，控制面板 `/api/status` 的 `speed` 对象里带 `rx_bps/tx_bps/rx_total/tx_total/rx_hist/tx_hist`，页面画出 60 秒迷你曲线。
