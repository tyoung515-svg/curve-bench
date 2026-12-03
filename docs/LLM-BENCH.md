# LLM bench

Measures how fast this PC runs a language model, so a CPU, memory or GPU tune can be judged by the workload people
actually care about. It is **read-only** towards the model server: it sends fixed prompts and reads the timings; it never
changes a server's settings. Code: `crates/benchd/src/llmbench.rs`.

## What it measures

Per round: **prefill** tok/s (a ~2,000-token prompt, compute-bound) and **TTFT**, then **decode** tok/s (512 tokens out,
temperature 0, seed 42, EOS ignored, memory-bound), plus average **watts** during decode from energy counters (NVML board
energy in GPU mode, RAPL package energy in CPU mode) and **tok/s per watt**, plus **energy per token** (watts / tok/s = J/token, shown as kWh per 1M tokens because one
token is ~1e-7 kWh; GPU board or CPU package energy only, not the PC at the wall). **Provider-style pricing**: energy per million **input** tokens (the uncached prompt, repeated inside a >= 1 s energy
window), **cached input** tokens (the same prompt served from llama.cpp's prompt cache, `timings.cache_n`) and **output**
tokens (decode); the app multiplies by your electricity price ($/kWh, stored in the app on this PC only) to show $ per
1M tokens like closed providers do (`--price-kwh 0.15` on the CLI). Electricity only, board/package energy, no hardware
cost. Decode is memory-bound, so it is also shown as **effective GiB/s** (model weight bytes x decode
tok/s; KV-cache reads left out, so the true figure is a little higher) and **MBU**, memory bandwidth utilization =
effective / peak of the memory holding the weights: VRAM in GPU mode (`gpu.info`: max memory clock x 2 x bus width),
RAM in CPU mode (dmidecode configured MT/s x 8 bytes x channels; needs benchd as root). One warm-up, then 5 rounds; the table shows
the median and ± half the min-max spread. Treat a change smaller than the spread as noise.

## 1. The built-in bench (comparable across machines)

```
benchd llm-bench --download          # first time: fetches the model (532 MB) and runs GPU then CPU
benchd llm-bench                     # later runs
benchd llm-bench --mode gpu          # or --mode cpu
benchd llm-bench --json              # machine-readable
```

- Model: **Qwen3.5-0.8B Q4_K_M** from `unsloth/Qwen3.5-0.8B-GGUF`, pinned by SHA-256 (`BUILTIN` in `llmbench.rs`). It is
  downloaded only with `--download`, into `~/.local/share/curve-bench/models/` (as root: `/var/lib/curve-bench/models/`).
  A locally re-quantised copy of the "same" model is a different file and gives different numbers: the built-in score
  always uses the pinned one. Changing the model or prompts means bumping `BENCH_SET`.
- Runtime: benchd starts its own llama.cpp `llama-server` on 127.0.0.1 (a random free port) and stops it afterwards.
  It looks for `$CB_LLAMA_SERVER`, `~/.unsloth/llama.cpp/build/bin/`, `~/AI/llama.cpp*/build/bin/`, `~/.local/bin`, then
  `PATH`. **GPU mode** needs a build whose `llama-server --list-devices` shows a GPU (the Arch `llama-cpp` package is
  CPU-only); it offloads every layer. **CPU mode** hides every GPU (`CUDA_VISIBLE_DEVICES=` etc. and `-ngl 0`), so even a
  CUDA build cannot offload prompt batches. `--server /path/to/llama-server` picks one explicitly.
- Server log: `<models dir>/logs/llama-server-<mode>.log`.

First result on the development PC (CachyOS, 2026-12-03, RTX 4070 Ti SUPER on driver 620.73, Ryzen 9 9950X, Desk display mode):

| mode | prefill tok/s | TTFT ms | decode tok/s | watts | tok/s per W |
|---|---|---|---|---|---|
| gpu | ~32,200 | 53 | ~508 | ~165 (GPU board) | ~3.1 |
| cpu | ~2,020 | 847 | ~80 | ~105 (CPU package) | ~0.76 |

(256 decode tokens per round then; the default is now 512 so the GPU power window is about a second.)

MSI Claw 7 AI+ (2026-12-03; Core Ultra 7 258V Lunar Lake, Arc 140V via llama.cpp b12948 Vulkan, Windows 11, 3 runs, 512
decode tokens). Power = SoC package energy (IntelMSR RAPL), which includes the iGPU in GPU mode:

| mode | prefill tok/s | TTFT ms | decode tok/s | watts (package) | tok/s per W | kWh / 1M out | effective decode |
|---|---|---|---|---|---|---|---|
| gpu (Arc 140V) | ~2,850 | 600 | ~84.1 | ~28.6 | ~2.9 | 0.095 | 44.8 GB/s |
| cpu (4P + 4E) | ~425 | 4,021 | ~55.0 | ~29.6 | ~1.85 | 0.150 | 29.3 GB/s |

LPDDR5X-8533 on a 128-bit bus peaks at ~136.5 GB/s, so decode uses ~33 % (Arc) / ~21 % (CPU) of it; MBU is not shown on
Intel yet (no memory-speed source in benchd there).

### MoE split (`--mode split`, "Run MoE split")

How most people run a 30B+ mixture-of-experts model on a 16 GB card: every layer on the GPU except the expert weights,
which stay in system RAM (llama.cpp `--cpu-moe`). Model: **Qwen3.6-35B-A3B UD-IQ3_XXS** (35B total, ~3B active, 13.2 GB,
`unsloth/Qwen3.6-35B-A3B-GGUF`, pinned by SHA-256 as `BUILTIN_MOE`). If an identical file already exists under
`~/AI/models`, `~/models` or the Hugging Face cache, it is hash-checked and linked in as a reflink copy (no extra space on
btrfs) instead of downloaded. Power = GPU board + CPU package (both do the work). Effective GiB/s and MBU are not
estimated here: each token reads only the active experts, split between VRAM and RAM. Development PC, first run: ~726 prefill /
~64 decode tok/s at ~212 W, ~2.4 GB VRAM held.

## 2. Linking your own model server (people and agents)

Any server you already run can be benched as-is. Start it the way you normally do, then point the bench at it:

```
benchd llm-bench --url http://127.0.0.1:PORT                 # power sampled on the GPU (default)
benchd llm-bench --url http://127.0.0.1:PORT --mode cpu      # CPU-offloaded model: sample CPU package power
benchd llm-bench --url http://127.0.0.1:PORT --mode none     # no power sampling
benchd llm-bench --url http://127.0.0.1:PORT --model-name my-model   # OpenAI servers that need a model name
```

- **llama.cpp `llama-server`** (also what most `systemd --user` model units and llama-swap run): detected through
  `/props`; measured exactly from `/completion` timings. The result records the server's model path and context size.
- **Any other OpenAI-compatible server** (LM Studio, Ollama's `/v1`, vLLM, KoboldCpp...): measured by wall clock on
  `/v1/completions` (decode only, reads slightly low because it includes the short prompt). The result says
  `"estimate": true`. An API key, if the server needs one, goes in `CB_LLM_API_KEY` (never in a file or the ledger).
- **http:// only** and meant for **localhost**. A server on another machine measures *that* machine: fine to run, but
  don't compare it with this PC's tune profiles.
- A linked score is comparable **only with itself** (same server, model, quant, context and flags). Use it to compare
  tune profiles on your real workload; use the built-in score to compare machines and engines.

### For agents helping someone link their models

1. Find what they run: `systemctl --user list-units '*.service'` / their launcher scripts / `ss -ltnp` for listening
   ports. Read the unit's `ExecStart` for the port, model path, `-ngl` and context. Don't start, stop or edit their
   services without asking: something else (a chat app, an assistant, a deck button) may depend on them.
2. Health-check the endpoint (`curl -s http://127.0.0.1:PORT/health` or `/v1/models`), then run
   `benchd llm-bench --url http://127.0.0.1:PORT --runs 3` and show the table.
3. If it is CPU-offloaded (low `-ngl`), use `--mode cpu` so the watts are the CPU package's.
4. Never paste their prompts, chats or model files anywhere; the bench only uses its own fixed prompts.
5. To compare two tune profiles, keep everything else fixed and run the same command before and after; call a
   difference real only when it is bigger than the ± spread of both runs.

## Not yet

- Ledger rows (`kind: run`, `bench: "LLM"`): results are kept by the bench itself, not yet in the ledger.
- Watch mode (reading `/metrics` while your own workload runs).
- MBU on Intel (no memory-speed source in benchd there yet).
