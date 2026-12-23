# SlimVid

[日本語](README.md) | [English](README.en.md) | 简体中文

基于 **Rust + GPUI** 构建的 Windows 高速、极简本地视频压缩工具。

专注于“启动即用、拖入视频、GPU 瞬间压小”，去掉复杂的设置界面，仅通过一个轻量单窗口即可完成适合聊天、邮件和网页分享的安全 MP4 压缩。

![SlimVid Dark Theme](docs/images/slimvid-dark.png)

<details>
<summary>压缩完成界面（Done）截图</summary>

![SlimVid Compression Done](docs/images/slimvid-done.png)

</details>

---

## 主要功能

### 1. 快速启动 · 极简单窗口 · Windows 任务栏联动
- 使用原生 Rust + GPUI 构建，瞬间启动，紧凑单窗口（初始尺寸 `560×420`），不打扰日常操作。
- 可在标题栏一键切换 **Dark / Light 主题**。所选主题、预设和编码器检测结果会自动保存至 `%APPDATA%\SlimVid\settings.json`。
- **任务栏进度与状态同步**：压缩期间通过 Windows `ITaskbarList3` 在任务栏图标上实时显示进度，并同步更新窗口标题；若压缩完成时窗口处于后台，任务栏图标会轻柔闪烁提醒。

### 2. 多途径导入 · 批量队列 · 剪贴板快速分享
- **拖拽投放**：将单个或多个视频文件拖入窗口即可立即开始压缩或加入批量队列（完成或出错界面也可直接拖入下一批视频）。
- **剪贴板粘贴（`Ctrl+V`）**：在 Windows 资源管理器中复制一个或多个视频文件（`Ctrl+C`），切回 SlimVid 按下 `Ctrl+V`（`CF_HDROP`）即可开始或排队压缩。
- **多选文件浏览**：点击 **Browse Video...** 可在系统文件对话框中一次选择多个视频（支持扩展名：`MP4` / `MOV` / `MKV` / `WebM` / `AVI` / `M4V` / `WMV` / `FLV` / `TS` / `MTS` / `M2TS` / `MPG` / `MPEG` / `3GP` / `OGV`）。
- **命令行启动（`slimvid.exe <video...>`）**：支持通过命令行参数传入一个或多个视频路径，也可配合 Windows 右键“发送到（Send To）”或直接将视频文件拖到 `slimvid.exe` 上启动批量压缩。
- **剪贴板复制输出（`Copy File` / `Copy N Files` / `Ctrl+C`）**：压缩完成后，点击 **Copy File**（多文件时为 **Copy N Files**）按钮或按下 `Ctrl+C`，即可将输出 MP4 文件以 `CF_HDROP` 格式写入系统剪贴板，方便直接在 Discord、Slack 或资源管理器中按 `Ctrl+V` 粘贴发送。

### 3. GPU 硬件编码器自动检测与缓存
- 在后台对可用的 H.264 硬件编码器进行实际测试，并按 **`h264_nvenc`（NVIDIA） → `h264_qsv`（Intel） → `h264_amf`（AMD） → `libx264`（CPU 回退）** 的顺序自动选择最快的编码器。
- 检测结果会与 FFmpeg 路径绑定缓存，下次启动零等待即可使用（也可点击标题栏的编码器徽章手动重新检测）。

### 4. 三档简洁预设与一键重压 / 重试
- **`Balanced`**：兼顾观感画质与文件体积的标准预设。
- **`<= 10 MB`**：适用于 Discord 与聊天软件发送的目标体积预设。
- **`<= 25 MB`**：适用于邮件附件与网页上传的目标体积预设。
- 选择目标体积预设时，会通过 `ffprobe` 读取视频时长和音频码率，并扣除 **9% 安全余量** 以容纳 1-pass GPU 码率控制与 MP4 容器开销，自动计算目标视频码率。
- **一键重压与重试**：在压缩完成（Done）界面可切换其他预设一键 **Re-run**；若输出未小于原文件（Overshoot），可直接点击 **Try <= 10 MB** 尝试更小体积预设；压缩失败时也可点击 **Retry** 立即重试。

