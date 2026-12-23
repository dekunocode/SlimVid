# SlimVid

日本語 | [English](README.en.md) | [简体中文](README.zh-CN.md)

**Rust + GPUI** で構築された、Windows 向けの高速・ミニマルなローカル動画圧縮アプリです。

「すぐ起動して、動画を入れて、GPU で一瞬で小さくする」ことに特化し、複雑な設定画面を排した単一の軽量ウィンドウだけで、チャットやメール・Web 共有向けの安全な MP4 圧縮を完結できます。

![SlimVid Dark Theme](docs/images/slimvid-dark.png)

<details>
<summary>圧縮完了画面（Done）のスクリーンショット</summary>

![SlimVid Compression Done](docs/images/slimvid-done.png)

</details>

---

## 主な機能

### 1. 高速起動・ミニマル単一ウィンドウ＆タスクバー連携
- ネイティブ Rust + GPUI 製で瞬時に起動し、コンパクトな単一ウィンドウ（初期サイズ `560×420`）で作業の邪魔になりません。
- **Windows タスクバー連携**: タスクバーアイコン上での進捗表示（`ITaskbarList3`）、ウィンドウタイトルへの進捗状況の同期、ウィンドウがバックグラウンドにある状態で完了した際の控えめなタスクバー点滅通知に対応しています。
- ヘッダーから **Dark / Light テーマ** をワンクリックで切り替え可能。選択したテーマ・プリセット・エンコーダ検出結果は `%APPDATA%\SlimVid\settings.json` に自動保存されます。

### 2. ドロップ / `Ctrl+V` / CLI 引数で即座にバッチ圧縮
- **複数ファイルのバッチキュー対応**: ドラッグ＆ドロップ、`Ctrl+V`、複数選択対応のファイルダイアログ、コマンドライン引数のいずれからでも複数動画をまとめて投入し、順番に連続圧縮できます（完了画面やエラー画面から直接次の動画を追加・開始することも可能）。
- **ドラッグ＆ドロップ**: 動画ファイルをウィンドウへドロップするだけで即座に圧縮を開始します。
- **クリップボード貼り付け（`Ctrl+V`）**: Windows エクスプローラーで動画ファイルをコピー（`Ctrl+C`）し、SlimVid 上で `Ctrl+V`（`CF_HDROP`）を押すだけで圧縮を開始できます。
- **CLI 引数・送る（Send To）起動**: `slimvid.exe <video...>` の形式で動画を渡して起動できます。`slimvid.exe` へのファイル直接ドロップや、Windows の「送る（Send To）」メニューからの起動にも対応しています。
- **ファイル選択**: **Browse Video...** ボタンから標準ファイルダイアログで単体または複数の動画を選ぶこともできます（対応拡張子：`MP4` / `MOV` / `MKV` / `WebM` / `AVI` / `M4V` / `WMV` / `FLV` / `TS` / `MTS` / `M2TS` / `MPG` / `MPEG` / `3GP` / `OGV`）。

### 3. GPU ハードウェアエンコーダ自動検出＆キャッシュ
- 利用可能な H.264 ハードウェアエンコーダをバックグラウンドで実テストし、**`h264_nvenc`（NVIDIA） → `h264_qsv`（Intel） → `h264_amf`（AMD） → `libx264`（CPU フォールバック）** の順で最速のエンコーダを自動選択します。
- 検出結果は FFmpeg パスと紐づけてキャッシュされるため、次回起動時は待ち時間ゼロで即利用できます（ヘッダーのエンコーダバッジをクリックして手動再検出も可能）。

