# SlimVid

[日本語](README.md) | [English](README.en.md) | 简体中文

基于 **Rust + GPUI** 构建的 Windows 高速、极简本地视频压缩工具。

专注于“启动即用、拖入视频、GPU 瞬间压小”，在单个轻量窗口内即可完成适合聊天、博客与社交分享的安全 MP4 压缩、3 秒实时试压对比以及自动裁剪建议。

![SlimVid Dark Theme — 3s Live Preview & Auto-Trim](docs/images/slimvid-dark.png)

<details>
<summary>更多截图（压缩完成界面 / <code>Ctrl+K</code> 命令面板）</summary>

![SlimVid Compression Done](docs/images/slimvid-done.png)

![SlimVid Command Palette](docs/images/slimvid-palette.png)

</details>

---

## 主要功能（v0.3.0）

### 1. 快速启动 · 极简单窗口 · 多语言界面与任务栏联动
- 使用原生 Rust + GPUI 构建，瞬间启动，紧凑单窗口（初始尺寸 `760×650`，最小 `620×560`），不打扰日常操作。
- **日 / 英 / 简体中文多语言 UI** 与标题栏一键 **Dark / Light 主题** 切换，设置、预设与编码器缓存会自动保存至 `%APPDATA%\SlimVid\settings.json`。
- **任务栏联动**：通过 Windows `ITaskbarList3` 在任务栏图标显示实时进度并同步窗口标题，后台完成时轻柔闪烁提醒。

### 2. 目标容量 MB 自动码率与 Discord / 博客 / X 预设
- 内置 **5 档实用预设**：
  - **`Balanced`**：兼顾画质与体积的标准预设。
  - **`Discord 10MB`**：9.5 MB 安全上限，适合聊天软件发送。
  - **`Blog 2MB`**：720p · 1.9 MB 目标，适合博客文章嵌入。
  - **`X / SNS`**：15 MB 以下，适合社交平台上传。
  - **`Custom MB`**：自由输入目标容量（MB），自动计算所需码率。
- 通过 `ffprobe` 获取时长与音频码率，结合安全余量与 VBV 码率控制，实时显示目标视频码率与预估输出大小。

### 3. 3 秒实时试压与前后分屏对比
- 全片编码前，可从当前播放头位置点击 **`3s Live Preview`** 仅试压 3 秒。
- 即时查看预估最终体积、压缩率与耗时，并拖动中间分隔线在 **Original / Compressed (3s)** 之间进行前后分屏画质对比。

### 4. 开头/结尾静止与静音自动裁剪建议
- 加载视频后自动检测（或点击 **`Detect Still/Silence`** 手动检测）开头与结尾的静止画面及静音片段。
- 检测到可裁剪区间时会显示提示徽章（例如 `Cut intro 1.2s & outro 1.0s still`），一键即可应用或重置，也支持在进度条上使用 `Set In` / `Set Out` 手动微调。

### 5. `Ctrl+K` 命令面板
- 按下 **`Ctrl+K`**（或点击标题栏的 `>_` 按钮）打开命令面板，纯键盘快速执行打开视频、生成示例视频、3 秒实时试压、自动裁剪检测/应用、切换预设、SendTo 注册/卸载以及切换语言或主题。

### 6. 首次启动示例视频试用（`Try Sample Video`）
- 手头没有测试视频时，在初始界面或 `Ctrl+K` 面板点击 **`Try Sample Video`**，即可通过 FFmpeg 动态生成一段带开头/结尾静止静音段的 6 秒演示视频（`1280×720` / 30fps），直接体验自动裁剪、3 秒对比与完整压缩流程。

### 7. 拖拽投放 · `Ctrl+V` · SendTo 右键菜单注册/卸载 · 批量队列
- **SendTo 右键注册/卸载**：点击标题栏的 **`SendTo`** 按钮（或通过 `Ctrl+K`），即可一键在 Windows 资源管理器右键“发送到（Send To）”菜单中注册或卸载 SlimVid。
- **批量压缩队列**：支持拖拽、`Ctrl+V`（`CF_HDROP`）、多选文件对话框及命令行参数（`slimvid.exe <video...>`）导入单个或多个视频（支持 `MP4` / `MOV` / `MKV` / `WebM` / `AVI` / `M4V` / `WMV` / `FLV` / `TS` / `MTS` / `M2TS` / `MPG` / `MPEG` / `3GP` / `OGV`）。

### 8. GPU 编码器自动检测 · 剪贴板分享 · 非破坏性安全输出
- 按 **`h264_nvenc`（NVIDIA） → `h264_qsv`（Intel） → `h264_amf`（AMD） → `libx264`（CPU 回退）** 顺序自动检测并缓存。
- 压缩完成后点击 **`Copy File`**（多文件时为 **`Copy N Files`**）或按 `Ctrl+C`，可将输出 MP4 以 `CF_HDROP` 格式复制至剪贴板，直接粘贴发送到 Discord、Slack 或资源管理器。
- 绝不修改原文件，输出为 `<原文件名>_compressed.mp4`（重名自动追加序号），输出不小于原文件时自动丢弃；默认应用 `yuv420p`、`+faststart`、`-fps_mode passthrough`、奇数分辨率偶数化及 AAC 音频回退，并通过 Job Object 确保取消或退出时无残留进程。

### 9. 非内置 FFmpeg 引导下载器
- SlimVid 本体采用 **MIT 许可证**，不内置 FFmpeg 二进制文件。
- 按 自定义目录 → `%LOCALAPPDATA%\SlimVid\bin` → `PATH` 顺序检测 `ffmpeg.exe` 与 `ffprobe.exe`；缺失时可通过 **`Download FFmpeg`**（`gyan.dev` 的 `ffmpeg-release-essentials.zip`）或 **`Locate Folder...`** 完成配置。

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
├── docs/images/          # README 截图 (Dark / Done / Palette)
├── resources/            # Win32 应用图标与版本信息 (.rc / .ico)
└── src/
    ├── main.rs           # 应用启动、命令行参数解析、窗口配置与退出清理
    ├── i18n.rs           # 日语 / 英语 / 简体中文多语言本地化
    ├── sendto.rs         # Windows 右键“发送到（Send To）”注册/卸载
    ├── settings.rs       # JSON 配置读写与编码器缓存持久化
    ├── win32.rs          # Win32 HWND、Job Object、任务栏进度、CF_HDROP 与资源管理器定位
    ├── core/             # FFmpeg 查找/下载、GPU 检测、压缩引擎、3秒试压、自动裁剪与示例视频生成
    └── ui/               # GPUI 主界面、分屏对比、Ctrl+K 命令面板、输入框与主题
```

---

## 许可证

This project is licensed under the **MIT License** (Copyright (c) 2026 deku) — 详情请参阅 [LICENSE](LICENSE)。

※ FFmpeg 未包含在本仓库及发行二进制文件中，由 FFmpeg 项目及分发方（例如 `gyan.dev`）依据 **GPL v3 / LGPL** 许可证另行提供。
