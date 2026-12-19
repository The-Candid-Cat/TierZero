# IT gAI

A super-lightweight, pure-Rust desktop IT helper widget for **Linux** (including immutable distros like **Bluefin / Silverblue**) and **Windows**.

Stop switching tabs, pasting screenshots, and re-explaining your setup to browser AI every time something breaks.

## What makes IT gAI different
- **Living Machine Profile**: Auto-detects your OS, immutable-distro rules (never suggests `dnf install` on Bluefin), hardware, audio/network stack, disks, and tools.
- **Persistent Machine Memory (`memory.db` + `memory.md`)**: Remembers every past fix, setting, and workaround (*symptom → root cause → exact fix → how to undo*) so Claude never forgets what it helped set up last night.
- **Read-Only Auto Diagnostics + 1-Click Safe Fixes**: Runs read-only checks automatically (recent crashes, OOM kills, CPU/RAM hogs, disk space, fast file finder, network & audio), and ALWAYS shows a human-readable **Approval Card** before changing anything on your PC.
- **Privacy First**: Automatically scrubs API keys, tokens, JWTs, and passwords before anything leaves your machine.
- **Tiny Footprint**: Built in pure Rust (`egui` + `eframe`) — no Electron browser bloat. Collapses into a tiny floating status bar (`Mini` mode).
- **Works Out of the Box**: Includes live **Local Mode** (real diagnostics right on your machine with no key needed) and **Bring Your Own Claude API Key** with smart Haiku/Sonnet routing + prompt caching.

## Run IT gAI

```bash
# Run the compiled release app
./target/release/itgai

# Or build & run from source
cargo run --release -p itgai-app
```

To add IT gAI to your Linux app menu, open the widget → **Settings** → **Install Desktop App Shortcut**.