### 4. 迷わない 3 つのプリセット＆ワンクリック再圧縮
- **`Balanced`**: 見た目の画質とファイルサイズを両立する標準プリセット。
- **`<= 10 MB`**: Discord やチャット送信向けの目標サイズプリセット。
- **`<= 25 MB`**: メール添付や Web アップロード向けの目標サイズプリセット。
- サイズ指定プリセットでは `ffprobe` で動画の長さと音声ビットレートを取得し、1 パス GPU レート制御および MP4 コンテナのオーバーヘッドを見込んだ **9% の安全マージン** を差し引いて目標映像ビットレートを自動計算します。
- **完了後・オーバーシュート・エラー時のワンクリック再実行**: 完了画面（Done）から別プリセットを選んでワンクリックで再圧縮できるほか、オーバーシュート時には **`Try <= 10 MB`** ボタンですぐにサイズ制限圧縮を試し、エラー時には **`Retry`** ボタンで同じ設定のまま即座に再試行できます。

### 5. クリップボード共有（`Copy File` / `Ctrl+C`）・非破壊出力・高い再生互換性
- **`Copy File` / `Ctrl+C` でそのまま共有**: 圧縮完了画面で **Copy File**（複数ファイルのバッチ完了時は **Copy N Files**）ボタンをクリックするか `Ctrl+C` を押すと、出力ファイルが `CF_HDROP` 形式でクリップボードにコピーされ、Discord・Slack・Windows エクスプローラー等へそのまま `Ctrl+V` で貼り付けられます（完了時にユーザー操作なしでクリップボードを自動上書きすることはありません）。
- **元ファイルを絶対に変更しない**: 圧縮中は一時ファイルへ書き出し、完了後に `<元ファイル名>_compressed.mp4` として同じフォルダに保存します。同名ファイルが既にある場合は `_compressed_2.mp4` のように連番を付与して上書きを防ぎます。
- **オーバーシュート自動破棄**: 既に高度に圧縮された動画などで出力サイズが元ファイル以上になった場合、一時ファイルを自動破棄して元ファイルを保持します。
- **安全な既定エンコード設定**: `yuv420p`・`+faststart`（Web 再生最適化）・VFR 安全な `-fps_mode passthrough`・奇数解像度の自動偶数リサイズ・AAC/MP3 以外の音声（Opus / PCM / FLAC 等）の AAC 128k 自動変換を標準適用します。
- **確実な中断・終了クリーンアップ**: キャンセル時やウィンドウ終了時は Windows Job Object（`KILL_ON_JOB_CLOSE`）により FFmpeg プロセスツリーごと即座に終了し、一時ファイルを残しません。

### 6. 非同梱 FFmpeg セットアップダウンローダ
- SlimVid 本体は **MIT ライセンス** であり、FFmpeg バイナリを同梱していません。
- 起動時にカスタム指定フォルダ → `%LOCALAPPDATA%\SlimVid\bin` → `PATH` の順で `ffmpeg.exe` と `ffprobe.exe` を高速検出します。
- 未導入環境ではセットアップ画面を表示し、**Download FFmpeg**（`gyan.dev` の `ffmpeg-release-essentials.zip` から進捗表示・キャンセル対応で安全に取得＆展開）または **Locate Folder...**（既存の FFmpeg フォルダ指定）で初回セットアップを完了できます。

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
├── docs/images/          # README 用スクリーンショット (Dark / Done)
├── resources/            # Win32 アプリケーションアイコン・バージョン情報 (.rc / .ico)
└── src/
    ├── main.rs           # アプリ起動・CLI 引数・ウィンドウ設定・終了時クリーンアップ
    ├── settings.rs       # JSON 設定の読み書き・エンコーダキャッシュ永続化
    ├── win32.rs          # Win32 HWND・Job Object・ITaskbarList3 進捗/点滅・CF_HDROP クリップボード・Explorer 表示
    ├── core/             # FFmpeg 探索/取得・GPU 自動判定・ffprobe 解析・圧縮エンジン
    └── ui/               # GPUI メイン画面・セットアップ画面・Dark/Light テーマ
```

---

## ライセンス

This project is licensed under the **MIT License** (Copyright (c) 2026 deku) — 詳細は [LICENSE](LICENSE) を参照してください。

※ FFmpeg は本リポジトリおよびバイナリに同梱されておらず、FFmpeg プロジェクトおよび配布元（例：`gyan.dev`）により **GPL v3 / LGPL** ライセンスの下で別途提供されています。
