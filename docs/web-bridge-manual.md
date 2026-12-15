# agy-route「Web 桥接」使用手册（Gemini Bridge + Camoufox 物理隔离工作台）

本手册介绍如何在 `agy-route` 中安全使用 **Gemini Bridge + Camoufox 单号物理隔离工作台**，让 Gemini 网页版（`gemini.google.com`）在受控审批下读写本机代码仓库、查看 Git 状态与执行本地命令，同时最大限度规避 Google 账号关联与自动化风控。

---

## 一、隔离与防封号工作原理

```mermaid
flowchart LR
    subgraph IsolatedBrowser["Camoufox 单号隔离窗口"]
        Profile["独立 Profile + 固定 macOS 指纹"]
        Addon["预挂载 Gemini Bridge 扩展"]
        GeminiWeb["gemini.google.com/app"]
    end

    subgraph AgyRoute["agy-route 桌面端托管"]
        ProxyPort[":109XX 单号专属代理<br/>(Fail-Closed + TLS 预检)"]
        NativeHost["Native Messaging (本机 stdio)<br/>零公网控制端口"]
        BridgeSvc["gemini-bridge 本地服务 (:47645)"]
        Tunnel["cloudflared HTTPS 隧道"]
    end

    GoogleMCP["Google 云端官方 Connected Apps"]

    GeminiWeb <-->|"强制单号固定出口"| ProxyPort
    Addon <-->|"仅传本地审批与权限策略"| NativeHost <--> BridgeSvc
    GeminiWeb <-->|"正常网页对话"| GoogleMCP
    GoogleMCP -->|"官方标准远程 MCP (/mcp)"| Tunnel --> BridgeSvc
```

### 必须遵守的 3 条防封号铁律

| 序号 | 防封铁律 | 说明 |
| :---: | :--- | :--- |
| **1** | **单号单出口 + 固定指纹（已由 `agy-route` 自动保障）** | 每次从「Web 桥接」打开某账号的隔离窗口，都会复用该账号专属的 `:109XX` 代理端口与持久化的 `camoufox-fingerprint.json`（原生 macOS 特征），绝不随机跳指纹、绝不跨 OS 伪装触发异常 Canvas 噪点；出口不可达时直接拦截启动（Fail-Closed）。 |
| **2** | **严禁开启扩展内「自动跳过网页权限确认」** | 扩展用 DOM 脚本自动代点 Google 原生授权弹窗违反 Google Connected Apps 政策。**正确合规做法**：在 Gemini 网页左侧/底部 **「更多 → 自定义（More → Customize）」** 中找到你绑定的 MCP 连接器，将其设为官方原生的 **「始终允许（Always allow）」**，并保持扩展里的「自动跳过网页权限确认」与「完全放开」处于**关闭**状态。 |
| **3** | **专号专用 + 最小目录授权** | 建议在「账号」页选一个独立的 Google 工作号/小号专门跑网页桥接（不要与日常主力浏览器混登）；本机只登记当前需要协作的项目文件夹，写入、删除与命令执行保持默认的 **「每次询问（审批）」**。 |

---

## 二、首次启用 4 步曲（约 1 分钟）

### 第 1 步：打开「Web 桥接」并确认组件全绿
1. 打开 `/Applications/agy-route.app`，点击顶栏导航的 **「Web 桥接」**（位于 `MCP` 与 `前端注入` 之间）。
2. 查看顶部卡片的 4 个状态灯（**Camoufox 隔离内核**、**Gemini Bridge 服务**、**Firefox 扩展 & NativeHost**、**Cloudflared 隧道**）：
   - 正常情况下 4 项均为绿灯 **「已就绪」**；
   - 若未来换机或某项缺失，点击右上角 **「一键安装 / 修复组件」** 即可自动补齐。

### 第 2 步：启动隧道并复制 `/mcp` 接入地址
1. 在 **「1. 本机 MCP 服务 & Cloudflare HTTPS 隧道控制」** 卡片中，`审批同轮等待` 保持默认的 **`30s (推荐)`**。
2. 点击 **「启动隧道与 MCP 服务」**，等待约 4～6 秒，地址栏会自动亮绿灯并显示形如：
   ```text
   https://xxxx-xxxx-xxxx.trycloudflare.com/mcp
   ```
3. 点击右侧 **「复制 `/mcp` 地址」**。

