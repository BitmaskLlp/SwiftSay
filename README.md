<p align="center">
  <img src="release/icons/swiftsay-master.png" alt="SwiftSay icon" width="96" height="96" />
</p>

<h1 align="center">SwiftSay</h1>

<p align="center">
  <strong>Fast, native desktop voice dictation for Linux and Windows — built with Rust and Zed GPUI.</strong>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green.svg" alt="MIT License" /></a>
  <img src="https://img.shields.io/badge/rust-1.98.1-orange.svg" alt="Rust 1.98.1" />
  <img src="https://img.shields.io/badge/UI-Zed%20GPUI-2d6a4f.svg" alt="Zed GPUI" />
  <img src="https://img.shields.io/badge/platform-Linux%20%7C%20Windows-blue.svg" alt="Linux and Windows" />
</p>

---

**SwiftSay** is an open-source, native desktop voice dictation app for Linux (Wayland & X11) and Windows 11. Hold a configurable global shortcut while speaking—or switch to press-to-start / press-to-stop toggle mode—and let your chosen speech-to-text provider turn speech directly into clean text anywhere you work.

## Highlights

- **Native performance with Rust & GPUI** — Hardware-accelerated UI built on Zed's [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) with a lightweight, non-activating floating waveform indicator.
- **Bring Your Own Speech Provider (BYOK)** — Connect directly to **Groq**, **OpenAI**, **Deepgram**, **xAI**, or any **custom OpenAI-compatible HTTPS endpoint** (`/v1/audio/transcriptions`) with zero intermediary backend.
- **Optional AI Cleanup & Vocabulary Rules** — Optionally polish transcripts via Groq or xAI, and define whole-phrase vocabulary replacements or spoken snippets. If cleanup ever fails, your raw transcript is always preserved.
- **Privacy-First by Design** — Audio stays strictly in memory until transcription finishes (and is kept for at most two minutes only when an explicit retry is available). Dictation history is opt-in, stored locally in SQLite with configurable retention and one-click deletion.
- **OS Keyring Credential Storage** — API keys are stored via **Windows Credential Manager** or **Linux Secret Service** (`secret-tool`), with a session-only fallback if no keyring is available.
- **Hold or Toggle Global Shortcuts** — Works with global push-to-talk or press-to-toggle across Windows, X11, and GNOME/KDE Wayland (via the XDG GlobalShortcuts portal or a compositor command bound to `swiftsay --toggle`).
- **Light, Dark & System Themes** — Switch themes seamlessly from the sidebar or follow your desktop appearance.

---

## Supported Speech Providers

| Provider | Default / Supported Models | Notes |
| --- | --- | --- |
| **Groq** | `whisper-large-v3-turbo`, `whisper-large-v3` | Ultra-fast transcription & optional text cleanup |
| **OpenAI** | `gpt-transcribe`, `gpt-4o-mini-transcribe`, `whisper-1` | Supports custom keyterms on `gpt-transcribe` |
| **Deepgram** | `nova-3` | Prerecorded WAV streaming with keyterm boosting |
| **xAI** | `grok-voice-transcribe-2.0` | Speech-to-text with keyterms & optional text cleanup |
| **Custom HTTPS** | Any model ID | Posts multipart audio to `<origin>/v1/audio/transcriptions` |

---

## Desktop Integration Matrix

| Desktop | Global Shortcut | Text Delivery |
| --- | --- | --- |
| **Windows 11 x64** | Global press/release (hold or toggle) | Direct Unicode `SendInput` insertion for native Edit & RichEdit controls; confirmation or Copy for other fields. |
| **Linux X11** | Global passive grabs (hold or toggle) | Confirmed XTEST paste into an unchanged target window; Copy fallback for terminals and changed targets. |
| **GNOME & KDE Wayland** | XDG GlobalShortcuts portal or compositor binding to `swiftsay --toggle` | Clipboard Copy/paste and optional RemoteDesktop auto-paste permission; native IME/EIS verification ongoing. |

