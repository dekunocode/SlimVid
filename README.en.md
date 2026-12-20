# SlimVid

[日本語](README.md) | English | [简体中文](README.zh-CN.md)

A fast, minimal local video compression app for Windows, built with **Rust + GPUI**.

Focused on "launch fast, drop a video, shrink it instantly on the GPU," SlimVid avoids complex settings screens and completes safe MP4 compression for chat, email, and web sharing inside a single lightweight window.

![SlimVid Dark Theme](docs/images/slimvid-dark.png)

<details>
<summary>Screenshot of the compression complete screen (Done)</summary>

![SlimVid Compression Done](docs/images/slimvid-done.png)

</details>

---

## Key Features

### 1. Fast Startup & Minimal Single Window
- Built natively with Rust + GPUI for instant startup and a compact single window (initial size `560×420`) that stays out of your way.
- Toggle between **Dark / Light themes** with one click from the header. Your chosen theme, preset, and encoder detection results are automatically saved to `%APPDATA%\SlimVid\settings.json`.

### 2. One-Action Compression via Drop / `Ctrl+V`
- **Drag & Drop**: Drop a video file onto the window to start compressing immediately (you can also drop the next video directly onto the Done or Error screen).
- **Clipboard Paste (`Ctrl+V`)**: Copy a video file in Windows Explorer (`Ctrl+C`) and press `Ctrl+V` (`CF_HDROP`) in SlimVid to start compressing right away.
- **File Picker**: You can also choose a video with the standard file dialog using **Browse Video...** (supported extensions: `MP4` / `MOV` / `MKV` / `WebM` / `AVI` / `M4V` / `WMV` / `FLV` / `TS` / `MTS` / `M2TS` / `MPG` / `MPEG` / `3GP` / `OGV`).

### 3. Automatic GPU Hardware Encoder Detection & Caching
- Runs a real background probe on available H.264 hardware encoders and automatically selects the fastest one in the order **`h264_nvenc` (NVIDIA) → `h264_qsv` (Intel) → `h264_amf` (AMD) → `libx264` (CPU fallback)**.
- Detection results are cached against the FFmpeg path so subsequent launches are ready immediately with zero wait (click the encoder badge in the header to re-detect manually).

### 4. Three Simple Presets
- **`Balanced`**: Standard preset balancing visual quality and file size.
- **`<= 10 MB`**: Target size preset suited for Discord and chat apps.
- **`<= 25 MB`**: Target size preset suited for email attachments and web uploads.
- For target-size presets, SlimVid uses `ffprobe` to read video duration and audio bitrate, then automatically computes the target video bitrate after subtracting a **9% safety margin** to account for 1-pass GPU rate control and MP4 container overhead.

### 5. Non-Destructive Output, Overshoot Discard & High Playback Compatibility
- **Never modifies the original file**: Writes to a temporary file during compression and saves the result in the same folder as `<original>_compressed.mp4`. If a file with the same name already exists, it appends a sequential number such as `_compressed_2.mp4` to avoid overwriting.
- **Automatic overshoot discard**: If the output ends up equal to or larger than the original (for example with already heavily compressed videos), the temporary file is discarded automatically and the original is kept.
- **Safe default encoding settings**: Applies `yuv420p`, `+faststart` (optimized for web playback), VFR-safe `-fps_mode passthrough`, automatic even-dimension resizing for odd resolutions, and automatic conversion of non-AAC/MP3 audio (Opus / PCM / FLAC, etc.) to AAC 128k.
- **Reliable cancel & exit cleanup**: On cancel or window close, a Windows Job Object (`KILL_ON_JOB_CLOSE`) immediately terminates the entire FFmpeg process tree so no temporary files are left behind.

### 6. Non-Bundled FFmpeg Setup Downloader
- SlimVid itself is **MIT licensed** and does not bundle FFmpeg binaries.
- On startup, it quickly detects `ffmpeg.exe` and `ffprobe.exe` in order: custom folder → `%LOCALAPPDATA%\SlimVid\bin` → `PATH`.
- When FFmpeg is not found, a setup screen appears where you can finish initial setup using **Download FFmpeg** (safely downloads and extracts `ffmpeg-release-essentials.zip` from `gyan.dev` with progress display and cancel support) or **Locate Folder...** (point to an existing FFmpeg folder).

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

# Run
.\target\release\slimvid.exe
```

---

## Project Structure

```text
├── .github/workflows/    # Automated Windows x64 release build workflow
├── docs/images/          # Screenshots for README (Dark / Done)
├── resources/            # Win32 application icon & version info (.rc / .ico)
└── src/
    ├── main.rs           # App startup, window setup & exit cleanup
    ├── settings.rs       # JSON settings read/write & encoder cache persistence
    ├── win32.rs          # Win32 HWND, Job Object, CF_HDROP clipboard & Explorer reveal
    ├── core/             # FFmpeg lookup/download, GPU detection, ffprobe parsing & compression engine
    └── ui/               # GPUI main view, setup view & Dark/Light theme
```

---

## License

This project is licensed under the **MIT License** (Copyright (c) 2026 deku) — see [LICENSE](LICENSE) for details.

Note: FFmpeg is not bundled in this repository or its binaries; it is distributed separately by the FFmpeg project and its distributors (e.g., `gyan.dev`) under the **GPL v3 / LGPL** license.
