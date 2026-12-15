<div align="center">

<img src="./assets/icons/brand-logo-128.png" alt="agy-route logo" width="84" height="84" />

# agy-route

**专为 Google Antigravity（Desktop IDE & `agy` CLI）打造的单号独立出口路由器、隔离指纹浏览器与多号轮询调度台**

纯 Rust + GPUI 原生桌面应用 · 零 Node.js / 零 Python 运行时依赖 · 100% 本地运行

**简体中文** · [English](./README_EN.md)

[![Platform](https://img.shields.io/badge/Platform-Windows%20x64%20%7C%20macOS%20arm64%20%26%20x64-0078D4?style=flat-square)](https://github.com/weidu12123/agy-route/releases)
[![Rust](https://img.shields.io/badge/Built%20with-Rust%20%2B%20GPUI-DEA584?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![License](https://img.shields.io/badge/License-MIT-22C55E?style=flat-square)](./LICENSE)
[![Release](https://img.shields.io/github/v/release/weidu12123/agy-route?style=flat-square&label=Release&color=6366F1)](https://github.com/weidu12123/agy-route/releases)

[为什么需要它](#-为什么需要-agy-route) · [功能一览](#-功能一览) · [3 分钟快速上手](#-3-分钟快速上手windows--macos) · [进阶玩法](#-进阶玩法) · [安全与架构](#-安全隐私与本地化设计) · [FAQ](#-常见问题-faq) · [Roadmap](#-roadmap)

<br />

<img src="./docs/screenshots/04-dashboard.png" alt="agy-route 总览界面" width="96%" />

</div>

---

## 🎯 为什么需要 agy-route？

单账号使用官方 Antigravity 客户端已经很流畅；但当你同时维护**多个账号**、需要**独立干净的出口 IP**、希望**耗尽自动接力**或让 **Claude Code / Codex 等外部 Agent 并行调度**时，传统做法往往痛点频出：

| 多号日常痛点 | 传统做法的问题 | `agy-route` 的解决方式 |
| :--- | :--- | :--- |
| **出口串号 & 污染系统代理** | 切系统代理会影响全机流量，不隔离又容易多号共用同一 IP | **进程级独立路由 (`:18921`)**：Google/Antigravity 核心流量强制走账号绑定出口且 **Fail-Closed**，第三方服务走本地跳板，完全不动系统代理 |
| **登录 / 过验证 / 封禁申诉串环境** | 日常浏览器切换 Google 账号极易 Cookie、指纹、IP 交叉污染 | **内置原生 Camoufox 隔离浏览器**：每号独立 Profile + 同账号独立出口，一键完成 OAuth 登录、过验证、直达申诉闭环 |
| **额度难盯 & 切号打断任务** | 看不清 5H / 周限额与重置倒计时，手动切号容易打断正在跑的对话 | **CPA 风格分组额度全景 + 轮询接力**：一眼看清 Gemini 4 与 Claude/GPT 余量，内置三层防打断锁，仅在空闲低余量时平滑切换 |
| **CLI 与多 Agent 并发隔离** | 终端和多 Agent 难以安全复用多号池，容易把主力号刷空 | **`agyr` 隔离命令 + 内置 MCP Server**：支持并发多 Worker 独立出口执行，带额度止损线、只读护栏与勾选白名单 |

---

## ✨ 功能一览

### 1. 账号全景 & CPA 风格额度面板

- **分组双限额一目了然**：独立展示 **Gemini 模型**（含 Gemini 4 系列）与 **Claude / GPT 模型**的 **5 小时限额**、**周限额** 及中文重置倒计时，自动识别套餐与模型开放状态（如 `未开放` 提示）。
- **轮询接力编排**：在 `编排顺位` 中按顺序点选主力号，低余量时按**循环轮询**切往下一顺位（不会因队首回血而在两号间反复横跳），并带三层防打断机制（UI 活跃态 + 只读数据库运行态 + 连续空闲复核），绝不打断正在执行中的 Agent。
- **错峰后台巡检**：低频控制面刷新及时感知套餐升降级、额度重置与风控状态，零额外推理消耗。

<div align="center">
  <img src="./docs/screenshots/05-accounts.png" alt="账号管理与 CPA 风格额度面板" width="96%" />
</div>

---

### 2. Camoufox 隔离指纹浏览器闭环（登录 · 过验证 · 去申诉）

- **零 Playwright / 零 Python**：直接进程级拉起便携版 Camoufox，在首次引导或设置中即可**一键下载安装**内核。
- **单号独立环境 + 同出口直达**：每个账号拥有独立浏览器数据目录、地区对齐指纹以及专属 `:109XX` 单号代理（永不分流、永不回退）。
- **异常闭环处理**：自动识别 `需验证` 与 `TOS 封禁` 状态（并拦截误切封禁号），卡片上直接点击 **`过验证`** 或 **`去申诉`** 即可在同出口隔离浏览器中打开官方页面完成操作。

<table>
  <tr>
    <td width="50%"><img src="./docs/screenshots/01-account-verify.png" alt="需验证状态一键过验证" /></td>
    <td width="50%"><img src="./docs/screenshots/02-account-appeal.png" alt="TOS 封禁拦截与一键去申诉" /></td>
  </tr>
</table>

<div align="center">
  <img src="./docs/screenshots/03-camoufox-appeal.png" alt="Camoufox 同出口隔离浏览器直达官方申诉页" width="88%" />
</div>

---

### 3. 代理桥接池 & 多号拥挤度治理

- **原生双协议桥接**：同时支持 HTTP CONNECT 与 SOCKS5 监听，兼容 **IPv4 / IPv6 双栈**上游节点，并支持经由前置本地跳板（Clash / FlClash / v2rayN / Xray）链式转发。
- **风控拥挤预警**：卡片与列表双视图展示每个节点的出口 IP、地区、延迟与绑定负载，自动高亮 **`多号拥挤 (≥3)`** 节点；点击已绑数量徽章即可展开账号列表并快速改绑。
- **极速检索**：支持按节点名、地区、出口 IP、端口乃至**已绑账号邮箱**实时搜索过滤。

<div align="center">
  <img src="./docs/screenshots/06-proxies.png" alt="代理桥接池与拥挤度管理" width="96%" />
</div>

---

### 4. `:18921` 三路智能分流引擎

通过进程级代理注入启动 IDE，无需修改系统代理，也不影响本机其他软件，同时支持**智能分流**与**全局账号代理**热切换（无需重启 IDE）：

- **账号出口（Fail-Closed 锁定）**：强制接管 Google / Antigravity 核心域名（`googleapis.com`、`google.com`、`antigravity.*`、`gstatic.com` 等）与公网纯 IP；上游断线即阻断，绝不裸奔或误走前置跳板。
- **前置代理（未命中默认兜底）**：第三方 MCP 服务、GitHub、外部 API、插件市场等非 Google 流量默认走你的本地代理工具（如 Clash / FlClash / v2rayN），不消耗纯净住宅 IP 带宽。
- **本机直连**：内置 `localhost` 与常见局域网网段，并可自由添加国内/内网直连例外域名。

<div align="center">
  <img src="./docs/screenshots/07-routing.png" alt="三路智能分流路由规则" width="96%" />
</div>

---

### 5. 多号并发 MCP Server（赋能 Claude Code / Codex / Cursor / IDE）

内置标准 JSON-RPC 2.0 over stdio MCP 服务（`agy-route-cli mcp`），暴露 `agy_list_accounts`、`agy_run`、`agy_spawn`、`agy_status`、`agy_wait`、`agy_kill` 六个工具，让任意支持 MCP 的 AI 客户端都能并发调用多个隔离的官方 `agy` CLI Worker：

- **强隔离零串号**：每个并发 Worker 强制绑定各自账号的 `:109XX` 独立出口（Fail-Closed），通过短时 Keyring 租约无缝握手，不干扰当前正在使用的 IDE 会话。
- **多重安全护栏**：内置**额度保护止损线**（默认任一配额桶 `≤ 20%` 自动停派，保护主力号余量）、**默认只读 `--mode plan` 与全局只读锁**、以及**点击勾选白名单**。
- **一键接入**：内置 JSON / Codex TOML 片段复制与“复制给 AI 自动配置”提示词。

<div align="center">
  <img src="./docs/screenshots/08-mcp.png" alt="MCP Server 额度保护与账号白名单" width="96%" />
</div>

---

## 🚀 3 分钟快速上手（Windows & macOS）

> **系统要求**：**macOS 12+**（Apple Silicon `arm64` / Intel `x86_64`）或 **Windows 10 / 11** (`x64`)，已安装官方 [Google Antigravity](https://antigravity.google/)。

### 第 1 步：下载并安装

前往 [**Releases**](https://github.com/weidu12123/agy-route/releases) 下载对应平台版本（均由 GitHub Actions 自动构建并附带 SHA256 校验）：

- **macOS 原生版（Apple Silicon / Intel）**：
  - `agy-route-vX.Y.Z-macos-arm64.dmg`（M1 / M2 / M3 / M4 系列芯片）或 `macos-x86_64.dmg`：双击打开并将 `agy-route.app` 拖入 `Applications` 即可；首次打开若遇未公证提示，可在访达右键点击“打开”或执行 `xattr -cr /Applications/agy-route.app`。
  - `agy-route-vX.Y.Z-macos-<arch>-portable.zip`：便携压缩包，内含 `agy-route.app` 与独立 `agy-route-cli`。
- **Windows 安装包版 / 便携绿色版**：
  - `agy-route-vX.Y.Z-windows-x86_64-setup.exe`：免 UAC 用户级安装至 `%LOCALAPPDATA%\Programs\agy-route\`，升级与卸载自动清理后台托盘进程。
  - `agy-route-vX.Y.Z-windows-x86_64-portable.zip`：解压到任意目录运行 `agy-route.exe` 即可；移动目录时启动自愈会自动修正快捷方式、自启与命令行路径。

### 第 2 步：完成首次启动向导

首次打开 `agy-route` 会自动弹出单屏初始化向导（随时可在 `设置 → 常规与托盘` 顶部重新打开）：

1. **确认环境**：自动探测 Antigravity IDE 与 `agy` CLI 路径。
2. **安装 Camoufox**：点击卡片上的 **`一键安装`** 自动下载隔离指纹浏览器（支持走你的本地代理加速）。
3. **选择前置跳板（可选）**：自动发现本机正在运行的 Clash / FlClash / v2rayN / Xray 端口，一键选定作为分流前置跳板。
4. **勾选便捷项**：按需开启桌面 **`Antigravity 启动器`** 快捷方式、开机静默自启、`agyr` 终端命令与 `agy` CLI 遥测状态栏。

### 第 3 步：导入代理节点 & 登录账号

1. 在 **`代理桥`** 页面点击 **`+ 新增节点`** 或 **`批量导入`**，粘贴你的 SOCKS5 / HTTP 代理（支持 `socks5://user:pass@host:port`、IPv6 等格式）。
2. 在 **`账号`** 页面点击 **`+ 账号导入`**，选择要绑定的节点后点击登录 —— `agy-route` 会自动拉起该账号专属的 Camoufox 隔离浏览器完成 Google OAuth 登录并自动回填额度。

### 第 4 步：从桌面启动 Antigravity

双击桌面的 **`Antigravity 启动器`**（或在 `agy-route` 总览页点击 **`重启 IDE`**），Antigravity 将自动接入 `:18921` 独立三路分流路由。从此切号、轮询接力、查看实时命中域名全部一站搞定。

---

## 🛠️ 进阶玩法

<details>
<summary><b>1. 终端隔离启动器（<code>agyr</code>）与 <code>agy</code> CLI 实时状态栏</b></summary>

在首次向导或 `设置` 中安装 CLI Shim 后，可在任意项目目录的新终端中直接使用：

```powershell
# 使用当前活跃账号的独立代理启动 agy CLI（与 IDE 路由一致时自动复用 :18921 分流）
agyr

# 为指定序号账号绑定短别名（如 alias `a`），之后一键隔离切号并续聊
agy-route-cli cli alias 1 a
agyr-a -c

# 切换到编排顺位的下一个可用账号并继续当前目录会话
agyr next -c
```

同时支持开启官方 `agy` CLI 原生 **`statusLine` 双行实时遥测状态栏**（纯同步极速路径，`<5ms` 启动），直接在输入框下方显示当前模型、上下文进度条、缓存命中率、实时生成速度（`tok/s`）、当前账号与代理节点、以及 `5H / 周` 剩余额度与重置倒计时：

```powershell
agy-route-cli statusline install
agy-route-cli statusline preview
```

</details>

<details>
<summary><b>2. 原生 IDE 前端增强（纯 Rust CDP，零 Node.js）</b></summary>

`agy-route` 内置轻量级纯 Rust WebSocket/CDP 托管宿主（无需安装 Node.js 或外部脚本），可在 **`前端注入`** 页按需开启：

- 编辑器输入框内嵌实时 `5H / 周` 额度指示与上下文使用率环；
- 底部快捷切号栏（仅展示健康可切换账号，支持按 `U+P / Pro / Ultra / Free` 过滤）；
- 实时任务进度追踪、单账号费用/用量归因与健康时间线。

</details>

<details>
<summary><b>3. 接入 MCP Server（Antigravity IDE / Claude Code / Codex CLI）</b></summary>

你可以直接在桌面端 **`MCP`** 页点击右上角 **`复制 JSON`** / **`复制 Codex`** / **`复制给 AI 自动配置`**，或通过命令行一键写入配置（修改前自动生成 `.agy-route.bak` 备份）：

```powershell
# 查看各客户端 MCP 接入状态
agy-route-cli mcp-config status

# 一键安装到 Antigravity / Claude Code / Codex
agy-route-cli mcp-config install antigravity
agy-route-cli mcp-config install claude
agy-route-cli mcp-config install codex
```

手动配置时，stdio 入口为：

```json
{
  "mcpServers": {
    "agy-route": {
      "command": "agy-route-cli",
      "args": ["mcp"]
    }
  }
}
```

</details>

<details>
<summary><b>4. 常用 <code>agy-route-cli</code> 命令速查</b></summary>

```powershell
agy-route-cli ls --ok                 # 查看健康可用账号列表（支持 --json）
agy-route-cli current --json          # 查看当前激活账号与绑定路由
agy-route-cli proxy status --up       # 查看在线代理桥接状态
agy-route-cli launch-ide              # 以独立路由启动 Antigravity IDE
agy-route-cli ide status              # 检查 IDE 代理注入与连接状态
agy-route-cli ide doctor              # 运行完整环境自检诊断
agy-route-cli ide next --dry-run      # 预览下一个接力顺位账号
agy-route-cli ide shortcut install    # 安装/修复桌面「Antigravity 启动器」快捷方式
agy-route-cli autostart on            # 开启开机静默自启

# 跨平台加密同步包（Windows / macOS / Linux）
agy-route-cli bundle export ./sync.agybundle --passphrase <口令>
agy-route-cli bundle inspect ./sync.agybundle
agy-route-cli bundle import ./sync.agybundle --passphrase <口令>

# Linux 无头守护与 256-bit 密钥鉴权 Web 控制台（首次启动自动生成 256-bit 密钥，支持记住可信设备）
agy-route-cli daemon --web 0.0.0.0:18922
agy-route-cli daemon reset-web-key --revoke-devices   # 轮换密钥并踢出全部已信任设备
agy-route-cli daemon print-systemd --web
```

</details>

<details>
<summary><b>5. 从源码编译（Rust ≥ 1.85）</b></summary>

> 编译环境：macOS 12+ (`arm64` / `x86_64`) 或 Windows 10 / 11 (`x64`) + Rust ≥ 1.85（`edition = "2024"`）。

```bash
# 1. 运行全量测试（单元测试 + 真实 TCP 代理桥 E2E + Headless GPUI 测试）
cargo test

# 2. 编译 Release 产物（桌面端 agy-route + 命令行 agy-route-cli）
cargo build --release

# 2b. Linux 无头模式（零 GUI/X11/OpenSSL 依赖，含 2ACP 与内置 Web 控制台）
cargo build --release --no-default-features --bin agy-route-cli

# 3a. macOS 一键打包 agy-route.app + .dmg 安装镜像 + portable.zip
./scripts/package-macos.sh

# 3b. Windows 可选使用 Inno Setup 6 本地打包安装程序
# iscc installer\agy-route.iss
```

</details>

---

## 🔒 安全、隐私与本地化设计

- **100% 本地运行、零遥测**：不收集任何使用统计、不连接任何第三方中转服务器；所有网络请求仅在你配置的代理与官方服务端之间发生。
- **凭据本机加密存储**：数据默认保存在 `~/.agy-route/agy-route.db`（可通过环境变量 `AGY_ROUTE_DATA_DIR` 自定义目录），所有 OAuth Token 与代理账号密码在 Windows 上通过 **Windows DPAPI**、在 macOS 上通过 **CommonCrypto AES-256 + HMAC-SHA256（结合本机硬件指纹密钥派生）** 加密落盘，系统凭据无缝对接 Windows Credential Manager 与 macOS Keychain。
- **Fail-Closed 严格防串 IP**：单号代理桥（`:109XX`）与三路分流的“账号出口”列均采用 Fail-Closed 策略——上游不可达时直接阻断连接，绝不静默降级为本机直连或借用其他账号出口。
- **尊重官方客户端与协议**：IDE 启动、CLI 隔离与 MCP 调度均基于官方客户端、官方 `agy` CLI 与标准代理层实现，不篡改二进制、不绕过官方限额与条款。

---

## ❓ 常见问题 (FAQ)

**Q：Antigravity 新版本已经支持跟随系统代理了，为什么还要用 `Antigravity 启动器`？**  
A：系统代理是全局生效的，只能指向一个出口；而 `Antigravity 启动器` 只给 Antigravity 进程注入 `:18921` 独立路由，让不同账号走各自绑定的独立 IP，且自动把非 Google 流量分流给你的本地跳板，完全不干扰电脑上的浏览器和其他软件。

**Q：我没有 Clash / v2rayN 这类前置跳板，能用吗？**  
A：可以。前置跳板是可选项：如果你的 SOCKS5/HTTP 节点能直连，只需在 `出站路由` 将“非规则默认”设为 `本机直连`，不填前置跳板即可正常使用。

**Q：升级或卸载时提示程序在运行，或者打开后界面还是旧版本？**  
A：`agy-route` 关闭窗口默认最小化到系统托盘以持续守护 `:18921` 路由。`v1.0.0` 安装包已在安装/卸载前自动清理后台托盘进程；如使用便携版覆盖升级，请先右键系统托盘图标选择“退出”。

**Q：多个账号绑定到同一个代理节点会怎样？**  
A：系统允许共用，但建议为高频主力号分配独立出口。当某节点绑定达到 `≥ 3` 个账号时，`代理桥` 页面会自动标出橙/红色拥挤预警，方便你一键展开并改绑。

**Q：如何迁移到新电脑、Linux 服务器或移动便携版目录？**  
A：同机移动便携版程序目录后直接双击 `agy-route.exe`，启动自愈会自动修正快捷方式、自启项与 CLI 路径。跨电脑或跨系统迁移时，推荐使用跨平台加密同步包 `agy-route-cli bundle export ./sync.agybundle`（PBKDF2 60 万轮 + AES-256-GCM 端到端加密），到目标设备执行 `agy-route-cli bundle import ./sync.agybundle` 即可一键迁入代理、账号凭据与接力顺位（跨系统导入会自动适配目标端前置跳板设置）。

---

## 🗺️ Roadmap

- [x] **v1.0.0 (Windows x64)**：单号独立三路分流路由、Camoufox 隔离指纹闭环、CPA 风格额度全景与轮询接力、代理池拥挤度治理、`agyr` 终端隔离 + `statusLine`、并发 MCP Server。
- [x] **v1.1.0 — macOS 原生适配 + 2ACP 多账号无缝聚合 + 安全加固**：
  - **macOS 原生双架构**：完整支持 Apple Silicon (`arm64`) 与 Intel (`x86_64`)，提供原生 `agy-route.app`、`.dmg`、Keychain/CommonCrypto 加密、菜单栏驻留与 POSIX `agyr` 终端隔离；
  - **2ACP 多账号聚合路由**：内置标准 ACP stdio 聚合网关（`agy-route-cli acp`），支持 T3 Code / Orca / OpenClaw (`acpx`) / Zed 一键接入，支持多会话并发隔离与额度触达止损线同线程无缝切号接力；
  - **Antigravity 2.39.0+ 前端注入适配**：纯 Rust CDP Scope Bridge 适配新版闭包打包架构；
  - **深度防关联与防串流加固**：`reqwest` 启用 HTTP/2 + `gzip`/`brotli`、移除切号默认静态 `"hi"` 推理探针、切号冷切自动清理 Electron 追踪态（保留 `User/` 配置与扩展）、注入 `--host-resolver-rules` 与 `NODE_USE_ENV_PROXY=1`、补全 Google 全地区 ccTLD 分流护栏与模式切换断连、切号前无凭据 Google API TLS 预检、单实例与运行中防热切护栏、Camoufox 跨国家换绑自动同步时区/语言；
  - **效率与隐私体验升级**：全新居中 5 栏导航、可组合按模型筛选（`高配可用` 一键过滤）与防同 IP `智能编排`、一键账号隐私脱敏（`Ctrl/Cmd+Shift+M`）、内置 Gemini Web Bridge（[使用手册](./docs/web-bridge-manual.md)），以及 **Cockpit Tools / Antigravity Tools** 双端一键导入。
- [x] **v1.1.1 — Linux 无头版 + 跨端加密同步 + 日常治理与兼容性修复**：
  - **Linux Headless 守护与内置安全 Web 控制台**：`--no-default-features` 零图形依赖构建（`x86_64` / `arm64`）、Linux 原生 AES-256-GCM 存储、`daemon --web` 嵌入式响应式控制台（256-bit 高熵访问密钥零明文存盘、受信任设备持久化绑定与远程踢出、密钥在线轮换、反代源 IP 识别与指数退避防爆破、同源 CSRF/CSP 护栏、公网禁免密护栏、ACP 配置与 Remote SSH 片段）；
  - **跨端加密同步包（`.agybundle`）**：PBKDF2 60 万轮 + AES-256-GCM 跨平台迁移代理、凭据、设备指纹与顺位队列（支持桌面端「设置 → 跨端同步」图形导出/导入、Web 控制台与 CLI），跨系统导入自动重映射本地跳板；
  - **Gemini Web Bridge 自定义反代模式**：支持自建 VPS 公网 HTTPS 域名接入（免装 `cloudflared`，支持客户端侧可选 SSH `-R` 反向转发、端到端 `/mcp` 连通探测与只读 Caddy/Nginx/frpc 模板）；
  - **账号与代理治理升级**：账号卡片一键导出凭据（[#4](https://github.com/weidu12123/agy-route/issues/4)）、账号卡片/列表一键深度验封、账号收藏与地区受限一键改区、TOS 解封复检验活、代理有效负载分离 + 批量解绑异常号、代理粘贴智能识别；
  - **兼容性与稳定性修复**：适配 Antigravity `2.41.1+` 前端注入组件改名（`CompactTooltip` 三级回退匹配）并修复热重试死锁问题。
- [ ] **持续演进**：Linux 桌面端原生系统集成（Keyring / 文件对话框 / 托盘）实测完善、更多路由诊断视图与社区共建特性。

---

## 🤝 贡献者

感谢每一位通过代码、安全审计、测试与建议帮助改进 `agy-route` 的社区贡献者：

<a href="https://github.com/weidu12123/agy-route/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=weidu12123/agy-route" alt="Contributors" />
</a>

| 贡献者 | 主要贡献 |
| :--- | :--- |
| [@weidu12123](https://github.com/weidu12123) | 项目发起与核心架构（独立路由桥、分流引擎、2ACP 聚合、MCP Server、桌面端 UI） |
| [@AnneHtowardshaway](https://github.com/AnneHtowardshaway) | macOS 原生双架构适配（[#1](https://github.com/weidu12123/agy-route/pull/1)）、全仓防关联源码审计（[#2](https://github.com/weidu12123/agy-route/issues/2)）、Google TLS 预检 / 账号隐私脱敏 / Gemini Web Bridge / Cockpit Tools 导入（[#3](https://github.com/weidu12123/agy-route/pull/3)） |

---

## 🙏 致谢与许可

- 内置纯浏览器前端增强模块（`assets/native_ui/`）基于 [WhiteBr1ck/agy-powertools](https://github.com/WhiteBr1ck/agy-powertools)（MIT License）裁剪适配，完整第三方版权声明见 [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md) 与 [assets/native_ui/LICENSE](./assets/native_ui/LICENSE)。
- 隔离指纹浏览器基于开源项目 [Camoufox](https://github.com/daijro/camoufox)；桌面端界面基于 [GPUI](https://www.gpui.rs/) 生态构建。
- 社区交流与支持：[LINUX DO](https://linux.do) — 感谢社区佬友的真实反馈与建议。

> **免责声明**：本项目为独立开源的网络路由与多环境效率工具，与 Google 或 Antigravity 官方无任何隶属或背书关系。请自觉遵守 Google 服务条款与当地法律法规。

本项目基于 [**MIT License**](./LICENSE) 开源。

## 🔗 友链
https://linux.do
