<img width="808" height="640" alt="without" src="https://github.com/user-attachments/assets/5b0ada5b-7b47-4ef3-a587-b63c02623a9f" /># SpecMux

![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)
![Version](https://img.shields.io/badge/Release-v1.1.0-brightgreen)
![License](https://img.shields.io/badge/License-MIT-green)
![OpenAI Compatible](https://img.shields.io/badge/API-OpenAI%20Compatible-blue)

**CPU+GPU Co-Processor & Speculative Execution Proxy for Local LLM Agents.**

`SpecMux` sits between your CLI coding agent / IDE (`127.0.0.1:8081`) and your local inference backend (`127.0.0.1:8080`), turning idle multi-core CPU threads and system RAM into a zero-VRAM (`0 MB VRAM`) co-processor for `llama.cpp`, `Strata`, `Ollama`, and `LM Studio`.

![SpecMux v1.1 TUI Dashboard](assets/tui.png)

## Side-by-Side Comparison (Without vs With SpecMux)

`SpecMux` does not artificially overclock raw GPU `tok/s` — instead, it eliminates wasted compute time during autonomous coding runs by cutting broken syntax or repetition loops the millisecond they appear and automatically healing the response:

<table>
  <tr>
    <th align="center">Without SpecMux (<code>Direct :8080</code> — 10.0s broken output + ~11s manual retry = ~21s)</th>
    <th align="center">With SpecMux (<code>Proxy :8081</code> — 1.4s abort + instant Auto-Heal = 11.4s working code)</th>
  </tr>
  <tr>
    <td align="center"><img src="<img width="808" height="640" alt="without" src="<img width="808" height="640" alt="without" src="https://github.com/user-attachments/assets/5b0ada5b-7b47-4ef3-a587-b63c02623a9f" />" />
" alt="Without SpecMux" width="100%"></td>
    <td align="center"><img src="
" alt="With SpecMux" width="100%"></td>
  </tr>
</table>

> **Note on the demo above:** In this synthetic test prompt, the user explicitly instructs the model to inject a syntax error on line 4, so the model reproduces it on the first pass and `Auto-Heal` immediately fixes it on regeneration. In real coding sessions, `Auto-Heal` catches accidental syntax errors or repetition loops mid-stream and recovers cleanly without breaking the agent loop.

## Benchmark (RTX 4060 Ti 16GB + 12-Thread CPU, Qwen4-35B-A3B)

| Scenario | Direct (`:8080`) | SpecMux (`:8081`) | Impact |
| :--- | :---: | :---: | :---: |
| **Early Error Abort (`AST Kill-Switch`)** (line 4 syntax error) | `11.32 s` (wasted) | `1.41 s` (aborted) | **9.91 s saved (8.02x)** |
| **Prompt Prefill (`KV-Mux` & `Context-Guard`)** (4 KB repeated tool output) | `7.52 s` | `4.36 s` | **1.72x faster prefill** |
| **Repeated Turn Replay (`Exact-Cache`)** (identical context in RAM) | `3.10 s` | `0.2 ms` | **Zero-GPU hit** |
## How It Works

```text
[CLI Agent / IDE] --(:8081)--> [ SpecMux v1.1 (12-Thread CPU Engine) ] --(:8080)--> [ GPU Inference ]
                                 |- AST Kill-Switch + Auto-Heal: live Tree-Sitter (Py/Rs) error abort & retry
                                 |- KV-Mux & Context-Guard: prefix consolidation + 16GB VRAM window protection
                                 |- Agent Loop-Breaker: intercepts 3x identical tool calls & forces new strategy
                                 |- Live Repo-Map: Tree-Sitter project symbol map injected into system prompt
                                 |- Exact-Cache & RAM-Prefetch: 0.2 ms RAM turn replay & speculative file reads
                                 `- Auto MoE-Warmup: 1-token domain expert pre-warming on idle GPU
```

1. **Live AST Kill-Switch & Auto-Heal (`tree-sitter`):** Parses streamed Python and Rust code blocks and `write_file` tool arguments line-by-line on CPU (while safely ignoring multi-line brackets and strings). The instant a syntax error or 3x repetition loop occurs, `SpecMux` cuts the upstream GPU stream, bumps `temperature` and `repeat_penalty`, and regenerates valid code automatically.
2. **KV-Mux & Context-Guard (16GB VRAM Protection):** Consolidates `system` prompts at index `0` for maximum KV-cache reuse, deduplicates identical tool outputs, and compresses verbose older tool logs once total context exceeds 36K chars - keeping long 2-hour agent sessions inside fast VRAM without PCIe RAM spillover.
3. **Agent Loop-Breaker:** Hashes tool call sequences and intervenes whenever an agent repeats the exact same tool call 3 times in a row, preventing 20-minute stalls.
4. **Live Tree-Sitter Repo-Map:** Scans workspace `.rs` and `.py` files on CPU (`mtime`-cached) and injects a concise function/struct map into the system prompt so agents locate targets on turn 1.
5. **Exact-Cache & Speculative RAM-Prefetch:** Pre-loads files mentioned in streaming text or `read_file` arguments into an `mtime`-validated RAM cache (`< 0.3 ms`), and serves identical low-temperature turns directly from RAM in `0.2 ms`.
6. **Auto MoE-Warmup:** Detects the active coding domain (`Rust`, `Python`, `SQL`) and sends a 1-token probe strictly when `gpu_busy == false` so Mixture-of-Experts weights stay hot in VRAM.

## How to Use After Downloading `specmux.exe`

You do not need Rust or Python installed to run the pre-built binary from [Releases](https://github.com/Ebdar/SpecMux/releases):

### Step 1: Start your local LLM backend (port `8080`)
Launch your local inference server as usual:
* **llama.cpp:** `llama-server -m your-model.gguf --port 8080`
* **Strata:** `strata launch ...` (serves on `127.0.0.1:8080` by default)
* **Ollama / LM Studio:** note their local port (`11434` for Ollama, `1234` for LM Studio)

### Step 2: Run `specmux.exe` (port `8081`)
Double-click `specmux.exe` or launch it from PowerShell/Terminal pointing to your project folder:
```powershell
.\specmux.exe --workspace D:\YourProject
```
Optional CLI flags:
* `--port 8081` - local proxy port (default: `8081`)
* `--target http://127.0.0.1:8080` - upstream LLM server URL (e.g. `http://127.0.0.1:11434` for Ollama)
* `--workspace <PATH>` - project directory for `Live Repo-Map` and `RAM-Prefetch`
* `--demo` - disable `Auto-Heal` retry to showcase raw 1-pass `Kill-Switch` aborts

Keep the `SpecMux` TUI dashboard running in the background (`r` resets stats, `q` quits).

### Step 3: Point your AI agent or IDE to `http://127.0.0.1:8081/v1`
Change the API Base URL in your coding agent from `:8080` to `:8081`:
* **Cline / Roo Code / Continue / OpenCode:** Select **OpenAI Compatible** and set Base URL to `http://127.0.0.1:8081/v1`.
* **Custom Python / JS Agents:** `OpenAI(base_url="http://127.0.0.1:8081/v1", api_key="local")`.

## Build from Source

```bash
git clone https://github.com/Ebdar/SpecMux.git
cd SpecMux
cargo build --release
./target/release/specmux
```
