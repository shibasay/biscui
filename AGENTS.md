# Workspace Guide for BISCUI — Bridge & Ideation Studio for ComfyUI (Rust / Windows)

## Privacy & Safety Rules (MANDATORY)
- NEVER read, inspect, or fetch real user workflow files from any existing ComfyUI installation or live ComfyUI `/userdata/workflows` / `/history` endpoints.
- All tests MUST use synthetic sample workflow JSON fixtures created inside unit/integration tests and local ephemeral mock servers.

## Windows Rust Build & Test Commands
- Before running `cargo`, initialize the MSVC x64 toolchain in `cmd.exe` or PowerShell:
  `call "C:\Program Files (x86)\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvars64.bat" > nul`
- Standard dev/test build profile: `cargo build --profile fast-release -j 8` (`target/fast-release/biscui.exe`)
- Full release build profile: `cargo build --release -j 8` (`target/release/biscui.exe`)
- Running tests: `cargo test --offline -j 8` (or `cargo test -j 8` if dependencies are already cached; avoid unnecessary network calls)
- Targeted module tests: `cargo test --offline -j 8 <module_filter>`
- Always keep parallelism at `-j 8` (`.cargo/config.toml` also sets `jobs = 8`).

## Architecture Overview
- `src/models.rs`: Shared domain types, settings, workflow metadata, saved prompts, chat messages.
- `src/db.rs`: SQLite storage (`rusqlite`) for workflows, saved prompts, chat messages, and settings (with automatic legacy DB migration from `ComfyUIPromptStudio`).
- `src/comfy/types.rs` & `src/comfy/converter.rs`: ComfyUI UI workflow parsing, native Subgraph (`definitions.subgraphs`) flattening, V3 `COMFY_DYNAMICCOMBO_V3` expansion, node discovery (image input / prompt input / seed), and UI JSON -> API JSON conversion using `/object_info`.
- `src/comfy/client.rs`: ComfyUI HTTP & WebSocket client (`/v2/userdata`, `/userdata`, `/object_info`, `/view`, `/prompt`, `/interrupt`, `/history`, `/free`, `/ws`).
- `src/llm/parser.rs` & `src/llm/client.rs`: Strata/OpenAI-compatible SSE streaming chat client (with `reasoning_content` separation and optional multi-image Vision `image_url`), engine-specific unload APIs (Strata `/unload?wait=1` default, Ollama, LM Studio, llama-server, custom), and prompt block extraction.
- `src/media/`: Single-item preview decoder/player (static images, animated GIF/WebP, Windows Media Foundation `IMFSourceReader` + `ffmpeg` fallback for MP4/WebM).
- `src/ui/` & `src/app.rs`: `eframe`/`egui` 3-pane Windows native GUI (Left: workflow, reference images & DB; Center: LLM chat; Right: prompt edit, continuous ComfyUI queue execution & single preview; plus Settings and About modals).
