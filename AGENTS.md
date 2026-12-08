# Workspace Guide for BISCUI — Bridge & Ideation Studio for ComfyUI (Rust / Windows)

## Privacy & Safety Rules (MANDATORY)
- NEVER read, inspect, or fetch real user workflow files from any existing ComfyUI installation or live ComfyUI `/userdata/workflows` / `/history` endpoints.
- All tests MUST use synthetic sample workflow JSON fixtures created inside unit/integration tests and local ephemeral mock servers.

## Windows Rust Build & Test Commands
- Before running `cargo`, initialize the MSVC x64 toolchain (via `x64 Native Tools Command Prompt for VS` or `vcvars64.bat` from your Visual Studio Build Tools installation).
- Standard dev/test build profile: `cargo build --profile fast-release` (`target/fast-release/biscui.exe`)
- Full release build profile: `cargo build --release` (`target/release/biscui.exe`)
- Running tests: `cargo test --offline` (or `cargo test` if dependencies need fetching)
- Targeted module tests: `cargo test --offline <module_filter>`

## Architecture Overview
- `src/models.rs`: Shared domain types, settings, workflow metadata, saved prompts, chat messages.
- `src/db.rs`: SQLite storage (`rusqlite`) for workflows, saved prompts, chat messages, and settings (with automatic legacy DB migration from `ComfyUIPromptStudio`).
- `src/comfy/types.rs` & `src/comfy/converter.rs`: ComfyUI UI workflow parsing, native Subgraph (`definitions.subgraphs`) flattening, V3 `COMFY_DYNAMICCOMBO_V3` expansion, node discovery (image input / prompt input / seed), and UI JSON -> API JSON conversion using `/object_info`.
- `src/comfy/client.rs`: ComfyUI HTTP & WebSocket client (`/v2/userdata`, `/userdata`, `/object_info`, `/view`, `/prompt`, `/interrupt`, `/history`, `/free`, `/ws`).
- `src/llm/parser.rs` & `src/llm/client.rs`: Strata/OpenAI-compatible SSE streaming chat client (with `reasoning_content` separation and optional multi-image Vision `image_url`), engine-specific unload APIs (Strata `/unload?wait=1` default, Ollama, LM Studio, llama-server, custom), and prompt block extraction.
- `src/media/`: Single-item preview decoder/player (static images, animated GIF/WebP, Windows Media Foundation `IMFSourceReader` + `ffmpeg` fallback for MP4/WebM).
- `src/ui/` & `src/app.rs`: `eframe`/`egui` 3-pane Windows native GUI (Left: workflow, reference images & DB; Center: LLM chat; Right: prompt edit, continuous ComfyUI queue execution & single preview; plus Settings and About modals).
