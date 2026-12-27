# SlimVid

[日本語](README.md) | English | [简体中文](README.zh-CN.md)

A fast, minimal local video compression app for Windows, built with **Rust + GPUI**.

Focused on "launch fast, drop a video, shrink it instantly on the GPU," SlimVid packs safe MP4 compression for chat, blogs, and social sharing—plus 3-second live trial previews and auto-trim suggestions—into a single lightweight window.

![SlimVid Dark Theme — 3s Live Preview & Auto-Trim](docs/images/slimvid-dark.png)

<details>
<summary>More screenshots (Compression Done / <code>Ctrl+K</code> Command Palette)</summary>

![SlimVid Compression Done](docs/images/slimvid-done.png)

![SlimVid Command Palette](docs/images/slimvid-palette.png)

</details>

---

## Key Features (v0.3.0)

### 1. Fast Startup, Minimal Single Window, Multilingual UI & Taskbar Integration
- Built natively with Rust + GPUI for instant startup in a compact single window (initial size `760×650`, minimum `620×560`).
- **Multilingual UI (Japanese / English / Simplified Chinese)** and one-click **Dark / Light theme** toggle in the header. Theme, language, preset, and encoder cache are automatically saved to `%APPDATA%\SlimVid\settings.json`.
- **Taskbar & Title Progress**: Shows live progress on the Windows taskbar (`ITaskbarList3`), syncs progress to the window title, and gently flashes the taskbar icon when a background job completes.

### 2. Target-Size MB Auto Bitrate & Discord / Blog / X Presets
- Choose from **5 built-in presets**:
  - **`Balanced`**: Standard preset balancing visual quality and file size.
  - **`Discord 10MB`**: Targets a 9.5 MB safe cap for chat uploads.
  - **`Blog 2MB`**: Targets 720p and 1.9 MB for lightweight blog embeds.
  - **`X / SNS`**: Targets under 15 MB for social media uploads.
  - **`Custom MB`**: Enter any target file size in MB for automatic bitrate calculation.
- Reads duration and audio bitrate with `ffprobe`, applies a safety margin and VBV rate control, and displays the computed video bitrate and estimated output size in real time.

### 3. 3-Second Live Trial Preview & Before/After Split Comparison
- Click **`3s Live Preview`** to test-encode just 3 seconds starting from the current playhead before committing to a full encode.
- Immediately inspect the estimated final size, savings percentage, and encode time, and drag the center divider to compare **Original / Compressed (3s)** side by side.

### 4. Auto-Trim Suggestions for Leading/Trailing Still & Silence
- Automatically scans loaded videos (or run **`Detect Still/Silence`** manually) to detect leading and trailing frozen frames and silent segments.
- Displays a one-click suggestion chip (e.g., `Cut intro 1.2s & outro 1.0s still`) to apply or reset the trim. Manual **`Set In` / `Set Out`** markers are also available on the seek bar.

### 5. `Ctrl+K` Command Palette
- Press **`Ctrl+K`** (or click `>_` in the header) to open the command palette and quickly open videos, generate a sample clip, run the 3s live preview, detect/apply auto-trim, switch presets, register/unregister SendTo, or toggle language and theme from the keyboard.

### 6. One-Click Sample Video Onboarding (`Try Sample Video`)
- No test clip handy? Click **`Try Sample Video`** on the start screen or from the `Ctrl+K` palette to generate a 6-second demo video (`1280×720`, 30fps) via FFmpeg with still/silent intro and outro segments so you can test auto-trim, 3s split preview, and compression right away.

### 7. Drag & Drop, `Ctrl+V`, SendTo Toggle & Multi-File Batch Queue
- **Windows SendTo Register / Unregister**: Click **`SendTo`** in the header (or use `Ctrl+K`) to add or remove SlimVid from the Windows Explorer right-click **Send To** menu in one click.
- **Batch Processing**: Queue single or multiple videos via drag & drop, **`Ctrl+V`** (`CF_HDROP`), the multi-select file picker, or CLI arguments (`slimvid.exe <video...>`)—supports `MP4` / `MOV` / `MKV` / `WebM` / `AVI` / `M4V` / `WMV` / `FLV` / `TS` / `MTS` / `M2TS` / `MPG` / `MPEG` / `3GP` / `OGV`.

