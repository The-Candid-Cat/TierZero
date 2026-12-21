# TierZero

**A 12 MB pure-Rust desktop IT technician that stays out of your way, reads real crash logs silently, remembers every past fix on your PC, and backs up files so you can 1-click Undo.**

*Linux (daily-driven on immutable distros like Bluefin / Bazzite / Silverblue) · macOS & Windows (experimental beta — testers welcome)*

> Stop paying $100/mo for 800 MB Electron screen-watching agents or pasting screenshots into forgetful browser chats every time your mic, audio, Wi-Fi, or GPU breaks.

![TierZero Demo](docs/demo.gif)

*Real recording on Bluefin Linux (running on free OpenRouter models — Gemma 4 26B + Nemotron 3.5 Super).*

---

## Why TierZero Beats General AI Chats & Screen-Watching Agents

| | Browser ChatGPT / Claude | Screen-Watching Agents | **TierZero** |
|---|---|---|---|
| **Footprint** | Browser tabs + manual copy/paste | 500 MB–1 GB Electron + video stream | **~12 MB pure Rust binary (~20 MB RAM)** |
| **Remembers past fixes on *this* PC** | Forgets every session | Generic chat memory | **Structured Machine Memory (`memory.db` + `memory.md`)** |
| **How it investigates** | You paste logs & screenshots | Watches screen & hijacks your mouse | **Silently runs read-only terminal diagnostics in ms** |
| **Safety when fixing** | Copy-paste & pray | Clicks around live UI | **Auto-backups touched files + Approval Cards + Cascade Undo** |
| **Linux / Immutable OS support** | Hallucinates `apt`/`dnf` on Bluefin | Not supported | **Native Linux, macOS & Windows + Immutable OS rules** |
| **Model lock-in** | Single lab ($20–$100/mo) | Single lab ($100/mo) | **Claude, Gemini, OpenAI, OpenRouter, or local Ollama / LM Studio** |

---

## Key Features

- **Instant 1-Second Machine X-Ray (Zero Setup, Zero API Key):** Even on a "healthy" PC, opening TierZero immediately surfaces silent crashes from the past week, reclaimable safe cache & junk (GBs), and your top silent RAM hog — with 1-click actions.
- **Living Machine Profile:** Auto-detects OS & immutable-distro rules (never suggests `dnf install` on Bluefin/Bazzite, uses Homebrew/`launchctl` on macOS, PowerShell on Windows), CPU/GPU/RAM, audio stack, network stack, and real disks.
- **Persistent Machine Memory (`memory.db` + `memory.md`):** Remembers *symptom → root cause → exact fix → how to undo*. Starting a fresh chat automatically clears the old thread and distills anything important into Memory so your IT guy never forgets what you fixed last week — and you can still continue any previous chat in 1 click.
- **Instant Plain English ↔ Technical Mode:** Every AI answer generates both a jargon-free plain-English view and a full technical breakdown — click **Plain / Tech** in the header to translate the entire conversation instantaneously.
- **Read-Only First + Editable Approval Cards + Cascade Undo:** Strictly read-only diagnostic commands run automatically (hardened guard blocking subshells, interpreters, and mutations). State-changing fixes always snapshot touched files into `~/.config/tierzero/backups/`, show a plain-English Approval Card (with stark Point-of-No-Return warnings for irreversible actions), and support **any-step Cascade Undo**.
- **Privacy First:** Locally scrubs API keys (`sk-ant-`, `sk-`, `AIza`, `AQ.`, `ghp_`, `AKIA`), Bearer tokens, JWTs, PEM blocks, and passwords before anything leaves your PC.
- **Multi-Model & Local AI Routing:** Connect any number of API keys (Claude, Gemini, OpenAI, OpenRouter with live searchable catalogs) or local Ollama / LM Studio models — and assign different models to Read-Only Checks, Reasoning & Fixes, Irreversible Safety Review, and Memory Summaries.
- **Floating Mini Mode, Global Wake & Passive Watcher:** Collapse into a tiny floating status pill (with Always-on-Top `Pin`), wake from anywhere with `tierzero --toggle` (1-click `Super+Alt+T` bind on GNOME Wayland), and get quiet native notifications only when a real crash, CPU spike, or disk-full alert happens.

---

## Architecture (Context Engineering Over Screen Streaming)

```text
┌─────────────────────────────────────────────────────────────────────────┐
│  tierzero-app (Pure Rust · egui/eframe · ~12 MB binary · zero Electron) │
│  Home (1s Machine X-Ray) · Chat (Dual Plain/Tech) · Logs · Memory · PC  │
└───────────────────────────────┬─────────────────────────────────────────┘
                                │
┌───────────────────────────────▼─────────────────────────────────────────┐
│  tierzero-core                                                          │
│  ├── profile.rs       Living OS/hardware/immutable-OS profile           │
│  ├── xray.rs          1-second crash, safe cache & RAM hog scanner      │
│  ├── memory.rs        SQLite + synced memory.md Fix & Workaround Ledger │
│  ├── audit.rs         Unified Command Log + Any-Step Cascade Undo       │
│  ├── backup.rs        Pre-execution file snapshots for lossless Undo    │
│  ├── redact.rs        Local secret/token/password scrubber              │
│  ├── tools.rs         Hardened read-only guard + pkexec/UAC/osascript   │
│  ├── shell_history.rs Cross-platform bash/zsh/fish/PowerShell reader    │
│  ├── providers.rs     Anthropic (Prompt Cache), Gemini, OpenAI/Local    │
│  └── agent.rs         Once-per-chat snapshot + dual Plain/Tech engine   │
└─────────────────────────────────────────────────────────────────────────┘
```

---

## Supported Model Providers

Currently, **only these model providers are supported**:

- **Claude (Anthropic)** — direct API key (`sk-ant-...`)
- **Gemini (Google AI Studio)** — direct API key (`AIza...` / `AQ....`)
- **OpenAI** — direct API key (`sk-...`)
- **OpenRouter** — single API key (`sk-or-...`) with live searchable catalog (including free `:free` models)
- **Local AI (Offline / Free)** — **Ollama**, **LM Studio**, or any local OpenAI-compatible server

You can add multiple models at once and assign different ones to **Quick read-only checks**, **Problem solving & safe fixes**, **Permanent change safety check**, and **Saving fix notes to Memory**. Need another provider? Open an [Issue](https://github.com/The-Candid-Cat/TierZero/issues).

---

## Quick Start

### Option 1: Download a Prebuilt Release
Grab the latest binary for **Linux**, **macOS (Apple Silicon & Intel)**, or **Windows** from the [Releases](../../releases) page.

### Option 2: Build from Source (Rust 1.85+)
```bash
git clone https://github.com/The-Candid-Cat/TierZero.git
cd TierZero
cargo build --release -p tierzero-app

# Launch the desktop widget
./target/release/tierzero

# Or run a 1-second CLI profile + X-Ray self-check
./target/release/tierzero --cli-check

# Wake an already-running instance (bind this to your OS global hotkey!)
./target/release/tierzero --toggle
```

On GNOME Wayland (Bluefin / Fedora / Ubuntu), open **Settings → App Menu Shortcut / Global Wake Hotkey (`Super+Alt+T`)** for 1-click setup.

---

## Zero-Setup Hosted Mode (Optional)

TierZero is **100% free & MIT open-source** when you bring your own API key or run a local Ollama / LM Studio model.

Don't know what an API key is and want a zero-setup hosted version (no monthly subscription)? Star the repo and leave a note in [Issues](https://github.com/The-Candid-Cat/TierZero/issues) — if there's real demand, I'll ship it next.

---

## License

[MIT](LICENSE)
