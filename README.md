<p align="center">
  <img src="assets/biscui_icon.png" alt="BISCUI Icon" width="96" height="96" />
</p>

# BISCUI — Bridge & Ideation Studio for ComfyUI

**BISCUI**（**B**ridge & **I**deation **S**tudio for **ComfyUI**）は、ローカル LLM（Strata / OpenAI 互換 API）とローカル ComfyUI を橋渡しし、**プロンプトのアイデア出し・管理・キュー実行・最新出力プレビュー**を 1 画面で完結させる Windows ネイティブ GUI アプリ（Rust / `eframe` + `egui`）です。

ComfyUI のノード配線画面を開かずに、保存済みワークフローを選んで参照画像を切り替え、LLM と日本語で相談しながらモデル向けプロンプトを磨き、そのまま ComfyUI のキューへ次々投入して結果を確認できます。

---

## 主な機能

### 1. ComfyUI ワークフロー連携・内蔵 UI→API コンバータ
- ローカル ComfyUI（デフォルト `http://127.0.0.1:8188`）から保存済みワークフロー一覧（`/v2/userdata` 再帰取得＋`/userdata`）と `/object_info` を自動取得
- ワークフローのお気に入り（`★`）登録・上位固定・`★のみ` 絞り込み
- **UI 形式 JSON → API 形式 JSON 変換をアプリ内に内蔵**
  - ComfyUI V1 / V3 入力スキーマ・`COMFY_DYNAMICCOMBO_V3` 動的コンボ展開
  - **ComfyUI ネイティブ Subgraph（`definitions.subgraphs`）のフラット展開**（ネスト・直列連結・プロモート済みウィジェット対応）
  - `Reroute` / `PrimitiveNode` / `Bypass` / `Mute` / `Fast Groups Bypasser (rgthree)` などのフロントエンド専用仮想ノード処理
  - 変換が難しい特殊ワークフロー向けに、Export (API) JSON ファイルや `/history` からのフォールバック取り込みにも対応

### 2. 複数参照画像プレビュー・ノード接続マップ・プロンプト DB（左ペイン）
- ワークフロー内の複数画像入力ノード（`LoadImage`, `LoadImageWithMetadataNode` など）を自動検出し、接続先ポート（例: `image1`, `image2`）を表示
- ファイル名フィルタ欄＋ドロップダウン＋左右の `◀` / `▶` ボタンで参照画像を素早く切替・拡大プレビュー・ローカルファイル直接指定
- トポロジカル順のノード接続マップ（ホバー／ピン留めで上流・下流を可視化）
- **ワークフローごとの SQLite プロンプトライブラリ**（タイトル・日本語メモ・タグ・お気に入り・検索・ワンクリック呼び出し）

### 3. ローカル LLM チャットによるプロンプト作成（中央ペイン）
- **Strata**（デフォルト `http://127.0.0.1:8081/v1`）をはじめ OpenAI 互換 SSE ストリーミング API に対応
- `reasoning_content`（思考過程）と本文の分離表示
- モデル別システムプロンプトプリセット（Generic / Flux・Qwen-Image / SDXL・Illustrious・Pony / Wan・Hunyuan i2v / MiniMax H3 Video・Image）
- 参照画像（複数枚可）を LLM に渡す **Vision 添付 ON/OFF** 切替
- LLM 回答内のプロンプトブロックを自動抽出し、ワンクリックで右ペインへ反映
- ワークフローごとにチャット履歴を SQLite へ自動保存

### 4. キュー連続実行・VRAM 解放・単一プレビュー（右ペイン＆ツールバー）
- **連続キュー投入**: 実行中でもプロンプトや画像を変えて次のタスクを次々キュー投入可能。完了した出力から順に最新プレビューを上書き表示
- WebSocket (`/ws`) による進捗・実行ノード・残りキュー数のリアルタイム表示、および中断（`/interrupt`）
- 静止画（PNG/JPG/WebP/BMP）、アニメーション（GIF / Animated WebP）、動画（MP4 / WebM：Windows Media Foundation `IMFSourceReader`＋`ffmpeg` フォールバック）の単一アイテム再生・コマ送り・シーク対応
- **VRAM / メモリ管理**:
  - ツールバーからワンクリックで **LLM アンロード**（Strata `/unload?wait=1`・Ollama・LM Studio・llama-server・カスタム）と **ComfyUI モデル解放**（`POST /free`）
  - ComfyUI 実行前の自動 LLM アンロード／LLM 送信前の自動 ComfyUI 解放オプション

---

## 動作環境・ビルド方法（Windows）

### 前提条件
- Windows 10 / 11 (x64)
- Rust toolchain（MSVC ターゲット）
- Visual Studio Build Tools（MSVC x64 ツールチェーン）
- ローカル ComfyUI（任意で Strata 等のローカル LLM サーバ）

### ビルドとテスト

**x64 Native Tools Command Prompt for VS**（または `vcvars64.bat` で MSVC x64 環境を初期化したシェル）から `cargo` を実行します。

```bat
REM テスト実行（合成ワークフロー＆ローカルモックサーバのみ使用）
cargo test

REM 高速開発ビルド -> target\fast-release\biscui.exe
cargo build --profile fast-release

REM フル最適化リリースビルド -> target\release\biscui.exe
cargo build --release
```

---

## データ保存先

- **SQLite データベース**: `%LOCALAPPDATA%\biscui\BISCUI\data\biscui.db`
  - 旧称（`ComfyUIPromptStudio`）のデータが存在する場合、初回起動時に自動でコピー移行されます（旧ファイルはバックアップとして残ります）。
- **プレビューキャッシュ**: `%LOCALAPPDATA%\biscui\BISCUI\cache\preview`
  - 常に最新 1 件の出力のみ保持する設計で、右ペインのキャッシュ削除ボタンから手動クリアも可能です。
- 現在のパスはアプリ右上の **`ℹ About`** モーダルからも確認できます。

---

## プロジェクト構成

```text
src/
├── main.rs            # エントリポイント・日本語システムフォント読込・ウィンドウ設定
├── lib.rs             # モジュール公開
├── app.rs             # アプリ状態管理・非同期イベントループ・キュー制御
├── models.rs          # 設定・ワークフロー・プロンプト・チャットのデータモデル＆プリセット
├── db.rs              # SQLite 永続化・マイグレーション・旧 DB 自動移行
├── comfy/
│   ├── types.rs       # ComfyUI レスポンス・WebSocket イベント・解析結果型
│   ├── client.rs      # ComfyUI HTTP & WebSocket クライアント
│   └── converter.rs   # UI→API 変換・Subgraph フラット展開・V3 動的コンボ・ノード解析
├── llm/
│   ├── client.rs      # Strata / OpenAI 互換 SSE クライアント・アンロード API
│   └── parser.rs      # プロンプトブロック抽出パーサ
├── media/
│   ├── mod.rs         # 静止画・GIF/WebP・単一メディアプレイヤー
│   └── video_mf.rs    # Windows Media Foundation 動画デコーダ（ffmpeg フォールバック付）
└── ui/
    ├── toolbar.rs     # 上部ツールバー（接続・ワークフロー選択・VRAM 解放・設定・About）
    ├── left_panel.rs  # 参照画像プレビュー・ノード接続マップ・保存済みプロンプト DB
    ├── chat_panel.rs  # ローカル LLM チャット
    ├── right_panel.rs # プロンプト編集・Seed・キュー実行・最新出力プレビュー
    ├── settings_modal.rs # 設定モーダル
    └── about_modal.rs    # About モーダル
```
