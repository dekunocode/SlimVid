# SlimVid

日本語 | [English](README.en.md) | [简体中文](README.zh-CN.md)

**Rust + GPUI** で構築された、Windows 向けの高速・ミニマルなローカル動画圧縮アプリです。

「すぐ起動して、動画を入れて、GPU で一瞬で小さくする」ことに特化し、単一の軽量ウィンドウでチャット・ブログ・SNS 向けの安全な MP4 圧縮、3 秒ライブ試し圧縮、自動トリム提案まで完結できます。

![SlimVid Dark Theme — 3s Live Preview & Auto-Trim](docs/images/slimvid-dark.png)

<details>
<summary>その他のスクリーンショット（圧縮完了画面 / <code>Ctrl+K</code> コマンドパレット）</summary>

![SlimVid Compression Done](docs/images/slimvid-done.png)

![SlimVid Command Palette](docs/images/slimvid-palette.png)

</details>

---

## 主な機能（v0.3.0）

### 1. 高速起動・ミニマル単一ウィンドウ・多言語 UI＆タスクバー連携
- ネイティブ Rust + GPUI 製で瞬時に起動し、コンパクトな単一ウィンドウ（初期サイズ `760×650`・最小 `620×560`）で作業の邪魔になりません。
- **日本語 / English / 简体中文 UI 対応**: ヘッダーから言語と **Dark / Light テーマ** をワンクリックで切り替え可能。設定やプリセット・エンコーダ検出結果は `%APPDATA%\SlimVid\settings.json` に自動保存されます。
- **Windows タスクバー連携**: タスクバーアイコン上での進捗表示（`ITaskbarList3`）、ウィンドウタイトルへの進捗同期、バックグラウンド完了時の控えめなタスクバー点滅通知に対応しています。

### 2. 目標容量 MB 自動ビットレート＆Discord / ブログ / X プリセット
- 用途別に選べる **5 つのプリセット** を搭載：
  - **`Balanced`**: 画質とファイルサイズを両立する標準プリセット。
  - **`Discord 10MB`**: 9.5 MB 安全上限でチャット送信に収めるプリセット。
  - **`Blog 2MB`**: 720p・1.9 MB 目標でブログ掲載に最適なプリセット。
  - **`X / SNS`**: 15 MB 以下を目安にした SNS 投稿向けプリセット。
  - **`Custom MB`**: 任意の目標容量（MB）を数値入力して自動計算できるカスタムプリセット。
- `ffprobe` で動画の長さ・音声ビットレートを取得し、安全マージンと VBV レート制御を見込んで目標映像ビットレートと推定出力サイズをリアルタイムに表示します。

### 3. 3 秒ライブ試し圧縮＆前後スプリット比較
- 全編をエンコードする前に、再生ヘッド位置から **3 秒間だけ試し圧縮（`3s Live Preview`）** できます。
- 推定最終ファイルサイズ・削減率・処理時間を即座に確認でき、中央の分割スライダーをドラッグして **Original / Compressed (3s)** の画質差を前後スプリット比較できます。

### 4. 冒頭/末尾の静止・無音自動トリム提案
- 動画読み込み時または **`Detect Still/Silence`** から、冒頭・末尾の静止フレームや無音区間を自動検出します。
- 検出された区間は提案バッジ（例：`Cut intro 1.2s & outro 1.0s still`）で表示され、ワンクリックでトリム適用・解除できます。シークバー上の `Set In` / `Set Out` で手動調整も可能です。

### 5. `Ctrl+K` コマンドパレット
- **`Ctrl+K`**（またはヘッダーの `>_` ボタン）でコマンドパレットを開き、動画選択・サンプル動画試用・3 秒ライブ試し圧縮・自動トリム検出/適用・プリセット切替・SendTo 登録/解除・テーマ/言語切替をキーボードだけで素早く実行できます。

### 6. 初回サンプル動画試用（`Try Sample Video`）
- 手元にテスト動画がなくても、初期画面や `Ctrl+K` パレットの **`Try Sample Video`** を押すだけで、FFmpeg により冒頭・末尾に静止＆無音区間を含む 6 秒のデモ動画（`1280×720` / 30fps）を生成し、そのまま自動トリム提案・3 秒比較・圧縮まで試用できます。

### 7. ドロップ / `Ctrl+V` / SendTo 右クリック登録・解除 / バッチ圧縮
- **SendTo 右クリック登録/解除**: ヘッダーの **`SendTo`** ボタンまたは `Ctrl+K` パレットから、Windows エクスプローラーの右クリック「送る（Send To）」メニューへのショートカット登録・解除をワンクリックで切り替えられます。
- **複数ファイルのバッチキュー対応**: ドラッグ＆ドロップ、`Ctrl+V`（`CF_HDROP`）、複数選択対応ファイルダイアログ、CLI 引数（`slimvid.exe <video...>`）のいずれからでも複数動画をまとめて投入し連続圧縮できます（対応拡張子：`MP4` / `MOV` / `MKV` / `WebM` / `AVI` / `M4V` / `WMV` / `FLV` / `TS` / `MTS` / `M2TS` / `MPG` / `MPEG` / `3GP` / `OGV`）。

