<div align="center">

<img src="public/icon.png" width="104" height="104" alt="Kivio Desktop">

# Kivio Desktop

**Local Multi-CLI Orchestration Workbench · Pure Rust Agent Engine · Screen-Level AI Assistant**

[![Release](https://img.shields.io/github/v/release/ZMGID/kivio?style=flat-square&color=4f46e5&label=release)](https://github.com/ZMGID/kivio/releases/latest)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-64748b?style=flat-square)](https://github.com/ZMGID/kivio/releases/latest)
[![Engine](https://img.shields.io/badge/engine-Tauri%202%20%2B%20Rust-ea580c?style=flat-square)](https://tauri.app/)
[![Installer](https://img.shields.io/badge/installer-~33%20MiB-0d9488?style=flat-square)](https://github.com/ZMGID/kivio/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/ZMGID/kivio/total?style=flat-square&color=0ea5e9)](https://github.com/ZMGID/kivio/releases/latest)
[![License](https://img.shields.io/badge/license-GPL--3.0-2563eb?style=flat-square)](LICENSE)

[简体中文](README.md) · **English** · [Release Notes](docs/releases/v4.0.5.md) · [Changelog](https://github.com/ZMGID/kivio/releases)

[Download](#download--installation) · [CLI Orchestration](#1-local-multi-cli-control-plane--orchestration) · [Rust Benchmarks](#2-pure-rust-built-in-agent--resource-discipline) · [Translate & Lens](#3-screen-level-ai-translation-ocr--lens) · [Hotkeys](#default-hotkeys) · [Development](#development) · QQ **1104450740**

<br>

<img src="docs/screenshots/chat-client.png" width="920" alt="Kivio Desktop Unified Workbench and Diff Review">

</div>

Keep using Claude Code, Codex, or Antigravity already installed on your machine — Kivio packs **10+ local coding CLI orchestration**, a **pure Rust built-in Agent engine**, and always-on **translation, screenshot OCR, and Lens visual Q&A** into a single **~33 MiB** native desktop app for macOS and Windows. No Kivio account required; bring your own subscriptions or API keys with all chats and notes stored locally.

## ❤️ Sponsor

> Interested in sponsoring Kivio? Reach out via [GitHub Issues](https://github.com/ZMGID/kivio/issues) or QQ group **1104450740**.

<details open>
<summary>Sponsors (click to collapse)</summary>

<table>
<tr>
<td width="88" align="center" valign="middle">
<a href="https://crab-ai.net/register?aff=KIVIO"><img src="docs/sponsors/crab-ai.png" alt="Crab-ai" width="56"></a>
</td>
<td valign="middle">
Thanks to <strong>Crab-ai</strong> for sponsoring this project. Crab-ai offers a unified model API gateway so you can access multiple leading models with one API key. <a href="https://crab-ai.net/register?aff=KIVIO">Sign up for Crab-ai →</a>
</td>
</tr>
</table>

</details>

---

## 1. Local Multi-CLI Control Plane & Orchestration

Use any supported coding CLI installed on your computer inside one unified workspace to switch models, review code changes, and coordinate tasks across agents.

<table>
<tr>
<th width="50%" align="center">Switch Local CLIs & Delegate Cross-Agent Reviews</th>
<th width="50%" align="center">Manage Per-CLI Models & Relay Profiles</th>
</tr>
<tr>
<td width="50%" align="center"><img src="docs/screenshots/cli-orchestration.png" width="100%" alt="Cross-CLI Orchestration and Model Picker"></td>
<td width="50%" align="center"><img src="docs/screenshots/settings.png" width="100%" alt="Local CLI Management"></td>
</tr>
</table>

- **10 Local External CLI Agents** — Auto-detects `Claude Code`, `Codex CLI`, `Antigravity`, `Gemini CLI`, `OpenCode`, `Grok CLI`, `Kimi CLI`, `Pi`, `Hermes`, and `DeepSeek Harness`; import existing native sessions and continue them in their original working directory.
- **Non-Invasive Relay & Env Overrides** — Import profiles from `cc-switch` or attach per-CLI custom providers and environment variables that **apply only to Kivio-spawned processes**, leaving your global `~/.claude` and `~/.codex` files untouched.
- **Cross-CLI Delegation & Voice Dispatch** — Through the built-in `Kivio-server` local MCP bus, ask Codex to delegate an independent diff review to Antigravity (grouping child threads beneath the parent); dispatch tasks across projects via real-time voice orchestration or paired devices.
- **Git Worktree Isolation & Right Review Dock** — Isolate parallel agent work in separate Git worktrees; post-turn file-change cards open directly into the right Dock's file tree, inline Git diff, commit/branch controls, and integrated terminal.

---

## 2. Pure Rust Built-in Agent & Resource Discipline

Alongside external CLIs, Kivio includes its own standalone Rust engine, [`kivio-agent-sdk`](crates/kivio-agent-sdk/README.md). When calling API keys, custom relays, or local endpoints (Ollama / vLLM / LM Studio), the entire tool loop and up to **32 concurrent sub-agents** run natively in-process without Node.js or Python overhead — supporting side-by-side multi-model answers and automatic multi-key failover.

| Metric | Kivio (Tauri 2 + Rust) | Comparison Baseline | Notes |
| :--- | :---: | :---: | :--- |
| **Installer & App Size** | **32.6 MiB** `.dmg` (**82 MiB** `.app`) | 200–500+ MiB in Electron peers | Uses native OS WebViews with zero bundled Chromium or Node |
| **2-Turn SSE Tool Loop** | **6.89 ms** / **4.48 MiB** peak | Python `45.4 ms` · Node `67.4 ms` / `29.6 MiB` | Apple M4 loopback SSE + JSON Schema check (**6.6–9.8× faster**) |
| **32 Concurrent Sub-Agents** | **2.20 ms** / **6.25 MiB** peak | Node single-process `82.3 ms` / `43.1 MiB` | **37× faster**, adding only **~67 KiB** per extra sub-agent |
| **History & Tray Memory Caps** | **60-msg** tail · **20** live segments | `36,095` DOM nodes unpaged (1k steps) | Capped at **456** DOM nodes; closing chat frees the WebView |

> Note: Benchmarks were measured over loopback on Apple M4 (16 GB, `rustc 1.99.0 --release` / `Node v24.15` / `Python 3.14`, median of 15 warm runs, peak footprint via `/usr/bin/time -l`) using [`crates/kivio-agent-sdk/examples`](crates/kivio-agent-sdk/examples).

---

## 3. Screen-Level AI: Translation, OCR & Lens

Always ready in the system tray — translate or inspect anything on screen via global hotkeys without switching apps:

<table>
<tr>
<th width="50%" align="center">Lens Freeze-Screen Annotation & Visual Q&A</th>
<th width="50%" align="center">Screenshot OCR Translation Overlay</th>
</tr>
<tr>
<td width="50%" align="center"><img src="docs/screenshots/lens-formula-extraction.gif" width="100%" alt="Lens Formula Extraction"></td>
<td width="50%" align="center"><img src="docs/screenshots/screenshot-translation.png" width="100%" alt="Screenshot Translation"></td>
</tr>
</table>

- **Four Translation Modes** — Floating bilingual **Quick Translate**, cross-app **Selection Translate**, **Screenshot OCR Translate**, and **In-Place Replace Translate** (painting translated text directly back over the original layout).
- **Lens Capture & Handoff** — Freeze the screen, select a region or window, annotate with arrows, rectangles, or mosaic blur, ask multi-turn visual questions, and hand the capture + thread straight back to the main chat window.
- **Native & Offline OCR** — Uses native OS engines (Apple Vision / Windows OCR) out of the box, with optional one-click installation for an offline RapidOCR pack.

---

## 4. Visual Automations & Research Extensions

<table>
<tr>
<th width="50%" align="center">Node-Based Visual Automation Canvas</th>
<th width="50%" align="center">Kivio Study Literature & Bilingual PDFs</th>
</tr>
<tr>
<td width="50%" align="center"><img src="docs/screenshots/automation-canvas.png" width="100%" alt="Automation Canvas"></td>
<td width="50%" align="center"><img src="docs/screenshots/kivio-study.png" width="100%" alt="Kivio Study"></td>
</tr>
</table>

- **Automations & Scheduled Tasks** — Under **Tasks**, build n8n-style node **Automations** (connecting triggers, modular Agent slots, HTTP, shell commands, and `IF / Switch` branches) or bind recurring **Scheduled Tasks** to any conversation.
- **Kivio Study Academic Workbench** — Opt-in built-in extension with nested paper collections, DOI lookup, isolated **PDF2zh** formula-preserving bilingual PDF translation, page-grounded Q&A, and Pandoc export.
- **Built-in Productivity Suite** — Local knowledge bases, Milkdown rich-text notes, image/video media studio, Skills & MCP plugin center, 12 dual-mode themes, and a native in-process Momo desktop pet.

---

## Download & Installation

Download the latest release from [**GitHub Releases**](https://github.com/ZMGID/kivio/releases/latest):

- **macOS (Apple Silicon)**: `Kivio.Desktop_*_aarch64.dmg`
- **Windows 10 / 11 Installer**: `Kivio.Desktop_*_x64-setup.exe` (uses Edge WebView2)
- **Windows Portable**: `Kivio.Desktop_*_x64-portable.zip` (unzip and run `Kivio Desktop.exe`)

> [!IMPORTANT]
> **macOS First Launch & Permissions**: Release builds are ad-hoc signed and unnotarized. On first launch, **right-click the app → Open**, or run:
>
> ```bash
> xattr -cr "/Applications/Kivio Desktop.app"
> ```
>
> Grant **Accessibility** and **Screen Recording** permissions for screen tools. If macOS reports missing permissions after an upgrade, quit Kivio, remove the old entry in System Settings, and re-add the app.

### Quick Start

1. **Pick a Local CLI or Provider**: Complete onboarding. Installed CLIs appear immediately in the titlebar picker; configure API keys, [Provider OAuth](docs/provider-oauth.md), or local endpoints under **Settings → Providers**.
2. **Link a Project**: Press `⌘⇧K` / `Ctrl+Shift+K` and add a folder under **Projects** to enable Git worktrees and the right review Dock.
3. **Capture Screen Context**: Press `⌘⇧G` / `Ctrl+Shift+G` for Lens visual Q&A or `⌘⇧A` / `Ctrl+Shift+A` for screenshot translation anywhere.

---

## Default Hotkeys

All shortcuts are remappable with conflict detection under **Settings → Hotkeys**:

| Action | macOS | Windows | Action | macOS | Windows |
| :--- | :---: | :---: | :--- | :---: | :---: |
| **Open Chat** | `⌘ ⇧ K` | `Ctrl + Shift + K` | **Selection Translate** | `⌘ ⇧ T` | `Ctrl + Shift + T` |
| **Close Chat Window** | `⌘ ⇧ W` | `Ctrl + Shift + W` | **Screenshot Translate** | `⌘ ⇧ A` | `Ctrl + Shift + A` |
| **Quick Translate** | `⌘ ⌥ T` | `Ctrl + Alt + T` | **Replace Translate** | `⌘ ⇧ R` | `Ctrl + Shift + R` |
| **Lens Visual Q&A** | `⌘ ⇧ G` | `Ctrl + Shift + G` | **Screenshot Annotate** | `⌘ ⇧ S` | `Ctrl + Shift + S` |

---

## Development

Requires Node.js `20.19+`, npm, Rust, and Tauri 2 prerequisites (plus Swift on macOS for the OCR helper):

```bash
npm install
npm run dev                  # Launch isolated Kivio Dev desktop app
npm run build                # Production installer (or npm run build:dev)
npm run architecture:check   # Verify module dependency boundaries
npm run lint && npm run typecheck && npm test
cargo test --manifest-path src-tauri/Cargo.toml   # Windows: powershell -File scripts/win-cargo-test.ps1
```

<details>
<summary><strong>Dev Isolation, Architecture Docs & FAQ</strong></summary>

- **Dev Isolation**: `Kivio Dev` uses `com.zmair.kivio.dev` with isolated data, skills, and ports, leaving production `com.zmair.kivio` untouched (avoid continuing the same external CLI native session in both builds at once). Run `npm run protocol:generate && npm run protocol:check` after changing `chat-protocol`; model metadata lives in [`kivio-models`](https://github.com/ZMGID/kivio-models).
- **Further Reading**: [Architecture](docs/ARCHITECTURE.md) · [Domain Language](CONTEXT.md) · [Engineering Standards](docs/engineering-standards.md) · [Kivio Agent SDK](crates/kivio-agent-sdk/README.md) · [Backup & Restore](docs/backup.md) · [Chat Probe](docs/chat-probe.md)
- **Where Data Lives**: Stored locally under `~/Library/Application Support/com.zmair.kivio` (macOS) or `%APPDATA%\com.zmair.kivio` (Windows).
- **Why Imported CLI Chats Stay on Their Original CLI**: Importing creates a display snapshot and session binding while the CLI retains ownership of its native session ([ADR-0001](docs/adr/0001-imported-cli-conversations-stay-on-their-cli.md), [ADR-0002](docs/adr/0002-imported-history-is-a-snapshot.md)).

</details>

---

## Community & Contributing

Issues and PRs are welcome (for larger features, please open an issue first; see [`docs/agents/issue-tracker.md`](docs/agents/issue-tracker.md)).

<table>
<tr>
<td width="160" align="center">
<img src="docs/screenshots/qq-group.png" width="136" alt="Kivio QQ Group 1104450740">
</td>
<td valign="middle">
<strong>Join the Kivio Community</strong><br><br>
• Official QQ Group: <strong>1104450740</strong><br>
• Feedback & Bugs: <a href="https://github.com/ZMGID/kivio/issues">GitHub Issues</a> · Downloads: <a href="https://github.com/ZMGID/kivio/releases">GitHub Releases</a>
</td>
</tr>
</table>

## Star History

[![Star History Chart](docs/star-history.svg)](https://github.com/ZMGID/kivio/stargazers)

## License

[GPL-3.0-or-later](LICENSE) © ZM
