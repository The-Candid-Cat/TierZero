# IT gAI

**A 12 MB pure-Rust desktop IT technician that lives in the corner of your screen, reads real crash logs silently, remembers every past fix on your PC, and backs up files so you can 1-click Undo.**

*Linux (daily-driven on immutable distros like Bluefin / Bazzite / Silverblue) · macOS & Windows (experimental beta — testers welcome)*

> Stop paying $100/mo for 800 MB Electron screen-watching agents or pasting screenshots into forgetful browser chats every time your mic, audio, Wi-Fi, or GPU breaks.

<!-- Replace with your 30-second launch demo GIF/video -->
<!-- ![IT gAI Demo](docs/demo.gif) -->

---

## Why IT gAI Beats General AI Chats & Screen-Watching Agents

| | Browser ChatGPT / Claude | Screen-Watching Agents | **IT gAI** |
|---|---|---|---|
| **Footprint** | Browser tabs + manual copy/paste | 500 MB–1 GB Electron + video stream | **~12 MB pure Rust binary (~20 MB RAM)** |
| **Remembers past fixes on *this* PC** | Forgets every session | Generic chat memory | **Structured Machine Memory (`memory.db` + `memory.md`)** |
| **How it investigates** | You paste logs & screenshots | Watches screen & hijacks your mouse | **Silently runs read-only terminal diagnostics in ms** |
| **Safety when fixing** | Copy-paste & pray | Clicks around live UI | **Auto-backups touched files + Approval Cards + Cascade Undo** |
| **Linux / Immutable OS support** | Hallucinates `apt`/`dnf` on Bluefin | Not supported | **Native Linux, macOS & Windows + Immutable OS rules** |
| **Model lock-in** | Single lab ($20–$100/mo) | Single lab ($100/mo) | **Claude, Gemini, OpenAI, OpenRouter, or local Ollama / LM Studio** |

---

## Key Features

- **Instant 1-Second Machine X-Ray (Zero Setup, Zero API Key):** Even on a "healthy" PC, opening IT gAI immediately surfaces silent crashes from the past week, reclaimable safe cache & junk (GBs), and your top silent RAM hog — with 1-click actions.
- **Living Machine Profile:** Auto-detects OS & immutable-distro rules (never suggests `dnf install` on Bluefin/Bazzite, uses Homebrew/`launchctl` on macOS, PowerShell on Windows), CPU/GPU/RAM, audio stack, network stack, and real disks.
- **Persistent Machine Memory (`memory.db` + `memory.md`):** Remembers *symptom → root cause → exact fix → how to undo*. Starting a fresh chat automatically clears the old thread and distills anything important into Memory so your IT guy never forgets what you fixed last week.
- **Instant Plain English ↔ Technical Mode:** Every AI answer generates both a jargon-free plain-English view and a full technical breakdown — click **Plain / Tech** in the header to translate the entire conversation instantaneously.
- **Read-Only First + Editable Approval Cards + Cascade Undo:** Strictly read-only diagnostic commands run automatically (enforced by a regex/parser guard). State-changing fixes always snapshot touched files into `~/.config/itgai/backups/`, show a plain-English Approval Card (with stark Point-of-No-Return warnings for irreversible actions), and support **any-step Cascade Undo**.
- **Privacy First:** Locally scrubs API keys (`sk-ant-`, `sk-`, `AIza`, `AQ.`, `ghp_`, `AKIA`), Bearer tokens, JWTs, PEM blocks, and passwords before anything leaves your PC.
- **Multi-Model & Local AI Routing:** Connect any number of API keys (Claude, Gemini, OpenAI, OpenRouter with live searchable catalogs) or local Ollama / LM Studio models — and assign different models to Read-Only Checks, Reasoning & Fixes, Irreversible Safety Review, and Memory Summaries.
- **Corner Mini Mode, Global Wake & Passive Watcher:** Collapse into a tiny floating corner pill, wake from anywhere with `itgai --toggle` (1-click `Super+Alt+I` bind on GNOME Wayland), and get quiet native notifications only when a real crash, CPU spike, or disk-full alert happens.

---

## Architecture (Context Engineering Over Screen Streaming)

```text
┌─────────────────────────────────────────────────────────────────────────┐
│  itgai-app (Pure Rust · egui/eframe · ~12 MB binary · zero Electron)   │
│  Home (1s Machine X-Ray) · Chat (Dual Plain/Tech) · Logs · Memory · PC │
└───────────────────────────────┬─────────────────────────────────────────┘
                                │
┌───────────────────────────────▼─────────────────────────────────────────┐
│  itgai-core                                                             │
│  ├── profile.rs       Living OS/hardware/immutable-OS profile           │
│  ├── xray.rs          1-second crash, safe cache & RAM hog scanner      │
│  ├── memory.rs        SQLite + synced memory.md Fix & Workaround Ledger │
│  ├── audit.rs         Unified Command Log + Any-Step Cascade Undo       │
│  ├── backup.rs        Pre-execution file snapshots for lossless Undo    │
│  ├── redact.rs        Local secret/token/password scrubber              │
│  ├── tools.rs         Read-only guard + pkexec / UAC / osascript runner │
│  ├── shell_history.rs Cross-platform bash/zsh/fish/PowerShell reader    │
│  ├── providers.rs     Anthropic (Prompt Cache), Gemini, OpenAI/Local    │
│  └── claude.rs        Once-per-chat snapshot + dual Plain/Tech engine   │
└─────────────────────────────────────────────────────────────────────────┘
```

---

## Quick Start

### Option 1: Download a Prebuilt Release
Grab the latest binary for **Linux**, **macOS (Apple Silicon & Intel)**, or **Windows** from the [Releases](../../releases) page.

### Option 2: Build from Source (Rust 1.85+)
```bash
git clone https://github.com/<your-username>/IT-gAI.git
cd IT-gAI
cargo build --release -p itgai-app

# Launch the desktop widget
./target/release/itgai

# Or run a 1-second CLI profile + X-Ray self-check
./target/release/itgai --cli-check

# Wake an already-running instance (bind this to your OS global hotkey!)
./target/release/itgai --toggle
```

On GNOME Wayland (Bluefin / Fedora / Ubuntu), open **Settings → App Menu Shortcut / Global Wake Hotkey (`Super+Alt+I`)** for 1-click setup.

---

## Zero-Setup Hosted Mode (Optional)

IT gAI is **100% free & MIT open-source** when you bring your own API key or run a local Ollama / LM Studio model.

Don't know what an API key is and just want a zero-setup version (no subscriptions, hosted fixes included)?  
👉 **[Join the Zero-Setup Waitlist](#)** *(coming soon if demand is there!)*

---

## License

[MIT](LICENSE)