### 第 3 步：拉起单号同出口隔离浏览器
1. 在 **「2. 单号同出口 Camoufox 隔离浏览器启动台」** 卡片中，找到你要使用的 Google 账号（确认其绑定的 `:109XX` 出口正常在线）。
2. 点击该账号右侧的 **「隔离打开 Gemini」**：
   - `agy-route` 会先对该账号的 `:109XX` 出口执行一次无凭据 Google TLS 握手预检；
   - 预检通过后自动拉起专属隔离 Camoufox 窗口，自动挂载好 `Gemini Bridge` 扩展并直达 `https://gemini.google.com/app`。

### 第 4 步：在 Gemini 网页完成首次连接与配对批准
1. 在弹出的隔离 Camoufox 窗口中登录该 Google 账号。
2. 在 Gemini 网页的自定义应用 / MCP 连接设置中，新增一个连接器并粘贴刚才复制的 `https://.../mcp` 地址。
3. 发起连接后，浏览器页面会显示一串**首次配对码**：
   - 回到 `agy-route`「Web 桥接」页，把配对码粘贴进输入栏，点击 **「批准网页配对码」**；
   - 回到隔离浏览器完成确认并**刷新一次 `gemini.google.com/app`**。
4. 刷新后，Gemini 页面顶部会出现 **Gemini Bridge 灵动岛控制条（亮绿灯）**，代表本机双向链路已完全打通！
   - 顺手在 Gemini 网页 **「更多 → 自定义」** 中把该连接器设为官方 **「始终允许」**。

---

## 三、日常对话与代码读写操作指南

### 1. 管理允许 Gemini 访问的本地项目目录
在 `agy-route`「Web 桥接」页底部的 **「3. 已授权本机受控项目目录」** 卡片中：
- **添加项目**：点击 **「选择文件夹登记…」** 弹出访达选目录（或在输入框填路径点 **「按路径登记」**）。**即使隧道正在运行，也可以零停机热添加/热移除，不会断开当前的临时隧道网址**。
- **默认测试沙盒**：本机已预置 `gemini-bridge-sandbox`（`~/Code/gemini-bridge-sandbox`），建议首次配对后先用它试手。

### 2. 在新对话中激活本机工具
Gemini 网页为了节省上下文，每次新开聊天默认不会自动挂载自定义连接器：
1. 点击网页内灵动岛上的 **「激活工具」** 按钮（或者在 Gemini 聊天输入框敲 `@` 选中你的连接器），输入框开头会自动挂上官方 MCP 芯片；
2. 输入指令即可，例如：
   - 只读探查：`查一下当前默认本机项目目录里有哪些文件，读一下 README.md`
   - 审批写入：`在当前项目新建一个 hello.md 写入一行测试文本`

### 3. 页内 Diff 审阅与逐次放行
- 当 Gemini 请求**修改/新建文件、删除文件（仅移入 macOS 废纸篓，绝不永久删除）或执行终端命令**时，网页对话流内会弹出紧凑的本地审批卡片：
  - 可点开折叠区直接核对文件改动 **Diff** 或高亮显示的 **命令行与执行目录**；
  - 点击 **「允许一次」**：由于开启了 `30s` 审批同轮等待，30 秒内点击批准，工具结果会在当前这一轮对话直接返回给 Gemini 继续推进；
  - 点击 **「拒绝」**：立即拦截本次本机写入或命令执行；
  - 命令正在运行时，也可随时在灵动岛活动列表中一键中止整棵子进程树。

---

## 四、命令行管理速查（`agy-route-cli bridge`）

除了桌面图形界面，你也可以在终端通过 `agy-route-cli` 执行全部管理操作：

```bash
# 1. 查看四大隔离组件、隧道状态与已登记项目清单（支持 --json）
agy-route-cli bridge status

# 2. 经指定账号的专属 :109XX 出口拉起预装扩展的隔离 Camoufox 直达 Gemini Web
agy-route-cli bridge open 2
# 或按邮箱指定：
agy-route-cli bridge open your-alt-account@gmail.com

# 3. 登记 / 设为默认 / 移除受控本地项目目录（服务在线时自动走零停机热更新）
agy-route-cli bridge add-project ~/Code/my-work-repo --default
agy-route-cli bridge remove-project gemini-bridge-sandbox

# 4. 批准网页首次配对码
agy-route-cli bridge approve <网页显示的配对码>

# 5. 在终端前台单独运行受管服务（遵循界面所选模式：CF 临时 / CF 固定 / 自定义反代，按 Ctrl+C 优雅停止）
agy-route-cli bridge tunnel
# 或别名：
agy-route-cli bridge serve

# 6. 一键端到端连通性自检（校验本机端口 + 公网 HTTPS 证书与反代回源，支持 --json）
agy-route-cli bridge probe

# 7. 一键校验或自动修复缺失组件（自定义反代模式默认跳过 cloudflared，如需补装可加 --with-cloudflared）
agy-route-cli bridge install
```

