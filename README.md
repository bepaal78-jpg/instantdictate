<h1 align="center">InstantDictate</h1>

<p align="center"><strong>Lightweight, local-first voice-to-text dictation for Windows with zero idle bloat.</strong></p>

<p align="center">
  <a href="https://github.com/bepaal78-jpg/instantdictate/actions/workflows/ci.yml"><img src="https://github.com/bepaal78-jpg/instantdictate/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/bepaal78-jpg/instantdictate/releases/latest"><img src="https://img.shields.io/github/v/release/bepaal78-jpg/instantdictate" alt="Latest Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%2F11-0078D4.svg" alt="Platform: Windows">
  <img src="https://img.shields.io/badge/idle%20RAM-~20%20MB-brightgreen.svg" alt="Idle RAM: ~20 MB">
</p>

<p align="center">
  <img src="docs/images/hero-overlay.webp" alt="InstantDictate floating frosted-white dictation overlay" width="100%">
</p>

Press a global hotkey, speak, release — **InstantDictate** transcribes your voice and pastes the text right into your active field. Built in native Rust with Direct2D/DirectComposition overlays, optional on-demand local `whisper.cpp` (zero RAM when idle), and fast Groq cloud transcription.

<table>
  <tr>
    <td width="50%">
      <img src="docs/images/showcase-recording.webp" alt="Light and dark recording overlays with 6 spring animation presets" width="100%">
    </td>
    <td width="50%">
      <img src="docs/images/showcase-states.webp" alt="Transcribing and Inserted overlay states" width="100%">
    </td>
  </tr>
  <tr>
    <td><strong>6 Spring-Physics Overlays</strong> — Smooth 60+ FPS Direct2D waveforms in Light &amp; Dark mode without ever stealing window focus.</td>
    <td><strong>Fluid State Morphing</strong> — Seamless transitions from live waveform to <em>Transcribing</em> and <em>Inserted</em>, with automatic clipboard fallback.</td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/images/showcase-settings.webp" alt="InstantDictate Settings window" width="100%">
    </td>
    <td width="50%">
      <img src="docs/images/showcase-architecture.webp" alt="Local-first privacy dictation pipeline" width="100%">
    </td>
  </tr>
  <tr>
    <td><strong>Minimalist Settings Window</strong> — Runs in an isolated process that unloads WebView2 completely when closed for ~20 MB idle RAM.</td>
    <td><strong>Local-First &amp; Hardened</strong> — WASAPI exclusive mic isolation, zero disk audio, password-field protection, and SHA-256 verified updates.</td>
  </tr>
</table>

## Features

- **Ultra-low idle footprint:** Native Rust + Win32/Direct2D (~20 MB working set, `0` WebView2 processes when Settings is closed).
- **Two transcription engines:**
  - **Groq API (cloud):** `whisper-large-v3-turbo` / `whisper-large-v3` streamed directly from RAM (no temp audio files). API keys are stored exclusively in Windows Credential Manager.
  - **Local (`whisper.cpp` on-demand):** Zero-RAM idle via pre-warmed sidecar process launched on recording start and terminated right after transcription. Audio never leaves your machine.
  - **Rate-limit fallback:** if every Groq key is rate limited and a local model is installed, it takes over (with a warning) until the limit expires.
- **WASAPI Exclusive Mode:** Optionally isolates the microphone during dictation so other apps (Discord, Teams, browsers) do not hear you while dictating.
- **Smart input-field & password protection:** Detects active text fields via Win32 Caret + UI Automation, skips auto-pasting into password inputs, and falls back to clipboard-only on desktop/shell/elevated windows.
- **6 spring-physics overlay animations:** `Dynamic Island Morph`, `Fluid Rise`, `Liquid Expansion`, `Sonic Bloom`, `Orbital Pulse`, and `Magnetic Snap` — all rendered at 60+ FPS with Direct2D (`WS_EX_NOACTIVATE`, never steals focus).
- **Verified auto-updater:** Checks GitHub Releases, validates allowed HTTPS hosts, and verifies SHA-256 digests against `SHA256SUMS.txt` before applying updates.

## Download

Grab the latest binary from [GitHub Releases](https://github.com/bepaal78-jpg/instantdictate/releases/latest).

Verify checksum before running (PowerShell):

```powershell
Get-FileHash .\InstantDictate.exe -Algorithm SHA256
# Compare with SHA256SUMS.txt attached to the release
```

> **Note:** Unsigned Windows binaries may trigger a SmartScreen warning or Defender heuristic alert. You can always verify the checksum or build directly from source.

## Run from Source

Requires Windows 10/11, [Rust (MSVC toolchain)](https://rustup.rs/), and Visual Studio Build Tools (C++ workload + Windows SDK).

```powershell
git clone https://github.com/bepaal78-jpg/instantdictate.git
cd instantdictate
cargo test
cargo build --release
.\target\release\instantdictate.exe
```

## Architecture

| Module | Responsibility |
| :--- | :--- |
| `src/app.rs` | Main message loop, recording lifecycle, auto-update scheduler |
| `src/audio_capture.rs` | WASAPI capture (exclusive + shared fallback), auto-gain, resampler |
| `src/overlay_ui/` | Direct2D / DirectComposition floating pill overlay (`NoActivate`) |
| `src/animations/` | 6 spring-physics animation presets & real-time waveform |
| `src/transcription_providers/` | `groq.rs` (WinHTTP RAM upload) & `local_whisper.rs` (on-demand sidecar) |
| `src/text_injector.rs` | Focus/password detection, clipboard backup/restore, `Ctrl+V` injection |
| `src/hotkey_manager.rs` | Global `WH_KEYBOARD_LL` hotkey hook (hold / toggle + `Escape` cancel) |
| `src/settings_store.rs` | JSON settings + Windows Credential Manager API key storage |
| `src/settings_ui/` | Separate-process WebView2 settings window (zero idle cost when closed) |
| `src/updater.rs` | SHA-256 verified GitHub Releases updater with env-safe swap script |
| `sidecar/` | Optional on-demand `whisper.cpp` native sidecar |

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
To report a security issue, follow [SECURITY.md](SECURITY.md) — please do not open a public issue.

## Privacy

- **No telemetry, no analytics, no accounts.**
- API keys are stored only in Windows Credential Manager (never in `config.json`).
- Audio is never written to disk: in Groq mode it is sent straight from RAM over HTTPS to `api.groq.com`; in Local mode it never leaves your device.
- Optional diagnostic logs (`audio.log`, `target.log`) record only numeric levels and window/control class names — never speech audio, transcripts, or window titles.

## License

[MIT](LICENSE). Bundled third-party components and font notices are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