### 8. GPU ハードウェアエンコーダ自動検出・クリップボード共有・安全な非破壊出力
- **`h264_nvenc`（NVIDIA） → `h264_qsv`（Intel） → `h264_amf`（AMD） → `libx264`（CPU）** の順で自動検出＆キャッシュします。
- 完了画面で **`Copy File`**（複数時は **`Copy N Files`**）または `Ctrl+C` を押すと、出力ファイルを `CF_HDROP` 形式でクリップボードへコピーでき、Discord・Slack・エクスプローラーへそのまま貼り付けられます。
- 元ファイルは一切変更せず `<元ファイル名>_compressed.mp4` として保存（同名時は連番付与）。オーバーシュート時の自動破棄、`yuv420p`・`+faststart`・`-fps_mode passthrough`・奇数解像度の偶数化・音声 AAC 変換、キャンセル/終了時の Job Object クリーンアップを標準適用します。

### 9. 非同梱 FFmpeg セットアップダウンローダ
- SlimVid 本体は **MIT ライセンス** であり、FFmpeg バイナリを同梱していません。
- カスタム指定フォルダ → `%LOCALAPPDATA%\SlimVid\bin` → `PATH` の順で `ffmpeg.exe` / `ffprobe.exe` を自動検出し、未導入時はセットアップ画面から **`Download FFmpeg`**（`gyan.dev` の `ffmpeg-release-essentials.zip`）または **`Locate Folder...`** で導入できます。

---

## 動作環境

- **OS**: Windows 10 / 11 (x64)
- **FFmpeg**: `ffmpeg.exe` および `ffprobe.exe`（`PATH` 上の既存環境を自動検出、またはアプリ内ダウンローダで `%LOCALAPPDATA%\SlimVid\bin` へ取得）
- **ビルド環境**: Rust ツールチェーン（Edition 2024 対応・MSVC ターゲット `x86_64-pc-windows-msvc`）および Windows SDK（リソースコンパイラ `rc.exe`）

---

## ダウンロード（Windows x64）

[Releases](https://github.com/dekunocode/SlimVid/releases) から `slimvid.exe` をダウンロードして、そのまま起動できます（インストール不要の単一実行ファイル）。各リリースには検証用の `SHA256SUMS.txt` も同梱しています。

---

## ビルド・テスト・実行

```powershell
# ユニットテストの実行（FFmpeg 導入環境では E2E スモークテストも自動実行）
cargo test

# 静的解析（警告ゼロチェック）
cargo clippy --all-targets -- -D warnings

# リリースビルド（アイコン・バージョン情報埋め込み済み）
cargo build --release

# 実行（CLI 引数で 1 つ以上の動画ファイルを直接渡すことも可能）
.\target\release\slimvid.exe
.\target\release\slimvid.exe path\to\video1.mp4 path\to\video2.mov
```

---

## プロジェクト構成

```text
├── .github/workflows/    # Windows x64 リリース自動ビルドワークフロー
├── docs/images/          # README 用スクリーンショット (Dark / Done / Palette)
├── resources/            # Win32 アプリケーションアイコン・バージョン情報 (.rc / .ico)
└── src/
    ├── main.rs           # アプリ起動・CLI 引数・ウィンドウ設定・終了時クリーンアップ
    ├── i18n.rs           # 日本語 / English / 简体中文 UI ローカライズ
    ├── sendto.rs         # Windows「送る（Send To）」ショートカット登録/解除
    ├── settings.rs       # JSON 設定の読み書き・エンコーダキャッシュ永続化
    ├── win32.rs          # Win32 HWND・Job Object・ITaskbarList3・CF_HDROP・Explorer 表示
    ├── core/             # FFmpeg 探索/取得・GPU 自動判定・圧縮エンジン・3秒プレビュー・自動トリム検出・サンプル動画生成
    └── ui/               # GPUI メイン画面・スプリット比較・Ctrl+K パレット・入力欄・テーマ
```

---

## ライセンス

This project is licensed under the **MIT License** (Copyright (c) 2026 deku) — 詳細は [LICENSE](LICENSE) を参照してください。

※ FFmpeg は本リポジトリおよびバイナリに同梱されておらず、FFmpeg プロジェクトおよび配布元（例：`gyan.dev`）により **GPL v3 / LGPL** ライセンスの下で別途提供されています。