---

## 五、三种公网接入模式与常见问题（FAQ）

1. **Q：如何摆脱 Cloudflare 临时隧道重启换域名，或者改用自己的 VPS 固定域名？**
   在「Web 桥接 → 1. 本机 MCP 服务 & 公网 HTTPS 接入」可直接切换 3 种模式：
   - **CF 临时隧道（默认）**：零配置试用，每次重启会分配新的 `*.trycloudflare.com` 域名。
   - **CF 固定域名（零 VPS、免费）**：在 Cloudflare Zero Trust 后台建一个 Tunnel 指向 `http://127.0.0.1:47645`，将固定 HTTPS 域名和 `Tunnel Token` 填入界面保存即可（Token 仅存本机且不在界面明文回显），重启永远固定同一 `/mcp` 地址。
   - **自定义反代（完全脱离 Cloudflare）**：适合已有 VPS + 域名的用户，**无需安装 `cloudflared`**：
     1. 填入你自己的固定 HTTPS 域名（如 `https://mcp.example.com`）并点击「启动本地 MCP 服务」（底层以 `gemini-bridge serve --origin` 仅监听本机 `127.0.0.1:47645`）；
     2. 由你自己在 VPS 上用 Caddy / Nginx（签发正规 CA HTTPS 证书）反代至回环端口（界面内置只读 `Caddyfile` / `Nginx` / `手动 SSH` / `frpc` 参考片段可一键复制，**`agy-route` 绝不主动修改用户 VPS 任何配置**）；
     3. 可按需用你现有的 `frp` / Tailscale / 手动 SSH，或开启界面里的**可选开关「由本机托管 SSH 反向转发」**（仅本机发起纯客户端 `ssh -N -R 127.0.0.1:<远端端口>:127.0.0.1:47645`，要求已配置 SSH 免密公钥）；
     4. 点击地址栏右侧 **「检测连通」**（或运行 `agy-route-cli bridge probe`）即可端到端验证本机监听、公网 TLS 证书和反代回源是否打通；
     5. 固定域名就绪后，多个隔离 Camoufox 账号均可绑定同一固定 `/mcp` 入口，额度用完直接换号窗口接力，无需再改隧道配置。

2. **Q：点击「启动隧道与 MCP 服务」后，如果因为网络波动迟迟刷不出 `trycloudflare.com` 地址怎么办？**
   - 本机默认采用直连 `--protocol http2`（TCP 443）连接 Cloudflare Edge（实测约 4.7 秒就绪）。若当前网络环境直连 Cloudflare 受阻，只需打开卡片下方的开关 **「Cloudflared 隧道经本机代理出站」**，再点一次 **「重启隧道」**，它会自动借道本机健康代理连接 Cloudflare（同时自动绕过 `127.0.0.1` 回环）。

3. **Q：打开隔离浏览器后没看到页面顶部的 Gemini Bridge 灵动岛？**
   - 检查两点：① 是否访问的是 `https://gemini.google.com/app`（扩展出于最小权限安全设计，**仅**在 `https://gemini.google.com/*` 域名下注入，其他网站完全静默）；② 如果该账号的 Camoufox 窗口在未开启「默认挂载 Bridge 扩展」前就已经开着了，先彻底关闭该账号的 Camoufox 窗口，再从「Web 桥接」页重新点一次 **「隔离打开 Gemini」** 即可完成冷启动挂载。

4. **Q：点击「隔离打开 Gemini」提示「已拦截打开隔离窗口：无法完成 Google TLS 握手」？**
   - 这是 `agy-route` 的 **Fail-Closed 防风控保护**生效了：说明该账号当前绑定的上游代理节点暂时断流或超时。请先在你的代理工具（如 FlClash）中为该槽位切换健康节点，或在 `agy-route`「账号」页将该号改绑到在线绿灯的 `:109XX` 节点后再打开，避免账号在半断网状态下反复重连触发异常检测。
