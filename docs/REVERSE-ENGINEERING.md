# 逆向记录：从「天翼校园 3.5.68」到独立客户端

> **English abstract.** This document records how the China Telecom CDC campus
> portal protocol was reconstructed from the shipped Windows client
> (天翼校园 3.5.68 / `GDWebUIV3.5.68.25011401.exe`), without vendor source code, an
> IDA licence, or a Ghidra installation. The interesting parts are: a proprietary
> module container (`ZXM`) that hides the portal client, a server-pushed algorithm
> packet (`ZSM`) that turned out to be a network-probe module rather than a cipher,
> and the final blocker — request bodies are *ciphertext encoded as uppercase hex*,
> not plain XML. Everything below was verified against a production server.

本文记录一次完整的协议逆向：目标是一个已安装的闭源 Windows 客户端，产出是一个
不依赖它的开源客户端。写给两类读者——想复用这套方法的人，和想给别的高校适配的人。

---

## 0. 结论先行

| 问题 | 答案 |
|---|---|
| 登录报文长什么样 | XML，但**必须先加密再转大写十六进制**；`CDC-Checksum` 是这串十六进制文本的大写 MD5 |
| 用什么加密 | 按服务器分配的 36 字符 Algo-ID 查表：三倍变体 TEA-CBC、双 AES-128-CBC 等 6 族 |
| Algo-ID 从哪来 | 握手响应（ZSM 帧）里；由服务器按 `Client-ID` 从一个小池子分配 |
| 池里有不认识的 id 怎么办 | 换一个 `Client-ID` 重新握手，实测 2~4 次必命中表内算法 |
| 需要验证码吗 | 客户端协议不需要；只有网页门户（qs）需要 |
| 官方客户端必须留着吗 | 不需要。本项目复现后，官方服务与 GUI 都可停止/卸载 |
| 会话怎么保活 | 每 `keep-retry`（实测 5 秒）POST 一次 `keep.cgi` |
| 退出会不会立刻断网 | 会断，但**不是我方断的**：不发 `term` 时网关约 187 秒后才让会话过期 |

最重要的三个"反直觉"发现，按踩坑代价排序：

1. **`Error-Code: 1` 不是权限或账号问题，而是"报文没解密"** —— 明文 XML 永远失败。
2. **`Error-Code: 200` + 23 KiB 响应体不是错误，是"算法模块再给你一次"** ——
   Algo-ID 不对时会一直循环在这个状态，看起来像死锁。
3. **ZSM 下发的 DLL 不是密码模块** —— 它是网络探测/合规采集模块，真正花了两天才
   排除这条路。

---

## 1. 目标与约束

- 目标程序：`GDWebUIV3.5.68.25011401.exe`（47,052,648 B，本机放在 `D:\dsh\`），实际是 NSIS 安装包，
  真正的客户端是安装产物 `C:\Program Files (x86)\Chinatelecom_GDPortal`。
- 硬约束：**不能影响正在运行的官方客户端**。调研期间这台机器正靠它上网，一旦会话
  被顶掉，远程会话本身就会断。因此所有实验分两类：只读探测（随便做）、可能有副作用
  的探测（先用假账号验证，真实账号只在最后一步用）。
- 环境限制：**没有 IDA、没有 Ghidra**（REA 的 Ghidra provider 未配置、Hopper 不支持
  win32），Shell 非管理员，无 pktmon/npcap（所以抓不到本机 HTTPS/HTTP 包）。

## 2. 现场勘查

```
C:\Program Files (x86)\Chinatelecom_GDPortal\
├─ ESurfingClient.exe      93,832 B   GUI（requireAdministrator）
├─ ESurfingSvr.exe        289,928 B   服务主体（服务名 ESurfingSvr）
├─ node.dll               34.6 MB     Node 运行时（界面层）
├─ cwe.dll               349,816 B    wke/miniblink 嵌入式浏览器
├─ Mods\DialServer.zxm    44,265 B    加密模块
├─ Mods\PortalServer.zxm 146,998 B    加密模块 ← 门户客户端在这里
├─ Mods\Helper.zxm        69,886 B    加密模块
├─ view\*.js / *.html     36 个文件    全部 `!#CWERD#` 加密
└─ Config\ConnectSetting.ini          运行时状态（每次登录被服务重写）
```

`Config\ConnectSetting.ini` 是最有价值的起点，它暴露了整条链路：

```ini
redirect=http://14.146.227.141:7001/detect.html
ServerIPs=121.8.177.212:7001,14.146.227.141:7001
indexUrl=http://…/index.cgi?wlanacip=…&wlanuserip=…&clientmac=…&…
tickUrl=http://121.8.177.212:7001/ticket.cgi?<同上参数>
stateUrl=http://121.8.177.212:7001/state.cgi
termUrl=http://121.8.177.212:7001/term.cgi
keepUrl=http://121.8.177.213:7001/keep.cgi
ticket=5fd0acc1d4efccc53c719760b84e44cb
schoolId=1000 / domain=portal.example / area=010（示例值，实际由门户公布）
```

然后是两种日志（GBK，服务持有句柄，必须 `FileShare.ReadWrite` 读取）：

- `log\YYYYMMDD_svrinfo.log`：摘要级，能看出时序
  `IndexConfig → ticket → state code -3(300) → portal auth start → auth code 1(0) → keep plus errorCode=0`。
- `ESurfingSvr.log`：详细级，记录每次 `LoadModExW`，从而揭示 ZSM 会被写成
  `zxmAlogic.zxm` 再用 ZXM 加载器装载（该文件随即被删）。

结论：**要拿报文，只能解 `PortalServer.zxm`**。

## 3. 方法：没有反汇编器时怎么做逆向

| 需要的能力 | 替代方案 |
|---|---|
| 反汇编 | `objdump -d -M intel`（mingw64），全量导出 `.asm`（3.8 MB，可 grep 地址） |
| 交叉引用 | 自写 `vas.py`（文件偏移↔VA）、`ptrscan.py`（扫描立即数/指针引用） |
| 字符串取证 | 自写 `wstr.py`/`astr.py`（同时列 ASCII 与 UTF-16，带 VA），比 `strings` 更有用 |
| 算法验证 | 用 **unicorn** 只仿真单个函数（不仿真整条调用链），再用 Python 复刻对齐 |
| 协议验证 | 自己写 HTTP 探针（`urllib`/`curl`），把响应头全量打印 |
| 无法加载 32 位 DLL | 放弃"调用其导出做 oracle"，改静态分析 + 仿真 |

经验：**别试图仿真整个模块**。把目标缩到"一个纯函数 + 明确输入输出"，例如
`0x4260b0(key,data,rounds)`，5 分钟就能确认是不是标准 XTEA。这一步抓出了本次最大的
一个坑（见 §4.1）。

## 4. 三级容器：CWERD、ZXM、ZSM

### 4.1 ZXM（本地模块容器）

头部格式（来自 `ESurfingSvr.exe` 的 `CZxmMod` 加载器）：

```
+0  dword  magic 'ZXM\0'  = 0x004D585A
+4  dword  (magic XOR 本字段)：高 4 位=算法选择(必须 2)，低 28 位=解压后长度
+8  byte   额外头部长度 n
+9  ...    密文（长度按 8 对齐）
```

密钥不在文件里，而是加载器现场拼出来的（9 个 dword，逐个 store 后逐个 XOR，常量
都在 `.text` 里）。算法是**自定义 XTEA**（`0x4260b0`）：

```
轮函数  f(x,s) = ((x<<4) ^ (x>>5)) + (x ^ s)
加密    s = 0; loop: v0 += f(v1,s) + k[s&3];      s += 0x9E3779B9;
                     v1 += f(v0,s) + k[(s>>11)&3];
