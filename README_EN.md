<div align="center">

<img src="./assets/icons/brand-logo-128.png" alt="agy-route logo" width="84" height="84" />

# agy-route

**Per-Account Isolated Egress Router, Fingerprinted Browser Capsule, and Round-Robin Scheduler for Google Antigravity (Desktop IDE & `agy` CLI)**

Native Rust + GPUI Desktop App · Zero Node.js / Zero Python Runtime · 100% Local

[简体中文](./README.md) · **English**

[![Platform](https://img.shields.io/badge/Platform-Windows%20x64%20%7C%20macOS%20arm64%20%26%20x64-0078D4?style=flat-square)](https://github.com/weidu12123/agy-route/releases)
[![Rust](https://img.shields.io/badge/Built%20with-Rust%20%2B%20GPUI-DEA584?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![License](https://img.shields.io/badge/License-MIT-22C55E?style=flat-square)](./LICENSE)
[![Release](https://img.shields.io/github/v/release/weidu12123/agy-route?style=flat-square&label=Release&color=6366F1)](https://github.com/weidu12123/agy-route/releases)

[Why agy-route?](#-why-agy-route) · [Features](#-features) · [3-Minute Quick Start](#-3-minute-quick-start-windows--macos) · [Advanced](#-advanced) · [Security & Privacy](#-security-privacy--local-first-design) · [FAQ](#-faq) · [Roadmap](#-roadmap)

<br />

<img src="./docs/screenshots/04-dashboard.png" alt="agy-route Dashboard" width="96%" />

</div>

---

## 🎯 Why agy-route?

Official Antigravity works smoothly out of the box for a single account. Once you manage **multiple accounts**, need **clean isolated egress IPs**, want **hands-free quota relay**, or orchestrate parallel **`agy` CLI workers** from Claude Code / Codex, standard setups quickly break down:

| Multi-Account Pain Point | Traditional Setup | How `agy-route` Solves It |
| :--- | :--- | :--- |
| **IP Cross-Contamination & System Proxy Pollution** | Changing the OS proxy affects every app on your machine; sharing one IP across accounts raises risk flags | **Per-Process Isolated Router (`:18921`)**: Locks Google / Antigravity core traffic to each account's dedicated egress (**Fail-Closed**), routes third-party traffic via your local proxy hop, and never touches the OS proxy |
| **Risky Login, Verification & Appeal Flows** | Switching Google accounts in a regular browser leaks cookies, fingerprints, and mismatched IPs | **Built-In Native Camoufox Isolation**: Dedicated browser profile + matching per-account egress for one-click OAuth login, verification, and TOS appeal flows |
| **Opaque Quotas & Interrupted Agent Turns** | Hard to track 5-hour vs. weekly quotas across accounts, and manual switching can kill active conversations | **CPA-Style Quota Visibility + Round-Robin Relay**: Clear Gemini 4 & Claude/GPT 5H/weekly bars with 3-layer anti-interrupt locks that only switch when idle |
| **CLI & Multi-Agent Concurrency** | Difficult to safely share an account pool across terminals or external AI agents without draining primary accounts | **`agyr` CLI Shims + Built-In MCP Server**: Parallel isolated workers with quota stop-loss floor, read-only guardrails, and explicit account whitelists |

---

## ✨ Features

### 1. Account Overview & CPA-Style Quota Visibility

- **Grouped Dual-Window Quotas**: Separately displays **Gemini** (including the Gemini 4 family) and **Claude / GPT** **5-hour** and **weekly** remaining quotas with countdown reset timers, automatically detecting plan tiers and model availability.
- **True Round-Robin Relay**: Click-to-number your preferred relay order; when quota drops below threshold, `agy-route` advances cyclically to the next healthy account (never bouncing back and forth to a recovered head) guarded by a 3-layer anti-interrupt lock (UI activity + read-only SQLite conversation run state + continuous idle grace) so running agents are never cut off mid-turn.
- **Staggered Background Patrol**: Low-frequency control-plane checks track tier changes, quota rollovers, and account health with zero inference overhead.

<div align="center">
  <img src="./docs/screenshots/05-accounts.png" alt="Accounts View with CPA-Style Quota Panels" width="96%" />
</div>

---

### 2. Native Camoufox Browser Isolation (Login · Verify · Appeal)

- **Zero Playwright / Zero Python**: Launches portable Camoufox directly as a native process, with one-click kernel download right inside the onboarding wizard or Settings.
- **Per-Account Profile & Same-Egress Lock**: Every account gets its own isolated profile directory, region-aligned fingerprint, and dedicated `:109XX` single-account proxy bridge (never split, never falls back).
- **Closed-Loop Recovery**: Automatically flags accounts requiring verification or hitting TOS suspension (blocking accidental IDE switches), and provides one-click **`Verify`** / **`Appeal`** actions that open the official Google page directly inside that account's isolated browser and IP.

<table>
  <tr>
    <td width="50%"><img src="./docs/screenshots/01-account-verify.png" alt="Verification needed badge and one-click verify" /></td>
    <td width="50%"><img src="./docs/screenshots/02-account-appeal.png" alt="TOS suspension guardrail and one-click appeal" /></td>
  </tr>
</table>

<div align="center">
  <img src="./docs/screenshots/03-camoufox-appeal.png" alt="Isolated Camoufox opening the official Antigravity appeal page" width="88%" />
</div>

---

### 3. Proxy Bridge Pool & Binding-Load Guardrails

- **Dual-Protocol Native Bridges**: Local HTTP CONNECT + SOCKS5 listeners supporting both **IPv4 and IPv6** upstreams, with optional chaining through a local upstream hop (Clash / FlClash / v2rayN / Xray).
- **Crowding Risk Alerts**: Card and table views show live egress IP, region, latency, and bound-account load, automatically highlighting **`Crowded (≥3)`** nodes; click any binding badge to expand bound accounts and rebind in seconds.
- **Instant Multi-Field Search**: Filter proxies in real time by node name, country, egress IP, port, or **bound account email**.

<div align="center">
  <img src="./docs/screenshots/06-proxies.png" alt="Proxy Bridge Pool and Crowding Alerts" width="96%" />
</div>

---

### 4. `:18921` 3-Way Smart Split Router

Launches Antigravity with per-process proxy injection so your OS proxy stays untouched, with hot-swapping between **Smart Split** and **Global Account Proxy** without restarting the IDE:

- **Account Egress (Fail-Closed)**: Locked guardrail for core Google / Antigravity domains (`googleapis.com`, `google.com`, `antigravity.*`, `gstatic.com`, etc.) and raw public IPs; if the upstream drops, connections fail closed rather than leaking to direct or local hop.
- **Local Hop (Default Fallback)**: Routes third-party MCP servers, GitHub, external APIs, and web traffic through your local proxy client (Clash / FlClash / v2rayN) without burning clean residential IP bandwidth.
- **Direct**: Built-in loopback & private LAN ranges plus custom direct-bypass domains for intranet or domestic services.

<div align="center">
  <img src="./docs/screenshots/07-routing.png" alt="3-Way Smart Split Routing Engine" width="96%" />
</div>

---

### 5. Concurrent Multi-Account MCP Server (Claude Code / Codex / Cursor / IDE)

Ships with a standard JSON-RPC 2.0 stdio MCP server (`agy-route-cli mcp`) exposing 6 tools (`agy_list_accounts`, `agy_run`, `agy_spawn`, `agy_status`, `agy_wait`, `agy_kill`) so any MCP-compatible AI client can dispatch parallel, isolated official `agy` CLI workers:

- **Strict Isolation**: Each worker runs over its account's dedicated `:109XX` Fail-Closed bridge with a brief RAII Keyring lease/restore handshake that never disrupts your active IDE session.
- **Safety Guardrails**: Configurable **quota stop-loss floor** (default `≤ 20%` halts MCP dispatch to preserve primary accounts), **default read-only `--mode plan` + global read-only lock**, and **per-account exposure whitelist**.
- **One-Click Setup**: Built-in JSON / Codex TOML copy buttons and an AI auto-setup prompt.

<div align="center">
  <img src="./docs/screenshots/08-mcp.png" alt="MCP Server Quota Guardrails and Account Pool" width="96%" />
</div>

---

## 🚀 3-Minute Quick Start (Windows & macOS)

> **Requirements**: **macOS 12+** (Apple Silicon `arm64` / Intel `x86_64`) or **Windows 10 / 11** (`x64`) with official [Google Antigravity](https://antigravity.google/) installed.

### Step 1: Download & Install

Grab the latest build for your OS from [**Releases**](https://github.com/weidu12123/agy-route/releases) (built automatically on GitHub Actions runners with SHA256 checksums):

- **macOS (Apple Silicon & Intel)**:
  - **DMG Installer**: `agy-route-vX.Y.Z-macos-arm64.dmg` (or `macos-x86_64.dmg`) — open the image and drag `agy-route.app` into `Applications`. (For ad-hoc signed builds, right-click → Open on first launch or run `xattr -cr /Applications/agy-route.app`.)
  - **Portable ZIP**: `agy-route-vX.Y.Z-macos-<arch>-portable.zip` containing `agy-route.app` and `agy-route-cli`.
- **Windows (x64)**:
  - **Installer (Recommended)**: `agy-route-vX.Y.Z-windows-x86_64-setup.exe` — zero-UAC user-level install to `%LOCALAPPDATA%\Programs\agy-route\`.
  - **Portable ZIP**: `agy-route-vX.Y.Z-windows-x86_64-portable.zip` — extract anywhere and run `agy-route.exe`.

### Step 2: Complete the First-Run Wizard

On first launch, a clean single-screen onboarding modal walks you through setup (re-openable anytime from the top of `Settings → General & Tray`):

1. **Auto-Detect**: Locates Antigravity IDE and `agy` CLI automatically.
2. **Install Camoufox**: Click **One-Click Install** to download the portable isolated browser (supports your selected local proxy for faster download).
3. **Select Local Hop (Optional)**: Detects running Clash / FlClash / v2rayN / Xray ports on localhost.
4. **Enable Shortcuts**: Optionally create the desktop **`Antigravity 启动器`** launcher, silent autostart, `agyr` CLI shims, and the `agy` CLI telemetry `statusLine`.

### Step 3: Import Proxies & Sign In

1. Open **Proxies** (`代理桥`) and add or batch-import your SOCKS5 / HTTP endpoints (`socks5://user:pass@host:port`, IPv4/IPv6).
2. Open **Accounts** (`账号`) → **`+ Import Account`**, bind a proxy node, and launch the isolated Camoufox browser to complete Google OAuth sign-in.

### Step 4: Launch Antigravity via Desktop Launcher

Double-click the desktop **`Antigravity 启动器`** shortcut (or click **Restart IDE** in Dashboard). Antigravity launches directly wired into `:18921` without altering Windows system proxy settings.

---

## 🛠️ Advanced

<details>
<summary><b>1. Isolated Terminal Launcher (<code>agyr</code>) & Live <code>agy</code> CLI Telemetry Bar (<code>statusLine</code>)</b></summary>

Once CLI shims are installed, use `agyr` from any project directory in a new terminal:

```powershell
# Launch `agy` CLI using the active account's isolated proxy (reuses :18921 split routing when matching IDE)
agyr

# Assign a short alias (e.g. `a`) to account #1, then switch & resume conversation in one command
agy-route-cli cli alias 1 a
agyr-a -c

# Advance to the next account in relay order and resume the current workspace session
agyr next -c
```

You can also enable the native 2-line ANSI telemetry bar (`statusLine`, sync fast-path `<5ms` startup) directly below the `agy` prompt showing model, context usage bar, cache hit rate, live `tok/s`, active account & proxy, and `5H / weekly` remaining quotas:

```powershell
agy-route-cli statusline install
agy-route-cli statusline preview
```

</details>

<details>
<summary><b>2. Pure-Rust Native IDE Enhancer (Zero Node.js)</b></summary>

`agy-route` embeds a lightweight pure-Rust RFC 6455 CDP host (no Node.js runtime required) configurable under the **IDE Enhance** (`前端注入`) tab:

- Live `5H / weekly` quota & context rings inside the IDE composer;
- Bottom-left quick switcher showing only healthy switchable accounts (`U+P / Pro / Ultra / Free` filters);
- Real-time task progress trail, per-account cost/usage attribution, and health timeline.

</details>

<details>
<summary><b>3. Connecting the MCP Server (Antigravity IDE / Claude Code / Codex CLI)</b></summary>

Copy the ready-made snippet from the **MCP** tab, or install via CLI (automatically creates a `.agy-route.bak` backup before editing):

```powershell
agy-route-cli mcp-config status
agy-route-cli mcp-config install antigravity
agy-route-cli mcp-config install claude
agy-route-cli mcp-config install codex
```

Manual stdio configuration:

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
<summary><b>4. Useful <code>agy-route-cli</code> Commands</b></summary>

```powershell
agy-route-cli ls --ok                 # List healthy accounts (supports --json)
agy-route-cli current --json          # Show active account and bound egress route
agy-route-cli proxy status --up       # Check online proxy bridges
agy-route-cli launch-ide              # Launch Antigravity IDE with isolated routing
agy-route-cli ide status              # Inspect IDE proxy injection status
agy-route-cli ide doctor              # Run full environment diagnostics
agy-route-cli ide next --dry-run      # Preview next relay candidate
agy-route-cli ide shortcut install    # Install/repair desktop launcher shortcut
agy-route-cli autostart on            # Enable silent minimized startup

# Cross-platform encrypted sync bundle (Windows / macOS / Linux)
agy-route-cli bundle export ./sync.agybundle --passphrase <passphrase>
agy-route-cli bundle inspect ./sync.agybundle
agy-route-cli bundle import ./sync.agybundle --passphrase <passphrase>

# Linux headless daemon & 256-bit key-authenticated Web Console (auto-generates 256-bit key on first boot, remembers trusted devices)
agy-route-cli daemon --web 0.0.0.0:18922
agy-route-cli daemon reset-web-key --revoke-devices   # Rotate key and revoke all trusted devices
agy-route-cli daemon print-systemd --web
```

</details>

<details>
<summary><b>5. Build from Source (Rust ≥ 1.85)</b></summary>

> Requires **macOS 12+** (`arm64` / `x86_64`) or **Windows 10 / 11 (x64)** and **Rust ≥ 1.85** (`edition = "2024"`).

```bash
# 1. Run full test suite (unit + real-TCP bridge E2E + headless GPUI UI tests)
cargo test

# 2. Build release binaries (GUI + CLI)
cargo build --release

# 2b. Linux headless build (zero GUI/X11/OpenSSL deps, includes 2ACP + built-in Web Console)
cargo build --release --no-default-features --bin agy-route-cli

# 3a. Package macOS .app bundle, .dmg disk image & portable ZIP
./scripts/package-macos.sh

# 3b. Optional (Windows): package installer locally with Inno Setup 6
# iscc installer\agy-route.iss
```

</details>

---

## 🔒 Security, Privacy & Local-First Design

- **100% Local, Zero Telemetry**: No analytics, no tracking, no third-party relay servers. Traffic only flows between your configured proxies and official endpoints.
- **OS-Level Credential Encryption**: Data is stored locally at `~/.agy-route/agy-route.db` (override via `AGY_ROUTE_DATA_DIR`), with all OAuth tokens and proxy credentials encrypted via **Windows DPAPI** on Windows and **CommonCrypto AES-256 + HMAC-SHA256 (machine-bound key derivation)** on macOS, integrating natively with Windows Credential Manager and macOS Keychain.
- **Strict Fail-Closed Isolation**: Both `:109XX` single-account bridges and the `:18921` Account Egress lane fail closed on upstream errors — never silently falling back to direct connections or another account's IP.
- **Official Client & Protocol Compliance**: IDE launching, CLI isolation, and MCP orchestration operate purely through the official Antigravity client, unmodified `agy` CLI, and standard proxy protocols — no binary patching or quota circumvention.

---

## ❓ FAQ

**Q: Recent Antigravity versions follow the OS proxy natively — why still use the desktop launcher?**  
A: The OS proxy is global and can only point to a single exit. Launching Antigravity via `agy-route` injects `:18921` only into the Antigravity process so each account uses its own dedicated IP while third-party traffic splits cleanly to your local hop — leaving all other apps untouched.

**Q: Can I use `agy-route` without Clash / v2rayN?**  
A: Yes. The local hop is completely optional. If your SOCKS5/HTTP proxies are directly reachable, simply set the fallback route in **Routing** (`出站路由`) to **Direct** (`本机直连`) and leave the local hop empty.

**Q: Why did I still see the old UI after reinstalling or upgrading?**  
A: Closing the window minimizes `agy-route` to the system tray to keep `:18921` alive. The `v1.0.0` installer automatically terminates background tray instances before upgrading/uninstalling; if upgrading the portable ZIP manually, right-click the tray icon and choose **Quit** first.

**Q: What happens if multiple accounts share one proxy node?**  
A: It is supported, though dedicated exits are recommended for primary accounts. Nodes bound to `≥ 3` accounts are flagged as **Crowded** in the Proxies view so you can expand and rebind accounts quickly.

**Q: Can I move the portable folder or migrate to another PC / Linux host?**  
A: Moving the portable folder on the same machine is seamless — startup self-healing refreshes shortcuts, autostart, and CLI paths automatically. To migrate across machines or operating systems, export an encrypted sync bundle via `agy-route-cli bundle export ./sync.agybundle` (PBKDF2 600k + AES-256-GCM) and run `agy-route-cli bundle import ./sync.agybundle` on the target host (cross-OS imports automatically remap incompatible local proxy hops).

---

## 🗺️ Roadmap

- [x] **v1.0.0 (Windows x64)**: Per-account `:18921` 3-way split router, Camoufox isolated login/verify/appeal loop, CPA-style quota visibility & round-robin relay, proxy crowding guardrails, `agyr` CLI isolation + `statusLine`, concurrent MCP Server.
- [x] **v1.1.0 — Native macOS + 2ACP Aggregator + Anti-Correlation Hardening**:
  - **Native macOS (arm64 & x86_64)**: `agy-route.app`, `.dmg`, macOS Keychain & CommonCrypto encryption, menu bar tray, LaunchAgent autostart, and POSIX `agyr` CLI shims.
  - **2ACP Multi-Account Aggregator (`agy-route-cli acp`)**: One-click onboarding for T3 Code, Orca, OpenClaw (`acpx`), and Zed with per-account isolated sessions and proactive quota-floor same-thread seamless failover.
  - **Antigravity 2.39.0+ Compatibility**: Pure-Rust CDP Scope Bridge supporting closed-bundle frontend injection.
  - **Anti-Correlation & Fail-Closed Hardening**: HTTP/2 + `gzip`/`brotli` client stack, removal of default static `"hi"` probe on switch/refresh, cold-switch Electron tracking-state cleanup (preserving `User/` & extensions), `--host-resolver-rules` + `NODE_USE_ENV_PROXY=1`, Google regional ccTLD split guardrails + active connection reset on mode change, credential-free Google TLS preflight, single-instance & hot-switch guardrails, and Camoufox region-sync on proxy rebind.
  - **UX & Ecosystem**: Model-capability filter & anti-same-IP Smart Arrange, one-click privacy masking (`Ctrl/Cmd+Shift+M`), Gemini Web Bridge ([manual](./docs/web-bridge-manual.md)), and one-click **Cockpit Tools / Antigravity Tools** account import.
- [x] **v1.1.1 — Linux Headless + Cross-Platform Sync + Quality-of-Life & Compatibility Fixes**:
  - **Linux Headless Daemon & Built-In Secure Web Console**: Zero-GUI `--no-default-features` builds (`x86_64` & `arm64`), native Linux AES-256-GCM credential storage, and embedded responsive Web Console (`daemon --web`) with zero-plaintext 256-bit access keys, persistent trusted-device binding & remote revocation, online key rotation, reverse-proxy client IP exponential backoff rate limiting, same-origin CSRF/CSP guardrails, public no-auth block, and ACP / Remote SSH snippets.
  - **Cross-Platform Encrypted Sync Bundle (`.agybundle`)**: PBKDF2 (600k) + AES-256-GCM migration of proxies, OAuth credentials, device profiles, and relay order via Desktop GUI (`Settings → Cross-Device Sync`), Web Console, and CLI, with automatic cross-OS local-hop remapping.
  - **Gemini Web Bridge Custom Reverse Proxy Mode**: Bring-Your-Own-VPS HTTPS domain support (no `cloudflared` required, optional client-side `ssh -N -R` forwarding, end-to-end `/mcp` probe, and read-only Caddy/Nginx/frpc templates).
  - **Account & Proxy Quality-of-Life**: Per-account credential export ([#4](https://github.com/weidu12123/agy-route/issues/4)), one-click deep ban probe on account cards & table rows, starred accounts & one-click Google region-change link, TOS unban re-probe, active vs. dead proxy load split + unbind-dead, and smart proxy paste import.
  - **Compatibility & Stability**: Adapted frontend injection to Antigravity `2.41.1+` (`CompactTooltip` 3-tier fallback matching) and fixed CDP hot-retry deadlock on stale compatibility errors.
- [ ] **Ongoing**: Native Linux Desktop integration & testing (Keyring / file dialogs / tray), enhanced routing diagnostics, and community-requested improvements.

---

## 🤝 Contributors

Thanks to everyone who has contributed code, security audits, testing, and ideas to `agy-route`:

<a href="https://github.com/weidu12123/agy-route/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=weidu12123/agy-route" alt="Contributors" />
</a>

| Contributor | Key Contributions |
| :--- | :--- |
| [@weidu12123](https://github.com/weidu12123) | Project creator & core architecture (isolated proxy bridge, split router, 2ACP aggregator, MCP server, desktop UI) |
| [@AnneHtowardshaway](https://github.com/AnneHtowardshaway) | Native macOS arm64 & x86_64 support ([#1](https://github.com/weidu12123/agy-route/pull/1)), source-level anti-correlation audit ([#2](https://github.com/weidu12123/agy-route/issues/2)), Google TLS preflight / privacy masking / Gemini Web Bridge / Cockpit Tools import ([#3](https://github.com/weidu12123/agy-route/pull/3)) |

---

## 🙏 Acknowledgements & License

- Embedded pure-browser IDE enhancement modules (`assets/native_ui/`) are adapted from [WhiteBr1ck/agy-powertools](https://github.com/WhiteBr1ck/agy-powertools) under the MIT License (see [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md) and [assets/native_ui/LICENSE](./assets/native_ui/LICENSE)).
- Isolated browser workflows are powered by [Camoufox](https://github.com/daijro/camoufox); desktop UI is built with [GPUI](https://www.gpui.rs/).
- Community & Discussions: [LINUX DO](https://linux.do) — thanks to the community for early testing and feedback.

> **Disclaimer**: `agy-route` is an independent open-source routing and multi-environment utility and is not affiliated with or endorsed by Google or Antigravity. Please comply with Google's Terms of Service and applicable laws.

Released under the [**MIT License**](./LICENSE).