### 5. 非破坏性输出 · 超大自动丢弃 · 高播放兼容性
- **绝不修改原文件**：压缩过程写入临时文件，完成后保存在原目录，命名为 `<原文件名>_compressed.mp4`。若同名文件已存在，则自动追加序号（如 `_compressed_2.mp4`）防止覆盖。
- **超出原体积自动丢弃**：对于已高度压缩的视频，若输出体积不小于原文件，会自动删除临时文件并保留原文件。
- **安全的默认编码参数**：默认应用 `yuv420p`、`+faststart`（Web 播放优化）、VFR 安全的 `-fps_mode passthrough`、奇数分辨率自动缩放为偶数，以及将非 AAC/MP3 音频（Opus / PCM / FLAC 等）自动转换为 AAC 128k。
- **可靠的取消与退出清理**：取消或关闭窗口时，通过 Windows Job Object（`KILL_ON_JOB_CLOSE`）立即终止整个 FFmpeg 进程树，不残留临时文件。

### 6. 非内置 FFmpeg 引导下载器
- SlimVid 本体采用 **MIT 许可证**，不内置 FFmpeg 二进制文件。
- 启动时按 自定义目录 → `%LOCALAPPDATA%\SlimVid\bin` → `PATH` 的顺序快速检测 `ffmpeg.exe` 和 `ffprobe.exe`。
- 未检测到 FFmpeg 时会显示设置界面，可通过 **Download FFmpeg**（从 `gyan.dev` 的 `ffmpeg-release-essentials.zip` 带进度条与取消功能安全下载并解压）或 **Locate Folder...**（指定已有 FFmpeg 目录）完成首次配置。

---

## 运行环境

- **操作系统**：Windows 10 / 11 (x64)
- **FFmpeg**：`ffmpeg.exe` 与 `ffprobe.exe`（自动检测 `PATH` 中已有环境，或通过内置下载器获取至 `%LOCALAPPDATA%\SlimVid\bin`）
- **构建环境**：Rust 工具链（支持 Edition 2024，MSVC 目标 `x86_64-pc-windows-msvc`）及 Windows SDK（资源编译器 `rc.exe`）

---

## 下载（Windows x64）

从 [Releases](https://github.com/dekunocode/SlimVid/releases) 下载 `slimvid.exe` 即可直接运行（免安装单文件可执行程序）。每个版本均附带用于校验的 `SHA256SUMS.txt`。

---

## 构建、测试与运行

```powershell
# 运行单元测试（已安装 FFmpeg 的环境会自动执行 E2E 冒烟测试）
cargo test

# 静态检查（警告视为错误）
cargo clippy --all-targets -- -D warnings

# 发布构建（已嵌入图标与版本信息）
cargo build --release

# 运行（可选传入一个或多个视频路径）
.\target\release\slimvid.exe [<video...>]
```

---

## 项目结构

```text
├── .github/workflows/    # Windows x64 发布自动构建工作流
├── docs/images/          # README 截图 (Dark / Done)
├── resources/            # Win32 应用图标与版本信息 (.rc / .ico)
└── src/
    ├── main.rs           # 应用启动、命令行参数解析、窗口配置与退出清理
    ├── settings.rs       # JSON 配置读写与编码器缓存持久化
    ├── win32.rs          # Win32 HWND、Job Object、任务栏进度、CF_HDROP 剪贴板与资源管理器定位
    ├── core/             # FFmpeg 查找/下载、GPU 自动检测、ffprobe 解析与压缩引擎
    └── ui/               # GPUI 主界面、批量队列状态、设置界面与 Dark/Light 主题
```

---

## 许可证

This project is licensed under the **MIT License** (Copyright (c) 2026 deku) — 详情请参阅 [LICENSE](LICENSE)。

※ FFmpeg 未包含在本仓库及发行二进制文件中，由 FFmpeg 项目及分发方（例如 `gyan.dev`）依据 **GPL v3 / LGPL** 许可证另行提供。