解密    s = 32*0x9E3779B9; loop 32 次:
                     v1 -= f(v0,s) + k[(s>>11)&3];  s -= 0x9E3779B9;
                     v0 -= f(v1,s) + k[s&3];
```

**这里踩了本次最贵的坑**：汇编写作 `add eax, 0x61c88647`，我先入为主地把它当成
`s -= 0x61c88647`，于是算出一个"自洽但完全错误"的明文——解出来的字节永远不是 LZMA。
正确理解是 `0x61C88647 == -0x9E3779B9`，即 **`s` 每轮减去 delta**。方向写反，
密钥再对也没用。

解出来的明文是 **raw LZMA1**（lc3 lp0 pb2，16 MiB dict），跳过的前导字节数因模块
而异（PortalServer/Helper = 2，DialServer = 7）。`PortalServer.zxm` 解开后是 454,145 B
的 PE32 DLL——真正的门户客户端。

### 4.2 ZSM（服务器下发帧）

握手响应不是 JSON，也不是纯二进制，而是：

```
'001'                3 字节魔数
[u8 l1][l1 字节]     十六进制签名（长度 64/96/128，随算法版本变化）
[u8 l2][l2 字节]     36 字符 Algo-ID（l2 == 0x24，也就是字符 '$'，极易误读为分隔符）
[5 字节]             LZMA properties（实测 5D 00 00 00 01）
[u32le]              packed：高 4 位 = type，低 28 位 = 解压后长度
[...]                密文
```

同一个自定义 XTEA，但密钥取另一组常量，且**每 8 字节块先用 k[0..3] 再用 k[4..7]**。
解开后是一个 47,110 B 的 PE32 DLL —— **没有导出表**，内部字符串是
`guangsu team`、`InnerCommInfo.dll`、`GET /cgi-bin/luci HTTP/1.1`、`SendARP`、
`GetAdaptersInfo` 等等。

结论：**ZSM 是网络探测/合规采集模块，不是密码模块**。这条线索花掉的时间最多，
识别它的方法是"看导入表 + 看导出表 + 看字符串"，而不是继续深挖。真正的教训是：
厂商经常把"看起来像密钥下发"的东西做成遥测，别被 `Algo-ID` 这个命名带着走。

### 4.3 剩下唯一可疑的位置

`PortalServer.dec.bin`（真正的门户客户端）导出 `GetPortalServer`，返回一个 432 字节
单例，方法表里第 2 项就是 `Login`（`0x1002ff70`，函数首句日志是 `portal auth start`）。

顺着它读出了完整的报文构造：

- `0x1003af10`：拼 XML（`request → user-agent → client-id → userid → passwd → ticket → local-time`）
- `0x1003ce80`：拼 HTTP 头（`Connection: close`、`User-Agent`、`Algo-ID`、`Client-ID`、`CDC-Checksum`、`CDC-SchoolId/Domain/Area`）
- `0x1000c020`：计算 `CDC-Checksum` —— 初始化常量 `0x67452301/0xEFCDAB89/0x98BADCFE/0x10325476`，**就是 MD5**，输出小写 `%02x`
- 发送路径 `0x100371b0`：`POST`，超时 30,000 ms，body 原样送出

**于是得出一个错误结论**："报文是明文，服务端只是参数校验严。" 后续上百次探针
（换 head/换 body/换 Content-Type/加 MAC 头/换 keep-alive）全部 `Error-Code: 1`，
直到把这条结论推翻：

> 明文路径只是为了兼容"客户端已经装好算法模块"的场景。**真正被接受的是密文**。

## 5. 协议还原

### 5.1 端点与请求头

| 端点 | 作用 |
|---|---|
| `ticket.cgi?wlanuserip=&wlanacip=` | 握手（明文，`Algo-ID` 填全 0 UUID）与取 ticket（密文） |
| `auth.cgi` | 登录 |
| `keep.cgi` | 保活（`121.8.177.213:7001`，与认证服务器不是同一台） |
| `term.cgi` | 登出 |

```
Connection: close
User-Agent: CCTP/WinSVR5/1068        ← 必须以 CCTP 开头，版本号决定服务端 interface
Algo-ID: <36 位 UUID>
Client-ID: <每次握手新生成的 UUID>
CDC-Checksum: <UPPER(MD5(body))>
Content-Type: text/xml
CDC-SchoolId: 1000 / CDC-Domain: portal.example / CDC-Area: 010
```

UA 规则是硬筛：`CCTP/WinSVR3`（无版本）→ `Error-Code 1`；`CCTP/WinIPV6/2102` →
`Error-Code 2`；`CCTP/WinSVR5/1068` 与 `CCTP/WinSVR3/2101|2103|2053|2102` 均可。
另外 UA 里**不能**出现别的产品名——`Mozilla/5.0 … CCTP` 会被回一个
`CDC PrePortal (NO CCTP UserAgent)` 的占位页。

### 5.2 报文模板

```
ticket:   user-agent, client-id, local-time, host-name, ipv4, ipv6(空), mac, ostag, gwip
login:    user-agent, client-id, ticket, local-time, userid, passwd
keep:     user-agent, client-id, local-time, host-name, ipv4, ticket, ipv6, mac, ostag
```

`gwip` 填本机默认网关（不是 AC 地址）；`passwd` 是明文（`cdc-http-pap`）。

### 5.3 加密与 Algo-ID 池

- 握手拿到的 Algo-ID 去查表（公开逆向成果整理的 95 条，83 条带密钥），命中即用对应
  算法加密明文 XML，转**大写十六进制**，`CDC-Checksum` 对 hex 文本求大写 MD5。
- 服务器给的 Algo-ID 由 `Client-ID` 决定，且池子很小（采样 60 个 client-id 只出现
  28 个不同 id），池里混着表里没有的 id 和"已知必失败"的坏 id。
  **对策：不认识就换 client-id 重新握手**，2~4 次必命中；实测一次会话里连续两次
  分别命中 TEA-CBC 与 double AES-CBC。
- 三倍变体 TEA-CBC 的实现细节（容易写错的三个点）：48 字节 key 分三层、每层四个
  dword **先 bswap**；加密顺序是 **k[2] → k[1] → k[0]**（解密相反）；8 字节块 CBC、
  零填充、长度已对齐时不补块。
- 双 AES-128-CBC：32 字节 key 拆两段，16 字节 IV 两层共用，零填充到 16 的倍数。

### 5.4 成功长什么样

```
<response><ticket>750b0cc0d5b79656fe9b444ec32017dd</ticket><expire>1796135456</expire></response>
<response><userid>…</userid><keep-retry>5</keep-retry>
  <keep-url><![CDATA[http://121.8.177.213:7001/keep.cgi]]></keep-url>
  <term-url>…</term-url><user-config>…</user-config></response>
```

## 6. 网页门户（qs）路线：可行但不对

网页门户 `http://125.88.59.131:10001/qs/index_gz.jsp` 用账号密码 + 图形验证码登录：
`POST /ajax/login`，`loginKey` = RSA(PKCS#1 v1.5, 1024 位, e=65537) 加密
`{"userName":…,"password":…,"rand":…}` 的十六进制。

我把它也做完了（内嵌 1-NN 验证码模型：112 张样本、16×24 归一化特征、348 个原型、
字符准确率 96.55%、整图 87.36%），但实测发现两个致命问题：

1. **会话寿命只有约 3 分钟**，门户没有 keepalive 接口。
2. 本账号返回 `13018000 当前该帐号的拨号方式错误` —— 该账号被登记为"客户端拨号方式"，
   网页门户根本不给登录。

所以我把它保留为 `mode=qs` 的兜底，主通道仍是 cdc。

## 7. 会话生命周期（实测）

| 事件 | 结果 |
|---|---|
| 正常保活（5 秒一次） | 6 分钟以上持续在线，逐分钟探测全 204 |
| 杀进程、不发 `term` | t+185 s 仍在线；**t+187 s 起被重定向到门户**；t+192 s 判定离线 |
| 杀进程后立刻重启 | **3 秒恢复**，用户无感 |
| 官方客户端退出 | 立刻断（它会发 `term`） |

这条数据决定了产品设计：**不要发登出**，让网关自己过期，于是"崩溃-重启"对用户透明。

## 8. 失败与教训（本次最值钱的部分）

| 坑 | 真相 | 教训 |
|---|---|---|
| 按 loader 常量重复解密 ZXM 全失败 | 自定义 XTEA 的 delta 方向写反 | 用单函数仿真对齐，别对着汇编猜语义 |
| 花两天找 ZSM 里的密码模块 | 它是网络探测模块，无导出表 | 先看导出/导入/字符串，再决定投入 |
| 上百次 `Error-Code 1`，怀疑参数/权限/风控 | 报文要加密成 hex 才行 | "服务器一直拒绝"通常意味着"你没按它的格式说话"，而不是"它不让你说话" |
| 在线态用真实账号"登录成功" | 门户对任何验证码正确的请求都回 `resultCode 0` | 用**独立连通性探测**验证结果，别信接口返回值 |
| 假账号把官方客户端顶掉，网络却还在 | 会话是终端级（IP+MAC）绑定，旧会话要等网关超时才失效 | 别在别人正在用的终端上做有副作用的实验 |
| 装机后用户重启"什么都没发生" | 安装脚本是非管理员路径假成功，且启动项为空 | 装完必须**核实**注册项真的存在，而不是相信脚本退出码 |
| `.ps1` 含中文、UTF-8 无 BOM | Windows PowerShell 5.1 按 GBK 解析直接语法错 | 脚本要么纯 ASCII，要么 UTF-8 **带 BOM**；BOM 还会顺着 stdin 污染账号 |
| 用 pwsh 7 校验通过的脚本，用户机器跑不了 | 用户双击走的是 5.1 | 用目标运行时校验，不是"我这能跑" |
| 用户级启动项带控制台窗口 | 用户关窗口就把守护进程杀了 | Windows 上后台启动要么 VBS 隐藏、要么计划任务 |
| 想用 `tasklist` 判断官方客户端是否在跑 | 沙箱里只能看到十几分之一进程 | 进程可见性要给"不可靠"留出口，不要据此做破坏性决策 |
| 门户请求默认走系统代理 | 未认证时代理同样不可达 | 显式 `Proxy: nil` |
| 以为会话永远不会断 | 实测 187 秒过期 | 关键假设都要量一遍 |

## 9. 可复用的方法

1. **先读运行态，再读二进制。** 配置 ini、日志、进程命令行，往往直接给出端点与时序，
   比反汇编快十倍。
2. **把"容器"和"协议"分开打。** 本节里 ZXM（本地加密容器）和 ZSM（服务端下发）
   是两个完全独立的问题，混着查会浪费大量时间。
3. **对一个纯函数做仿真，而不是整条链。** unicorn 只喂 key/data/rounds，5 分钟定性。
4. **写探针脚本时把响应头全量存下来。** `Server-Tag`、`Error-Code`、随机名头都是线索。
5. **区分"只读探测"和"有副作用探测"。** 前者随便做，后者先假账号、最后真实账号。
6. **把结论写成可执行断言。** `Error-Code 1 == 报文未被接受` 比"服务器拒绝了"有用得多。

## 10. 复现步骤（换一所学校）

1. 装一次官方客户端，登录成功后立刻备份 `Config\ConnectSetting.ini` 与两份日志。
2. 从 ini 取 `indexUrl`，用 `User-Agent: CCTP/WinSVR5/1068` 请求，确认 `<config>` 里的
   `ticket-url` / `auth-url` / `state-url` 与 ini 一致。
3. 用 `wlanuserip`/`wlanacip` 与 `Algo-ID: 00000000-0000-0000-0000-000000000000`
   请求 `ticket.cgi`，确认返回 ZSM（`001` 魔数）。
4. 解 ZSM 拿 Algo-ID；查密钥表；不在表里就换 client-id 重来。
5. 用对应算法加密 ticket 报文，转大写 hex，带 `CDC-Checksum` 发出；解响应取 `<ticket>`。
6. 同法发 login，取 `<keep-retry>` / `<keep-url>`；按间隔保活。
7. 任何一步返回 `Error-Code 200` + 大 body，都说明 Algo-ID 不对，回第 4 步。
8. 需要补充密钥表时，参考 `internal/portal/keytable.go` 的结构追加条目即可。

## 11. Ghidra 复核（REA 接入 Ghidra 12.2 之后）

2026-12-02，REA 换上了 Ghidra 12.2，于是把之前用 objdump + 手工读汇编得出的结论全部重查了一遍。
复核对象是**解密后的** `PortalServer.dec.bin`（sha256 `f5940b70…a447b`）与厂商插件
`plugin\NetwordUtil.dll`（sha256 `870c4534…d6a3e`）。

### 复现出来的结论（全部与旧记录一致）

| 结论 | Ghidra 观察 |
|---|---|
| 登录报文参数顺序 | `FUN_1003af10(out, ua=cfg+0x54, clientid=cfg+0x50, userid=cfg+0x8c, passwd=cfg+0x90, ticket=cfg+0x48, localtime)` |
| 账号/密码从哪来 | `FUN_10022d40(&x, L"P.user")` → `cfg+0x8c`；`L"P.password"` → `cfg+0x90` |
| 请求头原文 | `FUN_1003ce80` 里的 `Connection:close\r\nUser-Agent:%s\r\nAlgo-ID:%s\r\nClient-ID:%s\r\nCDC-Checksum:%s\r\n`，再按非空追加 `CDC-SchoolId` / `CDC-Domain` / `CDC-Area` |
| `CDC-Checksum` 算法 | `FUN_1000c020`：`FUN_1000ab00`(init) → `FUN_1000ab80`(update) → `FUN_1000acd0`(final) → 16 字节摘要 ⇒ **MD5**，外层再转十六进制 |
| 报文是明文 | 请求结构 `{url, "POST", headers, body, bodylen, timeout=30000}` 直接交给 `FUN_100371b0`，**正文没有任何加密** |
| 错误码映射 | 返回 `1` = 成功；`-3` 且 subcode `0x69`(105) → 账号形态检查分支；subcode `0xe`(14) → 直接失败；其余 → 对外 `subcode + 140000`（对上 `140001/140013/140100` 表） |

### 新结论：实时速率不是协议

官方那两个上下行数字来自 `NetwordUtil.dll` 的 1 秒 `GetIfTable2()` 差分，与服务器无关。
细节（函数地址、聚合规则、速率公式、`MIB_IF_ROW2` 行距与字段偏移）见
[`PROTOCOL.md`](PROTOCOL.md) 第 10 节。

### 用 Ghidra 时的三个现实提醒

1. **REA 的 Ghidra 是共享会话**。别的任务 `open_binary` 会把当前目标换掉：我这边查 `PortalServer.dec.bin`
   的字符串，返回的却是另一个任务开的 `8021x.exe`（里面同样有 `GetIfTable`/`speed`，很容易误认）。
   每次批量查询前重新 `open_binary`，并用返回里的 `subject.sha256` 校验。
2. **Windows P0 不允许改数据库**：`annotate_native_function` / `define_native_data_types` /
   `set_address_name` 都会返回 `Windows Ghidra P0 does not admit database mutation`。
   想要可读的变量名，只能在报告里自己记账（本仓库就是这么做的）。
3. **`procedure_pseudo_code` 比整函数 `analyze_function` 更省**：定位一个结论时先取伪代码，
   需要边界/调用关系再升级。REA 返回的 `evidence_id` 值得抄进报告，方便日后复查同一段字节。

## 12. 官方客户端到底怎么判断"我在不在校园网"（2026-12-03 复核）

起因：我们自己的实现用"本机地址是否落在终端地址的 /16"来判断，用户问官方是不是也这么判断。
结论：**官方有专门的实现，但判据不是地址段，而是"门户是否把我重定向"**。

### 12.1 取证方式（字符串普查 → 真机日志 → Ghidra 反编译）

第一轮 Ghidra 报 `runtime_unavailable`，报错写着“装 JDK 25+”，但那其实是误导：机器上已有
`C:\Program Files\Java\jdk-26.0.1`，真正的失败点是 java 自检时打不开 `C:\Windows\TEMP`
（`Open Windows path component failed [C:\Windows\TEMP] (Win32 5): 拒绝访问`）。把 `TEMP`/`TMP`
指到一个可写目录后，同一个 REA provider 立刻可用（`rea search` / `rea xrefs` / `rea decompile` 都跑通）。

所以本节证据链是三层，越往下越硬：

1. 对 `re\PortalServer.dec.bin`（解密后的服务端模块）做 ASCII/UTF-16 字符串普查；
2. 厂商自己的运行日志 `log\<date>_svrinfo.log`（GBK）——同一份代码在真机上的输出；
3. **Ghidra 12.2 反编译**（12.2b）——把返回值语义与调用方的分支钉死。

### 12.2 核心发现：`CPortalConn::JudgeCampusNet`

`PortalServer.dec.bin` 里有一组只服务于这件事的字符串（UTF-16，偏移取自解密文件）：

| 偏移 | 字符串 |
|---|---|
| `0x5ba78` | `JudgeCampusNet(%s) - return ret=%d` |
| `0x5bac0` | `JudgeCampusNet - cannot find redirect address` |
| `0x5bb48` | `JudgeCampusNet - http(%s) change https(%s), network is inline` |
| `0x5bbd8` | `JudgeCampusNet - parse RedirectAddress failed` |
| `0x5bc34` | `JudgeCampusNet - get redirect url(%s)` |
| `0x5b688` | `http://www.189.cn/`（默认检测地址，与 `ConnectSetting.ini` 的 `checkNetUrl` 一致） |
| `0x5b658` | `forward.cgi` |
| `0x5b4ec` | `detect.html` |
| `0x601b0` | `check Net - Check redirect return %d` |
| `0x60328` | `check Net - current IP %s, wlanuserip IP %s` |
| `0x60158` | `check net - ip4 is %s, ip6 is %s(ret %d)` |

整个判定就是**一次 HTTP 请求 + 看有没有校园门户的跳转**：

1. 先确认本机有 IP（`check net - ip4 is …, ip6 is …(ret 1)`）；
2. 请求检测地址（`checkNetUrl`，默认 `http://www.189.cn/`，日志里会退化成它解析到的 IP）；
3. 如果响应是 3xx 且 `Location` 能解析出校园门户参数（`wlanacip` / `wlanuserip` / `schoolid` /
   `domain` / `area` / `authType`），就 `get redirect url(...)`，判定**在校园网、且尚未认证**；
4. 解析不出跳转 → `cannot find redirect address` → 判定不在校园网（或已经能上网，不需要认证）；
5. 若跳转是 http 而门户要求 https，会打 `http(...) change https(...), network is inline` 再试一次；
6. 最后拿本机 IP 和跳转里的 `wlanuserip` 对一下（`current IP %s, wlanuserip IP %s`）——注意这是
   **等值比较**，用来确认终端绑定，不是同网段计算。

真机日志（`log\20261130_svrinfo.log` 等）完整复现了这两条分支：

```
check net - ip4 is 172.18.80.48, ip6 is (ret 1)
JudgeCampusNet(http://58.205.210.71/) - return ret=0
JudgeCampusNet - get redirect url(http://125.88.59.131:10001/?wlanacip=183.3.151.148&wlanuserip=172.18.80.48&clientip=172.18.80.48&wlanacname=<ac>&clientmac=a4…)
check Net - Check redirect return 1
check Net - current IP 172.18.80.48, wlanuserip IP 172.18.80.48
```

以及"不在校园网"分支：

```
JudgeCampusNet(http://27.159.75.27/) - return ret=0
JudgeCampusNet - cannot find redirect address
check Net - Check redirect return 0
```

全量统计（`log\*.log`，共 240 次调用）：检测地址是 `http://www.189.cn/` 及其解析到的
`27.159.75.27`(87) / `14.22.20.209`(49) / `58.205.210.71`(12) / `157.255.34.53`(6) /
`124.236.19.68`(2)；`JudgeCampusNet` 的返回值只有 `0`(144) 与 WinHTTP 错误码
`12007`(3，域名解析失败) / `12029`(11，连不上) / `12002`(1，超时)；
`Check redirect return 1`（拿到校园门户跳转）出现 **48 次**。

### 12.2b 反编译后的精确语义（Ghidra 12.2，2026-12-03）

拿到可用的 Ghidra 之后，用 `rea search` 找到日志字符串、`rea xrefs` 找到唯一引用点、再
`rea decompile` 还原了两个函数。**这里修正上一版的一个说法**：官方并不是“每次都去探测”，
探测只是 `wlanacip` 缺失时的兜底。

| 角色 | 地址 | 说明 |
|---|---|---|
| 判定函数 | `FUN_1002eb10`（`0x1002eb10`） | `CPortalConn::JudgeCampusNet`，参数是检测地址 |
| 判定日志字符串 | `0x1005d078` | `JudgeCampusNet(%s) - return ret=%d`，唯一引用点 `0x1002eca6` |
| 调用方 | `FUN_10041b80`（`0x10041b80`） | 周期性的“检查网络状态”流程 |
| 调用方日志字符串 | `0x100617b0` | `check Net - Check redirect return %d`，引用点 `0x10041fae` |

`FUN_1002eb10` 的结构（参数为空时用 `http://www.189.cn/`）：

```
请求头: Connection:close\r\nHost:%s\r\nUser-Agent:%s\r\nAccept:text/html,text/xml,...\r\n
超时  : 5000 ms
ret   = 实际 HTTP 调用的返回码（0 表示拿到响应，其余是 WinINet 错误码）
log("JudgeCampusNet(%s) - return ret=%d", url, ret)

if (ret == 0) {                       // 拿到了 HTTP 响应
    跳转地址 = 取跳转地址();
    if (跳转地址 == "") { log("cannot find redirect address"); return 0; }
    if (解析失败)        { log("parse RedirectAddress failed"); return -1; }

    取 query 参数 wlanuserip -> 写回 session+0xdc
    取 query 参数 wlanacip    -> 写回 session+0xe0

    if (wlanuserip == "" && wlanacip == "") {
        if (!http 能否升级到 https) return -1;
        log("http(%s) change https(%s), network is inline"); return 0;
    }
    log("get redirect url(%s)", 跳转地址);
    保存跳转地址 -> session+0xe8;
    return 1;
}
// 调用本身失败（DNS / 连不上 / 超时）
if ((ret < 400 || ret > 600) && ret != 202) return -1;   // 12007/12029/12002 都落这里
return 0;
```

⇒ **返回值语义**：`1` = 被重定向到校园门户（在校园网、未认证，且顺手拿到了 `wlanuserip`/`wlanacip`）；
`0` = HTTP 通但没拿到校园门户跳转（已能上网，或根本不在校园网）；`-1` = 探测本身失败。

`FUN_10041b80` 的分支（这才是“官方到底怎么判断”的完整答案）：

```
if (没有可用网卡) { log("check net - none connected net card"); 状态=0; return; }
if (取本机 IPv4/IPv6 失败) { ...; return; }        // log("check net - ip4 is %s, ip6 is %s(ret %d)")

if (wlanacip 为空) {
    // 没有 AC 地址：不走跳转探测，直接问会话对象“通不通”
    ret = 会话->检查();            // 返回 1 表示可用
} else {
    ret = JudgeCampusNet(checkNetUrl);   // 只有这时才探测
}

log("check Net - Check redirect return %d", ret);

if (ret == 1) {                         // 在校园网、未认证
    校验跳转 URL / detect.html（失败则报 0x131a2f8 "check Net - file validate failed."）
    if (这一侧已断但还没发 term) log("check Net - net is not connected,but not send term,now disconnect(%s:%s)")
    状态=1; 投递消息 4（= 需要登录）
} else if (ret == 0) {                  // HTTP 通、无校园跳转
    wlanuserip = 读 ini 的 wlanuserip;
    log("check Net - current IP %s, wlanuserip IP %s", 本机IP, wlanuserip);
    if (本机IP == wlanuserip) 消息 = 4 或 5（取决于是否已有账号）；
    else FUN_10043680(...);             // 终端变了：重新探测/重绑
} else {                                // ret < 0
    状态=0; 报错 0x13154dd; log("check net status is fail");
}
```

两点值得记住：

1. **有 `wlanacip` 就不探测**。Windows 上 `ConnectSetting.ini` 一直带着 `wlanacip`，所以日常运行里
   `JudgeCampusNet` 很少被调用。厂商真正依赖的是“已知 AC 地址 + 本机 IP 与 `wlanuserip` 等值比较”。
2. **探测成功会把 `wlanuserip`/`wlanacip` 写回会话**（`session+0xdc`/`+0xe0`），并保存跳转 URL
   （`+0xe8`）。这正是 Linux 上缺 `ConnectSetting.ini` 时最值钱的一条：一次探测同时得到“在不在校园网”
   和“终端地址是什么”。

### 12.3 另一个模块：`NetwordUtil.dll` 不是"校园网检测"

`NetwordUtil.dll` 里有 `CProber` / `CProberV2` / `CSNMPUtility` / `CTCPSocket` / `CUDPSocket` /
`CWLANHelper` 这一套，导入 `GetBestInterfaceEx`、`SendARP`、`GetIfTable2`、`SnmpMgrRequest`、
`WlanGetAvailableNetworkList`、`WlanGetNetworkBssList`、`libcurl`，日志里有
`Gateway IP address`、`Subnet mask`、`Sending ARP request for IP address`、`[CProber::TraceRoute] TTL = %d`、
`CProberV2::QueryCooperationList] POST %s`、`potential cooperators`。PDB 路径是
`bss-gdcampus-windows`。

这是**局域网内的"共享/多机"探测**（ARP + traceroute + SNMP 问网关/AC + 枚举周边 SSID，
再加一个加密的"协作列表"上报），服务于防一拖多，跟"我是不是接在校园网里"是两件事。
它确实会用到网关地址和子网掩码，但用途是决定探测范围，不是判断校园网。

### 12.4 和我们的实现对比

| 判据 | 官方 | 我们（≤2.2.10） |
|---|---|---|
| 日常怎么判 | **AC 地址已知就直接用**（`wlanacip` 非空时根本不探测） | 本机地址是否落在终端地址的 /16 |
| `wlanacip` 未知时 | 探测检测地址、看是否被重定向到校园门户 | 只报“段未知”（`campus: null`），不猜 |
| 认证前能不能上网 | 单独探 `generate_204` 等 | 单独探 `generate_204` 等 |
| 终端地址从哪来 | 配置 / 探测跳转 URL 里**现取并写回** / 登录成功后 learn | 配置 / 厂商 ini / 登录成功后才 learn |
| 热点场景 | 189.cn 正常 200、无跳转 → 判“不在校园网” | 网段不匹配 → 判“不在校园网” |

结论：两条路线在“有 AC 地址”的日常场景下几乎等价，差别只在 `wlanacip` 缺失时——官方用跳转探测
补齐，我们目前只诚实地报“未知”。这个差别正好落在 Linux 上（没有 `ConnectSetting.ini`）：
跳转 URL 自带 `wlanuserip`/`wlanacip`，一次探测同时回答“在不在校园网”和“终端地址是什么”。

**已实现（2.2.11）**：`CampusVerdictWithRedirect` 只在参考地址未知时探一次跳转，命中即
`Campus=true, Source="redirect"`，并把 URL 里的 `wlanuserip`/`wlanacip` 写回实例配置（与官方
`session+0xdc`/`+0xe0` 一致）；判定缓存 10 秒，只在“参考地址未知”时才发请求。**关键取舍**：
没拿到跳转不算“不在校园网”——上游会话没过期时谁都不跳转（见 `docs/DEVELOPMENT-NOTES.md` §3.0c）。

### 12.5 `wlanacip` 的一生：它是学来的上下文，不是认证参数

用户问"官方客户端怎么拿到 `wlanacip`，到底用不用它"。Ghidra 把 `PortalServer.dec.bin` 里
6 处 `wlanacip` 字符串全部反查过，结论如下（地址都在 `PortalServer.dec.bin` 的映像基址 `0x10000000` 上）：

| 阶段 | 函数 | 证据 |
|---|---|---|
| 学会 | `FUN_1002e8bb`（`check redirect first state`） | 请求检测地址 → 解析跳转 query → `redirect first wlanuserip is %s, wlanacip is %s`；`0x1005ce6c`/`0x1005ce80` |
| 学会 | `FUN_1002eb10`（`JudgeCampusNet`） | 同上，写 `session+0xdc`/`+0xe0`，返回 1 表示"在校园网且未认证"；`0x1005d134` |
| 存下来 | `FUN_10031a80`（ticket 响应） | `FUN_100458b0(L"wlanuserip", …)`、`FUN_100458b0(L"wlanacip", …)`、`FUN_100458b0(L"ticket", …)` 写 ini；`0x1005dbb4` |
| 存下来 | `FUN_1002f7df`（会话导出） | 依次写 `schoolId`/`domain`/`area`/`wlanuserip`/`ticket`/`wlanacip`/`wlans`；`0x1005d4bc` |
| 启动读回 | `FUN_10034d3c` | `FUN_10045940(L"wlanacip", …)` → `session+0xe0`，同时读 `stateUrl`/`url2IP`/`schoolId`/`domain`/`area`/`wlanuserip`/`wlans`/`serverCluster`…；`0x1005e4a0` |

所以 Windows 上的取值顺序是：**ini 里有就用 → 没有就从门户跳转现学 → 登录成功后再写回 ini**。
本机的 `Config\ConnectSetting.ini` 里 `wlanacip=183.3.151.148`、`wlanuserip=172.18.80.48`
就是这么攒出来的。

它到底进不进认证报文？**不进**：

- 全二进制里没有 `wlanacip=`、`wlanuserip=`、`wlanacname` 这类格式化模板（`search` 命中 0），
  也没有 `ticket.cgi`/`keep.cgi` 字面量，只有 `index.cgi`（`0x1005ce0c`）。
- 真正被请求的地址是配置项整串：`indexUrl`(`0x1005ce3c`)、`ticketUrl`(`0x1005dab4`)、
  `stateUrl`(`0x1005d5b8`)、`keepUrl`(`0x1005e3e8`)——门户下发时 query 里就带着
  `wlanacip=…&wlanuserip=…`，客户端原样复用，不自己拼。
- cdc 的 XML 报文里也没有它：ticket 是 `user-agent/client-id/local-time/host-name/ipv4/ipv6/mac/ostag/gwip`，
  login 是 `user-agent/client-id/ticket/local-time/userid/passwd`（见 §5 与 `docs/PROTOCOL.md` §3）。

它的真实用途只有两处：一是**校园网判定的输入**（跳转里带出来的地址段 + "当前 IP 与 `wlanuserip` 是否相等"
用来发现终端换了），二是**门户下发的 URL 与 `wlans=` 组合串**里的持久化字段。

对我们的含义：`wlanacip` 只当"网段参考"，登录不需要它；2.2.11 起我们也从跳转里把它学回来，
但只用于判定与写回实例配置，绝不放进 login 报文——这一点与官方一致。


## 附录 A：错误码（观测 + 公开资料）

| 值 | 含义 |
|---|---|
| `0` | 成功 |
| `1` | 报文未被接受（未按算法加密 / Algo-ID 与该 client-id 不匹配） |
| `200` | 算法模块下发（响应体是 ZSM） |
| `13` / `15` | 缺少 `Client-ID` 等身份头 / 缺少 `CDC-Checksum` |
| `502` | `Content-Type` 与 body 形态不符（例如表单体） |
| `140001` | 服务端认为这是无效请求（公开错误码表） |
| `140015` | 校验值错误（`CDC-Checksum`） |
| `140100` | 账号或密码错误 |
| `13018000` | 该帐号的拨号方式错误（网页门户对客户端专用账号的拒绝） |
| `11063000` | 验证码错误（仅网页门户） |

### 12.6 "顶掉 / 被顶掉"：官方客户端没有客户端侧的踢人逻辑

用户问过一个问题：*新实例登录为什么没有把旧会话顶掉，而官方客户端却会被顶掉？*
把 `PortalServer.dec.bin` 按"谁在终止会话"重新查了一遍，结论如下。

**一、关键词普查（全串表）**

| 关键词 | 命中 |
|---|---|
| `kick` / `conflict` / `relogin` / `second login` / `occupied` / `already` | 0 |
| `disconnect` | 8（全是 `CPortalConn::Destroy` 一类日志） |
| `terminate` | 8（CRT / cJSON 符号为主） |

**二、登录函数里没有 102 这个分支**

`FUN_1002ff70`（0x1002ff70，19,096 字符伪代码）只按 WinINet 返回码分派：
`2` → 原样返回；`-1/-9/-4` → 上报错误（`FUN_10035f40(...,0x21,3,0x249f9)`）；
`-8` → 返回 -8；`-3` → 再看 subcode：`0x69`(105) 走 `Last-Login`
与"请使用手机号码作为宽带登录账号"的提示，`0xe`(14) 直接失败，
其余一律 `subcode + 140000`。**整个函数没有与 102 比较**（`grep '== 0x66'` 无命中），
也就是说官方客户端并不认识"这个终端已经有会话"，它把这种情况当成普通错误上报并重试。

**三、有一族"按终端终止"的字符串，但追不到调用**

```
TerminalRequestData http start                 0x1005ebcc
terminal Http URL is :%s                       0x1005ec54
TerminalTermRequest DisConnect For 8           0x1005eca4
TerminalTermRequest TermUrl is :%s return code:%d  0x1005ed3c
term-url                                       0x1005fdd4
GetTerminalData / TerminalTermSend             0x10060a60 / 0x10060a80
post TERMINAL_RESP param is %s                 0x10061e14
TerminalTermReturn                             0x10061e74
```

形态很清楚：**服务端在响应里给出 `term-url`，客户端再向它 POST**（而不是拿自己的票据去猜地址）。
但这些字符串的绝对地址在整个文件里出现 **0 次**（同一个文件里
`JudgeCampusNet(%s)` 的字面量只出现 1 次、能正常 xref，可作校准），
只有 `TerminalTermSend`→`0x1003fee3`、`TerminalTermReturn`→`0x100433ec` 两个表项可用；
`0x1003fee3` 反编译出来是会话初始化（建 `Global\IPCerMemoryMsg` / `Global\IPCerMemoryEvent`、
必要时拉起 `AcquistitionTool.exe`），与"终止"无关。⇒ **本模块里看不到"登录前先 term 别人"的代码**。

**四、异常路径明确"不发 term"**

`CPortalConn::Destroy disconnect for DIS_REASON_EXCEPTION, not send term! m_eState=%d`（0x1005da7c）
说明它掉线时只断开本地连接，不通知网关 —— 这与我们实测的"客户端退出后网关会话还活约 187 秒"完全一致。

**五、与实测对齐：归属键是（终端地址, Client-ID）**

| 场景 | 客户端 | 门户 |
|---|---|---|
| 会话存活时用**新** Client-ID 握手 | `HANDSHAKE-FAILED … Error-Code 12` | 不给算法模块 |
| 用**原** Client-ID 握手 | 成功，拿到 ticket | 认这个 id |
| 同一终端再次 auth | `Error-Code 102`（或 100） | 已有会话 |

所以"顶掉"发生在**门户侧**：同终端地址上的新登录成功，会话就转给新的 Client-ID，
旧持有者的 keepalive / state 请求随即失效，它按上面的异常路径重连。
客户端自己没有踢人能力 —— 这解释了为什么我们"新建实例"顶不掉旧会话：
我们既没有旧会话的票据，也不掌握它的 Client-ID。

**对我们的含义**：只能 ① 创建自己的会话；② 结束自己的会话（必须用当次那张票，见 §3.24c）；
③ 等网关约三分钟超时。不存在"凭终端地址强行踢掉别人"的合法手段。

### 12.7 官方客户端怎么判断"登录失败了"（2026-12-04 复核）

用户的问题是：账号改错后电脑立刻断网，两版的面板都没说清原因。所以要回答
"官方客户端靠什么认定这次登录失败"。

**一、登录函数没有专门的失败判定**

`FUN_1002ff70` 只看 WinINet 的返回码（见 §12.6 二），失败就是"上报 + 重试"，
既不区分 102，也没有"登录成功/失败"的状态机。`140100`（账号或密码错误）这类
业务码来自门户响应体，客户端把它当错误文本显示。

**二、真正的"在线"判据是链路，不是门户回执**

官方客户端的 `CPortalConn::JudgeCampusNet`（§12.2）用一次到外网的请求判断
"能不能上网"，而不是看自己有没有票。这解释了实测现象：

- 门户说"你已经登录"，但外网不通 ⇒ 实际上不在线；
- 会话属于**别的**客户端（102），本账号从未成功 ⇒ 也不在线。

**三、因此我们的判定规则（与 2.2.23 的实现一致）**

| 门户回答 | 链路探测 | 判定 | 面板 |
|---|---|---|---|
| 成功（拿到票并 auth 通过） | — | 在线 | `online`，无错误 |
| 102 + 探测成功 | 通 | 在线（会话可用） | `online`，无错误 |
| 102 + 探测失败 | 不通 | 不在线 | `down` + 说明"网关仍把这台终端绑定在上一个账号上（编辑前那个），换回它可立即接管，否则绑定约三分钟过期" |
| 100（官方显示为 140100） | — | 不在线 | `down` + `auth: portal returned Error-Code 100 (the portal says the account or the password is wrong): …` |

**四、102 与账号的关系（2026-12-04 生产日志实证）**

先前我把 102 读成"这个终端上有一个别的客户端留下的会话"，这是错的。同一份
`C:\ProgramData\esurfing-uplink\esurfing-uplink.log` 里，02:55:49–02:57:07 用户交替把账号改错、
改对：

```
02:55:49 instance settings changed; re-authenticating → 取票 → 102
02:56:33 instance settings changed; re-authenticating → 取票 → portal accepted the login
02:56:54 instance settings changed; re-authenticating → 取票 → 102
02:57:07 instance settings changed; re-authenticating → 取票 → portal accepted the login
```

四次改配置只差账号：**换回这个会话所属的账号立刻被接管，换成别的账号立刻 102**。
所以 102 的含义是"该终端有一个会话，但它不属于你这次的账号"，门户在核对密码
之前就用 102 挡住了请求——这也解释了为什么用错账号时看不到 `140100`：

- 会话属于旧配置那个账号时，用新账号登录 → 102（门户不校验密码）；
- 用回旧账号 → 立即接管成功；
- 要让门户校验密码，必须先把那个会话结束掉（改配置时用旧票 `term`
  同步结束），终端空了之后错账号才会得到 `140100`。

`about three minutes`（网关对静默客户端的超时）只是兜底，不是常规解法。
**五、"会话还在"与"电脑断网"并不矛盾（2026-12-04 用户指出）**

一个仍然存活的会话会让流量继续走：`docs/VERIFY.md` 实测杀掉 daemon 后不发 `term`，
外网还能用 **187 秒**，之后才被重定向到门户。所以只要会话真的活着，电脑就**不会**断网。
用户看到的是相反的：改完账号表，"电脑就立刻断网了"。

因此 102 指的不是"一个活着的会话"，而是**网关对终端的账号绑定**：

- 我们改配置时用旧票 `term` 结束了会话 → 会话不再承载流量 → 断网是设计内的（官方
  客户端一退出就断，同理）；
- 但网关仍记得这台终端属于哪个账号，别的账号一律在核对密码前被 102 挡住；
- 那个账号再登录则立即接管（无需等超时），所以"换回正确账号马上又能登录"；
- 绑定约三分钟后过期，届时错账号才会得到 `Error-Code 100`（官方显示为 140100），
  面板才可能显示真实的失败原因。

这也解释了 Go 那次日志里的 `no session of our own was open`：会话已经被结束，本地没有
票可以再结束一次，于是只能等绑定过期。

会话在自己手上时，keepalive 决定会话存活；探测连续失败 3 次才把
`the internet is not reachable although this client still holds a session`
显示到面板，避免把一次网络抖动当成掉线。

### 12.8 账号合法性检查，以及"错误账号也能中断会话"（2026-12-04 Ghidra 反编译）

用户问了两件事：官方客户端是否检查账号合法性（账号不存在、账号或密码错误），以及为什么
官方客户端用错误账号也能接管票据、甚至中断我们的会话。反编译 `PortalServer.dec.bin`
（image_base `0x10000000`）后答案如下。

**一、本地只有"手机号形态"这一项检查**

`FUN_10045bb0`（0x10045bb0–0x10045c7d）是 `IsPhoneNumber`：取字符串长度，必须等于
`0xb`（11），再逐字符 `isdigit`。它只在一个地方被调用——认证函数 `FUN_1002ff70`
里 `Error-Code == 105 (0x69)` 的那条分支：

```
FUN_1002ff70  local_20 == -3（拿到响应）→ 读 Error-Code
  105 → 解析响应体；把 "Last-Login" 与配置账号比对
        命中 → 取账号、按 '@' 截断域名后缀 → FUN_10045bb0 校验手机号
          不是手机号 → 日志「请使用手机号码作为宽带登录账号」→ 上报 → 返回 -1
          是手机号   → 上报另一条错误码 → 返回 -1
  14  → 直接返回 -1（静默）
  其它 → FUN_10035f40(…, code + 140000, …) 上报 → 返回 -1
```

也就是说：客户端**没有**"账号是否存在 / 密码是否正确"的本地预检查，这类判断全部来自
门户的 `Error-Code`；`140100` 不是门户直接给出的，而是客户端把门户的 `100` 加上
`140000` 得到的展示码。`FUN_1002ff70` 的 `local_20` 分派里没有 `0x66`（102）分支，
取票 `FUN_100311b0`、注销 `FUN_10030b30` 里同样没有——12/102 在客户端只是普通错误码。

**二、为什么错误账号也能影响这台终端的会话**

协议的分层决定了这一点：

| 步骤 | 函数 | 凭据 |
|---|---|---|
| ticket（取票） | `FUN_100311b0` | 只带 client-id、终端地址等，**不带账号** |
| auth（认证） | `FUN_1002ff70` | 账号 + 密码 + 票 |
| term（注销） | `FUN_10030b30` | **只要票**，不校验账号 |

所以任何能连到门户的客户端都能为"这台终端"取到一张票，也能凭票发 `term`——账号对不对
都不影响这一击。官方客户端用错账号时，握手取票照样成功（此时已能影响终端），auth 才失败。

但"凭票就能 term"只在**票属于那个会话**时成立。实测（2026-12-04 04:42，
`C:\ProgramData\esurfing-uplink\esurfing-uplink.log`）：改配置后我们先正常 `term` 掉了自己的会话，再取
新票登录得到 102；此时拿这张**新票**去 `term`，门户回 `Error-Code 14`，票不被认作会话票。
紧接着对同一个 client-id 重新握手，门户回 `Error-Code 1`（`without an algorithm module`）
——同一个 client-id 只能握手一次。

**三、真正的原因是 `Sub-Error` 头，不是"绑定"**

上面那条"绑定"结论在 2026-12-04 05:00 被官方客户端的日志推翻：同一时刻官方客户端也收到
`Error-Code 102`，但它报的是"帐号或密码错误"。

```
4:52:45.226 portal auth start
4:52:45.227 account is 19020892140
4:52:51.548 auth http(http://14.146.227.141:7001/auth.cgi) code is : -3(102)
4:52:51.554 NetStateChange … code 140102,subCode 13012000
```

（`C:\Program Files (x86)\Chinatelecom_GDPortal\log\20261203_svrinfo.log`，UI 侧同样打
`Post ErrorCode:140102,subErrorCode:13012000`。）`FUN_10035650` 读响应头时**先取
`Sub-Error`、再取 `Error-Code`**：102 只是"这次认证被拒"的通用外码，具体原因在
`Sub-Error` 里。官方客户端把 `Sub-Error` 当索引去自己的文案表
（`ErrorView\js\GDWinErrContent.js`）查句子，所以它显示"帐号或密码错误"，而我们只看了
`Error-Code`，才会把同一个 102 解释成"终端被别的账号占着"。

常用 `Sub-Error`（取自该文案表）：

| Sub-Error | 含义 | 可立即重试 |
|---|---|---|
| 13012000 | 帐号或密码错误 | 否 |
| 13016000 | 帐号不存在 | 否 |
| 13014000 | 终端数超出限制 | 是（等别的终端下线） |
| 13015000 / 13017000 | 余额不足 / 欠费 | 否 |
| 13018000 / 13019000 | 拨号方式错误 / 终端类型错误 | 否 |
| 13004000 | 登录失败（密码错、欠费、状态异常） | 否 |
| 13005000 / 13003000 | 认证超时 / 服务器忙 | 是 |
| 11064000 | 登录过于频繁（需等 30 分钟） | 否 |

客户端的处置（2026-12-04 05:0x 起）：解析 `Sub-Error` 并映射成上面这些英文文案，
"不可重试"的按拒绝处理（30 分钟退避），其余按正常间隔重试；没有 `Sub-Error` 的 102
仍按"该终端已有会话"处理。回归测试是 `TestLoginReadsTheSubError`，以及
`tools/dev/mockcdc -auth sub -sub 13012000`。

顺带说明我们试过又撤回的一条路：2.2.23 曾实现"收到 102 就用自己的票 `term`、再握手取票
重登"，真机证明不通——新票去 `term` 被拒（`Error-Code 14`，票不属于任何会话），同一
client-id 二次握手被拒（`Error-Code 1`，`without an algorithm module`），且白丢一次登录。
这条路已回退，回归用 `tools/dev/mockcdc -auth bound` 确认我们不再发这种 term。

### 12.9 学校、域名、地区是门户在重定向里公布的（2026-12-04 Ghidra 反编译）

README 一直写着 `school_id`/`domain`/`area` 留空时会从门户跳转里自动发现，但代码里从来
没有这段逻辑。反编译确认这不是传说：官方客户端确实这么做，只是字段**不在 Location 的
查询串里，而在重定向响应的头部行里**。

`FUN_1002df90`（0x1002df90–0x1002eb08，日志 `[CPortalConn::check redirect first state]`）
拿到门户跳转地址后 GET 一次（`Connection:close`、`Host`、`User-Agent`、`Accept`，5 秒
超时），然后用通用扫描器 `FUN_100357f0` 依次取三个字段：

```
FUN_100357f0(dst, body, L"schoolid")
FUN_100357f0(dst, body, L"domain")
FUN_100357f0(dst, body, L"area")
日志：redirect first schoolid is %s,domain is %s,area is %s
```

`FUN_100357f0` 的语义决定了来源：它在文本里做**不分大小写**的 `Find(name)`，未命中返回
空串；命中则截掉前缀，再找 `\r\n` 与 `:`，取两者之间并 `Trim()`——这正是响应头部
`name: value\r\n` 的读法，和它读 `Sub-Error`/`Error-Code`/`Last-Login` 用的是同一个函数。
三个值还要过 `FUN_1000da80(x, L"")` 的守卫：保存前 `0x1005cd34`、`0x1005cda4`、
`0x1005cda8` 三个哨兵都是空宽字符串，所以**三个必须同时非空才采纳**，否则整组丢弃。

同一函数顺手收下 `wlanuserip`/`wlanacip`（`FUN_1000f580`，日志
`redirect first wlanuserip is %s, wlanacip is %s`，存 `+0xdc`/`+0xe0`），以及两个 URL：
响应里含 `detect.html` → `checkNetUrl`（`+0x04`，默认 `http://www.189.cn/`），含
`index.cgi` → state URL（`+0x00`），并用 `FUN_1000ef10` 拆出 `wlans`（`+0xe8` 原样、
`+0xe4` 转义 `&`→`&amp;`）。三项学校字段写到 `config+0xd0/0xd4/0xd8`。

发现值怎么用，见 `FUN_1002f290`（`IndexConfig`）：`schoolId` 非空时请求头才加
`CDC-SchoolId:%s`；state 请求成功后把 `authDefautType`、`schoolId`、`domain`、`area`、
`wlanuserip`、`ticket`、`wlanacip`、`wlans` 一起写进 XML 请求体（`FUN_10038480` 负责把
`<`/`>` 转义成 `&lt;`/`&gt;`），另加 `tickUrl`/`stateUrl`/`defaultAuth`/`cdcPortalIPs`/
`serverCluster`/`serverWeights` 这些查询参数。

我们的实现（2.2.26 起）：

- `crates/esurfing-uplink-core/src/portal/discover.rs`：`NetParams` 增加 `school_id`/`domain`/
  `area`；`school_headers()` 读 `schoolid`/`domain`/`area` 三个头（ureq 的 `header()`
  不分大小写），`school_complete()` 复刻"三个都非空"，`school_from_portal()` 在重定向
  响应本身没带齐时最多再跟三跳去问门户页面（只探 `http://`）；
  `probe_redirect()` 把 school 三元组和 Location 一起返回。
- `crates/esurfing-uplink/src/worker.rs`：`login()` 在 discovery 之后把这些值填进本地配置
  **仅在为空时**，因此 `new_client()` 发 `CDC-SchoolId` 时已经用上它；随后
  `Manager::learn_school()` 存盘（同样只填空字段），日志
  `stored the school the portal announced (school_id=… domain=… area=…)`。
- 回归测试：`the_portal_announces_the_school_in_the_redirect`、
  `a_portal_without_the_school_headers_stays_empty`、
  `update_stores_the_school_the_portal_announced`。

## 附录 B：可复现性

本文件里的每个结论都有两条来源之一：一是真实抓包与真机日志（路径写在对应小节里，
含时间戳与错误码），二是对官方客户端模块的静态反编译（函数地址写在括号里，
`image_base 0x10000000`，PE32 x86）。反编译用的工作区（解密脚本、反汇编转储、
验证码样本）体积大且可重新生成，不随源码仓发布；需要时按 `docs/PROTOCOL.md`
开头的步骤从本机安装的客户端重新生成。

回归测试与文档里出现的 `schoolid`、`domain`、`area` 一律是示例值：真实值由门户在
重定向响应头里公布，客户端只会读取并记录，不会写死任何一所学校。