### 8. GPU Hardware Encoder Detection, Clipboard Copy & Non-Destructive Output
- Automatically probes and caches H.264 encoders in priority order: **`h264_nvenc` (NVIDIA) → `h264_qsv` (Intel) → `h264_amf` (AMD) → `libx264` (CPU fallback)**.
- On the Done screen, click **`Copy File`** (or **`Copy N Files`**) or press **`Ctrl+C`** to copy compressed outputs (`CF_HDROP`) straight to Discord, Slack, or Explorer.
- Never modifies original files—saves `<original>_compressed.mp4` (numbering duplicates), discards oversized outputs automatically, enforces `yuv420p`, `+faststart`, `-fps_mode passthrough`, even dimensions, and AAC audio fallback, and cleans up FFmpeg process trees via Windows Job Objects on cancel or exit.

### 9. Non-Bundled FFmpeg Setup Downloader
- SlimVid is **MIT licensed** and does not bundle FFmpeg binaries.
- Detects `ffmpeg.exe` and `ffprobe.exe` in order: custom folder → `%LOCALAPPDATA%\SlimVid\bin` → `PATH`. When missing, a setup screen offers **`Download FFmpeg`** (`ffmpeg-release-essentials.zip` from `gyan.dev`) or **`Locate Folder...`**.

---

## Requirements

- **OS**: Windows 10 / 11 (x64)
- **FFmpeg**: `ffmpeg.exe` and `ffprobe.exe` (auto-detected from `PATH`, or downloaded to `%LOCALAPPDATA%\SlimVid\bin` via the built-in downloader)
- **Build environment**: Rust toolchain (Edition 2024, MSVC target `x86_64-pc-windows-msvc`) and Windows SDK (resource compiler `rc.exe`)

---

## Download (Windows x64)

Download `slimvid.exe` from [Releases](https://github.com/dekunocode/SlimVid/releases) and run it directly (a single portable executable with no installer required). Each release also includes `SHA256SUMS.txt` for verification.

---

## Build, Test & Run

```powershell
# Run unit tests (also runs E2E smoke tests automatically when FFmpeg is available)
cargo test

# Static analysis (fail on warnings)
cargo clippy --all-targets -- -D warnings

# Release build (with embedded icon and version info)
cargo build --release

# Run (optionally pass one or more video files via CLI arguments)
.\target\release\slimvid.exe
.\target\release\slimvid.exe path\to\video1.mp4 path\to\video2.mov
```

---

## Project Structure

```text
├── .github/workflows/    # Automated Windows x64 release build workflow
├── docs/images/          # Screenshots for README (Dark / Done / Palette)
├── resources/            # Win32 application icon & version info (.rc / .ico)
└── src/
    ├── main.rs           # App startup, CLI args, window setup & exit cleanup
    ├── i18n.rs           # Japanese / English / Simplified Chinese localization
    ├── sendto.rs         # Windows "Send To" shortcut register / unregister
    ├── settings.rs       # JSON settings read/write & encoder cache persistence
    ├── win32.rs          # Win32 HWND, Job Object, ITaskbarList3, CF_HDROP & Explorer reveal
    ├── core/             # FFmpeg lookup/download, GPU detection, compression, 3s preview, auto-trim & sample generator
    └── ui/               # GPUI main view, split preview, Ctrl+K palette, text input & theme
```

---

## License

This project is licensed under the **MIT License** (Copyright (c) 2026 deku) — see [LICENSE](LICENSE) for details.

Note: FFmpeg is not bundled in this repository or its binaries; it is distributed separately by the FFmpeg project and its distributors (e.g., `gyan.dev`) under the **GPL v3 / LGPL** license.