See [release/VERIFICATION.md](release/VERIFICATION.md) and [crates/platform/README.md](crates/platform/README.md) for detailed platform behavior and verification status.

---

## Quick Start

### Prerequisites

Install Rust via [rustup](https://rustup.rs/). The workspace pins Rust `1.98.1` (`rust-toolchain.toml`) and Zed GPUI `0.2.2`.

#### Ubuntu / Debian (24.04+)

```sh
sudo apt install libasound2-dev libfontconfig1-dev libfreetype6-dev libwayland-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libxcb-xkb-dev libssl-dev libvulkan-dev
cargo run --locked -p swiftsay
```

#### Fedora

```sh
sudo dnf install alsa-lib-devel fontconfig-devel freetype-devel wayland-devel \
  libxkbcommon-devel libxkbcommon-x11-devel libxcb-devel openssl-devel vulkan-loader-devel
cargo run --locked -p swiftsay
```

#### Windows 11 x64

Install the Rust `msvc` toolchain along with Visual Studio Build Tools (C++ & Windows SDK components), then run from a developer shell:

```powershell
cargo run --locked -p swiftsay
```

---

## Setting Up Dictation

1. **Microphone** — Open **Dictation**, select your input device, and click **Test microphone** to verify live audio levels.
2. **Speech Provider** — Open **Providers**, choose a provider and model, enter your API key, and save. Click **Test connection** to verify credentials without recording.
3. **Shortcut** — Choose **Hold** or **Toggle** mode and save your shortcut. On Wayland, approve the desktop GlobalShortcuts prompt—or bind `swiftsay --toggle` in your compositor's keyboard settings.
4. **Dictate Anywhere** — Try **Start recording** / **Finish recording** in the built-in practice box, then leave SwiftSay running in the background while dictating into any editor or app.
5. **Diagnostics (optional)** — Run with `SWIFTSAY_TIMINGS=1` to print capture-to-transcript latency metrics (without logging audio, transcripts, credentials, or window titles).

---

## Building, Testing & Packaging

```sh
# Format check
cargo fmt --all --check

# Run full workspace test suite
cargo test --locked --workspace

# Build optimized release binary
cargo build --locked --release -p swiftsay

# Package Debian (.deb)
python3 release/linux/build-deb.py

# Package Fedora / RPM (.rpm)
python3 release/linux/build-rpm.py
```

On Windows with [NSIS](https://nsis.sourceforge.io/) installed, build the installer from `release/windows/swiftsay.nsi`:

```powershell
New-Item -ItemType Directory -Force release/dist
makensis "/DEXECUTABLE=$PWD\target\release\swiftsay.exe" "/DOUTPUT=$PWD\release\dist\SwiftSay-Setup-x64.exe" release/windows/swiftsay.nsi
```

---

## Workspace Architecture

SwiftSay is structured as a modular Cargo workspace:

```text
apps/desktop          GPUI views, floating waveform indicator, and app controller
crates/audio          CPAL microphone capture, resampling, and 16 kHz PCM16 WAV encoding
crates/core           Shared domain types and provider/cleaner traits
crates/formatting     Optional LLM text cleanup and whole-phrase vocabulary rules
crates/platform       Windows, X11, and Wayland shortcuts, overlays, IPC, and text delivery
crates/providers      HTTP adapters for Groq, OpenAI, Deepgram, xAI, and custom endpoints
crates/session        Deterministic dictation session state machine
crates/storage        Settings persistence, OS keyring credentials, and opt-in SQLite history
```

Additional engineering notes and task breakdowns live in [plans/README.md](plans/README.md).

---

## Attribution

SwiftSay was designed, engineered, and packaged with **[Antigravity](https://antigravity.google/)** powered by **Gemini 4 Neon**.

---

## Contributing & License

Contributions, bug reports, and platform test reports (especially across Wayland compositors and Windows editors) are welcome! Please open an issue or pull request on [GitHub](https://github.com/BitmaskLlp/SwiftSay).

SwiftSay is open-source software licensed under the [MIT License](LICENSE).
