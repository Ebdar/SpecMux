\# SpecMux



!\[Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)

!\[License](https://img.shields.io/badge/License-MIT-green)

!\[OpenAI Compatible](https://img.shields.io/badge/API-OpenAI%20Compatible-blue)



\*\*Speculative Execution \& KV-Multiplexer Proxy for Local LLM Agents.\*\*



`SpecMux` sits between your CLI coding agent / IDE (`127.0.0.1:8081`) and your local inference server (`127.0.0.1:8080`), putting idle CPU cores and system RAM to work in parallel with your GPU (`llama.cpp`, `Strata`, `Ollama`, `LM Studio`).



!\[SpecMux TUI Dashboard](assets/tui.png)



\## Benchmark (RTX 4060 Ti 16GB + 12-Thread CPU, Qwen4-35B-A3B)



| Scenario | Direct (`:8080`) | SpecMux (`:8081`) | Speedup |

| :--- | :---: | :---: | :---: |

| \*\*Live AST Kill-Switch\*\* (aborts syntax error on line 4) | `11.32 s` | `1.41 s` | \*\*8.02x\*\* |

| \*\*KV-Mux Deduplication\*\* (4 KB repeated tool output) | `7.52 s` | `4.36 s` | \*\*1.72x\*\* |



\## How It Works



```text

\[CLI Agent / IDE] --(:8081)--> \[ SpecMux (Rust CPU Engine) ] --(:8080)--> \[ GPU Inference ]

&#x20;                                |- KV-Mux: prefix stabilization \& duplicate tool compression

&#x20;                                |- AST Kill-Switch: live Tree-Sitter (Python/Rust) stream abort

&#x20;                                |- RAM-Prefetch: speculative file caching during tool\_calls

&#x20;                                '- MoE-Warmup: 1-token domain expert pre-warming on idle GPU

