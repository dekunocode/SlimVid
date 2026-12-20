# SlimVid

Fast, minimal offline Windows video compressor built with Rust + GPUI ("instant launch, drop & go, GPU fast").

## Features (Phase 1 MVP)

- **Instant launch, single minimal window (~560x420)** with Dark / Light theme toggle.
- **Drop & Go input**: Drag & drop video files onto the window, paste copied files with `Ctrl+V` (`CF_HDROP`), or click **Browse Video...**.
- **GPU auto-detection & caching**: Automatically probes `h264_nvenc` -> `h264_qsv` -> `h264_amf` -> `libx264` (CPU fallback) in the background and caches the result in `%APPDATA%\SlimVid\settings.json`.
- **Simple presets**: `Balanced`, `<= 10 MB`, and `<= 25 MB` (target bitrate computed from `ffprobe` duration with a 9% safety margin).
- **Safe defaults**: `yuv420p`, `+faststart`, VFR-safe `-fps_mode passthrough`, automatic AAC 128k audio fallback when input audio is not AAC/MP3, and automatic discard if output is not smaller than the original.
- **Non-bundled FFmpeg setup**: Detects `ffmpeg.exe` and `ffprobe.exe` in `PATH` or `%LOCALAPPDATA%\SlimVid\bin` on startup; if missing, offers a one-click downloader (`gyan.dev` essentials ZIP) with progress/cancel or manual folder selection.

## License

SlimVid is licensed under the [MIT License](LICENSE) (Copyright (c) 2026 deku).
FFmpeg is not bundled and is distributed separately under GPL v3 / LGPL by its maintainers.

## Build & Test

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```
