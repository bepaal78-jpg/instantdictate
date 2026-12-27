# Changelog

All notable changes to InstantDictate are documented here.
Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), versioning follows [SemVer](https://semver.org/).

## [v2.3.2] - 2026-12-27

### Added
- When all Groq API keys are rate limited, the local model (if installed) transcribes instead, with a warning after each dictation; Groq is used again once the limit expires.

## [v2.3.1] - 2026-12-24

### Security
- Verify downloaded updates against `SHA256SUMS.txt` in pure Rust and allowlist download hosts (`github.com`, `objects.githubusercontent.com`).
- Remove batch string interpolation from `apply.cmd` by passing paths via environment variables and invoking `%SystemRoot%\System32\*` targeting `/PID`.
- Enforce HTTP response size limits across WinHTTP calls (`updater.rs`, `groq.rs`).
- Reject control/non-ASCII characters in Groq API keys and model/language fields.
- Refuse auto-pasting into password fields (`UIA_IsPasswordPropertyId`) and fail closed when `OpenProcess` cannot inspect an elevated window.
- Guard WASAPI `drain()` against null/zero-frame buffers and validate `WAVEFORMATEXTENSIBLE` buffer length before casting.
- Bound `read_clipboard_text()` by `GlobalSize`, fix clipboard backup size accounting, and restrict WebView2 navigations.
- Pin all GitHub Actions to full 40-char commit SHAs, add CI workflow, and generate `SHA256SUMS.txt` + build provenance attestations in releases.

### Added
- `README.md`, `LICENSE` (MIT), `SECURITY.md`, `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `THIRD_PARTY_NOTICES.md`, `CHANGELOG.md`, `.gitattributes`, `.github/CODEOWNERS`, `.github/dependabot.yml`, issue/PR templates, and `.github/workflows/ci.yml`.

## [v2.3.0] - 2026-12-24

### Changed
- Renamed application from Blitztext to **InstantDictate** with automatic settings/API-key migration.

## [v2.2.6] - 2026-12-24

### Fixed
- Paste into unproven text targets while keeping the transcript on the clipboard.

## [v2.2.5] - 2026-12-24

### Fixed
- Keep very quiet speech instead of reporting "No speech" and log numeric audio levels.

## [v2.2.4] - 2026-12-24

### Added
- Auto-ranging waveform level meter for normal speaking volume.

## [v2.2.3] - 2026-12-24

### Fixed
- Auto gain for quiet microphones in WASAPI Exclusive Mode.

## [v2.2.2] - 2026-12-24

### Fixed
- Reliable `cmd.exe` auto-update relaunch and `PKEY_AudioEngine_DeviceFormat` negotiation for Exclusive Mode.

## [v2.2.1] - 2026-12-24

### Fixed
- Use WASAPI Exclusive Mode for mic isolation during recording.

## [v2.2.0] - 2026-12-23

### Added
- Smart input-field tracker (keep transcript on clipboard when no text field is focused).
