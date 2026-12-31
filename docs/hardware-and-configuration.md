# Hardware-Adaptive Execution & Configuration Guide

This guide consolidates `flow` **v2.8.0** configuration architecture, hardware sizing recommendations for **Apple M1 Max 64 GB (`aristotele` / Strata)** vs **Mac mini M4 16 GB (`parmenide` / Splash)**, verified benchmark findings, Strata/MTP regression notes, copy-paste TOML presets, and operational troubleshooting.

> **Baseline:** `flow` `v2.8.0` (`60a2df3`, frozen 2026-12-31; supersedes `v2.7.1` / `31dac07`).  
> **Related docs:** [User Manual](manual.md) · [ADR 024: Hardware-Adaptive Execution & Warm Step Sessions](adr/024-hardware-adaptive-execution-and-warm-step-sessions.md)

---

## 1. `flow` v2.8.0 Configuration Architecture

`flow` splits configuration into two layers so shared repositories stay portable across different machines:

1. **Repository config (`.flow.toml`)** — portable context budgets, verification gates, hooks, and workflow defaults.
2. **Global host config (`~/.config/flow/config.toml`)** — host-specific providers, hardware-tuned profiles, prompt caps, and warm-session behavior.

### Providers and Profiles
- **Providers (`[providers.<name>]`)** define the OpenAI-compatible endpoint (`base_url`, `model`, `context_window`, `max_prompt_tokens`, `max_tokens`, `reasoning_effort`, `cache_prompt`, `timeout_sec`).
- **Profiles (`[profiles.<name>]`)** bind a single `runner` (e.g. `native:aristotele`) plus step/context settings (`max_skills_per_step`, `max_steps`, `step_thinking`, `step_session`, and optional `max_context_tokens`).
- **Auto-sizing curve (ADR 024):** `context_options_from()` resolves the effective context window as `active_profile.context_window.or_else(|| step_provider.context_window)` and feeds `ContextBudget::for_window()`. When `max_files_per_step`, `max_prompt_tokens`, and `max_chars_per_file` are omitted on a profile, `flow` derives them automatically:

| Effective `context_window` | `max_prompt_tokens` | `max_files_per_step` | `max_chars_per_file` |
|---:|---:|---:|---:|
| `65536` (64K) | `16000` | `3` | `8000` |
| `131072` (128K) | `32000` | `6` | `16000` |
| `262144+` (256K–512K) | `65000` | `10` | `32000` |

### Warm Step Sessions (`step_session`)
`ProfileConfig.step_session` supports `auto` (default), `fresh`, and `warm`:
- **`fresh`:** starts a clean conversation on every task (`T1 -> T2 -> T3`). Recommended for low-RAM / small-window hosts where context rot is the main risk.
- **`warm`:** reuses the `NativeOpenAiRunner` message history across consecutive passing steps via `WarmSessionHandle`, appending only the next step's dynamic user prompt to preserve KV prefix cache hits (95–99%). CLI runners ignore the handle cleanly.
- **`auto`:** resolves to `warm` when `effective_context_window >= 131_072 && provider.cache_prompt == Some(true)`, and `fresh` otherwise.
- **Safety resets:** the warm thread is always cleared on `Verify:` failure, guardrail abort, `max_turns` exhaustion, or when estimated tokens exceed the warm ceiling.

> **Important distinction (`context_window` vs `max_prompt_tokens`):** `context_window` is the server's **physical limit**. `max_prompt_tokens` is `flow`'s **latency budget** that governs warm-session resets and compaction. Per ADR 024 / `src/runners/native.rs`, compaction triggers at `max(40% of max_prompt_tokens, 3000)` and warm resets at `max(60% of max_prompt_tokens, 12_000)`. In production telemetry notes (2026-12-30/31), operators also tracked a conservative 50% warm ceiling / 70% compaction rule of thumb when raising `max_prompt_tokens` on `aristotele` (`65000 -> 80000`).

### Adaptive Context Budget & `+20%` Soft Warning Band (v2.8.0)
During overnight `flowstate` runs (`#242`, `#243`), two jobs hit the 60-turn limit solely because `CONTEXT.md` reached `2101` tokens against a hard `2000`-token cap—even though with prompt caching active, an extra `1000–1500` tokens in the static prefix costs only ~6–9 s once at cold prefill (~170 tok/s) and ~0 ms on warm turns.

`v2.8.0` solved this cleanly in two places:

| Layer | File / Setting | Behavior |
|---|---|---|
| Portable repo default (`.flow.toml`) | `ContextConfig::default()` (`src/config/mod.rs`) | Raised from `100 / 2000 / 400` to **`150` lines / `3500` tokens / `600` rule tokens** |
| Soft warning band | `check_context_layer` (`src/context/layer.rs`) | **OK:** `<= 100%` (`<= 3500` tok / `<= 150` lines)<br>**WARN (exit 0):** `101%–120%` (`3501–4200` tok / `151–180` lines)<br>**ERROR (exit non-zero):** `> 120%` (`> 4200` tok / `> 180` lines) |
| Hardware injection override (`config.toml`) | `ProfileConfig::max_context_tokens` (`ContextConfig::with_profile_cap`) | Caps prompt-injected context per profile in `plan`, `craft`, and `analyze` (`4000` on M1 Max, `3500` on cloud CLIs, `2400` recommended on M4 16 GB) |

**Monorepo rollout status (2026-12-31):** all 19 repositories under `/srv/data/Projects/github/gi4nks/` were updated to `max_lines = 150`, `max_tokens = 3500`, `max_rule_tokens = 600` and passed `flow context check` (`19/19` exit `0`; `picot/.flow.toml` has 2 pre-existing non-blocking glob warnings).

### Multi-Tool Batching & Guardrails
- `prompts/step.md` instructs agents to batch independent `read_file`, `write_file`, and `edit_file` calls in a single turn (cutting single-tool round-trips where `97.6%` of wall time was LLM wait).
- Active guardrails (v2.7.0–v2.7.1): 8-turn no-progress abort, repeated `read_file`/tool-call detection, `repeat-failing-verify` (aborts one-shot after 3 executions of the same failing verify command even with edits in between), and per-turn `new` (uncached) token logging in `runs.db`.

---

## 2. Hardware Comparison: M1 Max 64 GB vs Mac mini M4 16 GB

| Property | M1 Max 64 GB (`aristotele`) | Mac mini M4 16 GB (`parmenide`) | M5 Max / Fast GPU (ref.) |
|---|---|---|---|
| **Role** | Primary autonomous `flow` + `pi` host | Always-on compact host (headless) | High-prefill tier |
| **Inference stack** | Strata.app `v0.2.47` / engine `0.1.99-metal` (`q4_lite`) | Splash `1.8.1` (`*:8002`, primary) / Ollama `0.40.21` MLX (`*:11434`, backup, mutually exclusive) | Strata / llama.cpp / vLLM |
| **Primary model** | `qwen4-35b-a3b-ultra` | `unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M` (active) or `UD-Q3_K_XL` (cached) + DFlash2 draft | `qwen4-35b-a3b`+ |
| **RAM / VRAM budget** | **64 GB unified**.<br>~21.2 GiB free at 512K (`pc=6`); ~25.6 GiB free at 128K (`pc=12`, `+4.33 GiB`) | **16 GB unified** (`iogpu.wired_limit_mb=13312` / 13.0 GiB cap).<br>OS ~2.2 GiB · Shared/Activ./PLE cache ~3.4 GiB · DFlash2 draft 0.8 GiB · Experts store 5.68 GiB (26% Q4 / 30–32% Q3) · KV `nvfp4` 0.4 GiB (`371 MiB` floor, up to 159,729 tok resident) · ~2.7 GiB margin (live 11.79 GiB, swap 6.6 MB, `+0.00 MB` delta). PLE (10.7 GiB) + prefix cache (21.4 GiB) on NVMe | 64–128 GB+ |
| **Server `--max-context`** | `524288` (512K) | `131072` (128K, KV `nvfp4`) | `262144–524288` |
| **`flow` `context_window`** | `524288` | `32768–65536` | `262144–524288` |
| **`flow` `max_prompt_tokens`** | **`80000`** (v2.8.0 freeze; raised `48000 -> 65000 -> 80000`) | **`16000–24000`** | `96000–131072` |
| **Warm ceiling / compaction (ops rule 50% / 70%)** | `40K` / `56K` (at `80000`) | `8K–12K` / `11.2K–16.8K` | `48K–65.5K` / `67K–91.7K` |
| **`max_context_tokens` (profile cap)** | `4000` (`local-fast`, `local-native`; `3500` cloud CLIs) | `2400` (recommended) | `4000+` |
| **`max_tokens` (completion)** | `16384` | `8192` (thinking full) or `1024` (fast profile for `flow`) | `16384` |
| **`reasoning_effort` / `step_thinking`** | Provider: `"low"`; `local-fast`: `step_thinking = "low"` (tool-call reliability); `local-native`: `step_thinking = "off"` | Thinking profiles: `"low"` (`budget 8192` or `1024`); isolated non-thinking profile: `"none"` (`T=0.7, top_p=0.80, top_k=20, min_p=0.0, pp=1.5, rep=1.0`) | `"low"` |
| **`cache_prompt`** | `true` (`--prompt-cache 12`) | `true` (`--persistent-cache`, 683 restore pts / 21.4 GiB) | `true` |
| **Concurrency** | `flowstate --slots 1` (serial for Strata/Metal) | `--max-concurrent-requests 1` | Hardware-dependent |

> **Why keep `512K` on `aristotele` with `max_prompt_tokens = 80000`?** `pi` / `pi-fast` still gets the full 512K context window, while `flow` caps prompt latency and warm resets below the point where M1 Max cold prefill (~170–190 tok/s) becomes painful. Raising `max_prompt_tokens` from `65000` to `80000` on 2026-12-31 eliminated premature cold resets (such as `T4` hitting `37.1k`).

---

## 3. Verified Benchmark Findings & Strata/MTP Regressions

### 3.1 `512K` vs `128K` Controlled Prefill Test (`aristotele`, Engine `0.1.99`)
Cold prefill on ~19.8K tokens (`qwen4-35b-a3b-ultra`):

| Configuration | Prompt tokens | TTFT | Prefill tok/s | Free VRAM | Cache checkpoints |
|---|---:|---:|---:|---:|---:|
| Baseline (`512K`, `auto`, `CPU_SHARE=0`, `pc=6`) | `19,839` | `116.20 s` | `170.7` | `21,224 MiB` | `6` |
| Tuned (`128K`, `auto:16384`, `pc=12`) | `19,841` | `115.86 s` | `171.2` | `25,553 MiB` (`+4.33 GiB`) | `12` |

- **Finding 1 correction:** The earlier `70.57 s` TTFT anomaly observed in round 1 (`0.2.47 @131072`) was **not** caused by `max_model_len = 131072`. On M1 Max, the Metal prefill kernel (`mac-kern`) uses fixed `2048`-row chunks, so neither `128K` vs `512K` nor `--prefill auto:16384` / `auto:32768` changes prefill throughput (`~170–190 tok/s` ceiling).
- **Decision:** Keep `--max-context 524288` with `--prefill auto:16384` and `--prompt-cache 12`. Skip `--prefill auto:32768` on M1 Max.

### 3.2 Prompt Cache Impact (Test A — Feliz Cap.1 Sc.1, single-shot)
| Config | TTFT | Decode tok/s | Wall | Out (think) | Prompt cache | Beats |
|---|---:|---:|---:|---:|---:|---:|
| 29/12 baseline · `0.2.x @512K` | `13.23 s` | `30.47` | `150.79 s` | `4193 (1711)` | `0` | `9/9` |
| Round 1 · `0.2.47 @131072` | `70.57 s` (unexplained) | `29.17` | `158.29 s` | `2560 (152)` | `0` | `8/9` |
| Round 2 · `0.2.46 @512K`, `max_prompt=48000` | `13.62 s` | `31.23` | `162.11 s` | `4639 (2064)` | `0` | `8/9` |
| Round 3 · `0.2.46 @512K`, `max_prompt=65000` | **`0.31 s`** | `30.24` | **`110.83 s`** | `3343 (159)` | **`2255/2259 (99.8%)`** | `8/9` |

Prompt cache hit rate is the dominant driver of TTFT (`13.62 s -> 0.31 s`), while decode speed is flat at `~30–31 tok/s` across all runs.

### 3.3 Autonomous `flow` Job Series (`runs.db`, `aristotele`)
| Job / Round | Repo · Shape | `ttft` | `llm` | In (cache, new) | Out (think) |
|---|---|---:|---:|---:|---:|
| `#212` · `@131072 / 48000` | `sunflower` · 2 step | `394 s` | `588 s` | `277.0k (82.8%)` | `9.0k (2.8k)` |
| `#214` · `@131072 / 48000` | `pi-flow` · 2 step | `667 s` | `576 s` | `745.5k (93.6%)` | `10.4k (634)` |
| `#215` · `@512K / 48000` | `ph` · 3 step | `1024 s` | `878 s` | `827.6k (87.4%)` | `8.5k (17)` |
| `#218` · `@512K / 48000` | `harriet` · 1 step (21 turn) | `282 s` | `284 s` | `291.8k (91.1%)` | `4.9k (1.0k)` |
| `#219` · `@512K / 48000` | `sunflower` · 2 step | `259 s` | `362 s` | `170.4k (74.7%)` | `3.8k (636)` |
| `#220` · `@512K / 65000` | `ph` · 2 step | `733 s` | `426 s` | `354.7k (83.4%)` | `4.1k (8)` |
| `#221` · `@512K / 65000` | `harriet` · 1 step (40 turn, guardrail) | `579 s` | `393 s` | `1049.5k (96.0%)` | `5.6k (209)` |
| `#222` · `@512K / 65000` | `sunflower` · 1 step | `106 s` | `165 s` | `47.1k (61.8%)` | `2.3k (449)` |
| `#226` · `v2.7.1 / 65000` | `ph` · 2 step (17 turn) | `612 s` | `546 s` | `579.9k (89.6%, new 60.1k)` | `7.2k (967)` |
| `#227` · `v2.7.1 / 65000` | `harriet` · 2 step (7 turn) | `337 s` | `333 s` | `137.9k (80.3%, new 27.2k)` | `6.4k (1.1k)` |
| `#228` · `v2.7.1 / 65000` | `sunflower` · 3 step (11 turn) | `183 s` | `326 s` | `156.7k (80.5%, new 30.5k)` | `4.9k (1.5k)` |

Key takeaway: tool loops dominate cost more than token volume (`#221` had `1049.5k` tokens with `96%` cache and lower TTFT than `#215` with `827.6k`). Fewer turns and higher batching beat micro-optimizing decode.

### 3.4 Mac mini M4 (`parmenide`) Splash `1.8.1` & Backup Ollama Benchmarks
| Metric | `UD-Q4_K_M` (Active) | `UD-Q3_K_XL` (Cached) | `gemma4:12b-mlx` (Ollama) | `qwen3.5:9b-mlx` (Ollama) |
|---|---:|---:|---:|---:|
| Experts / weights in RAM | `26%` (`2,717/10,240`) | `30–32%` (`3,077/10,240`) | `100%` (`7.7 GB`) | `100%` (`9.0 GB`) |
| Prefill (tok/s) | `181` | `177–187` | `127` (at 16.7K) | `224` (at 16.7K) |
| Decode (tok/s) | `13.7` (`6.8` e2e) | **`20.3–22.1`** (peak `45.0`) | `21–22` (`11.9` at 16.7K) | `12.3` (at 16.7K) |
| DFlash2 / draft accept | `79.6%` (`2.3–4.2` tok/cycle) | `82.9–85.9%` | `54–68%` | n/a |
| 1,000 tok code | `154.7 s` | **`53.7 s` (2.9× faster)** | `~48 s` | `~75 s` |
| Hidden Python suite | **4/4 PASS** | **4/4 PASS** | — | — |
| Swap delta under load | `+0.00 MB` | `+0.00 MB` | `+0.00 MB` | `+577 MB` (at 16.7K) |

For multi-turn agentic loops on `parmenide`, `UD-Q3_K_XL` delivers **2.9× faster** code generation at the same 4/4 quality score (`sudo ~/.splash/switch-splash-quant.sh UD-Q3_K_XL`).

### 3.5 Strata & MTP Regression Notes (`aristotele`)
| Issue / Version | Symptom | Status & Action |
|---|---|---|
| **`#12423`** (`q4_lite 0.1.98`) | 8/8 crashes: `mtp: no window rows bound` at ~8.8K tokens | **Mitigated:** keep `--mtp` ON with **`--suffix-draft 0 --lookup-max-t 0`** (~40.5 tok/s, 91.7% MTP acceptance, 0 crashes). Pending upstream PR **`#12415`** in Strata **`v0.2.48+`**. |
| **`#12336`** (`0.1.98`) | `zeroing prefix K/V for side request failed` -> HTTP 503 (`#210`) | **Fixed in `v0.2.47` / engine `0.1.99`:** 4.9K -> immediate side request returns HTTP 200 in `0.7 s`. `--conversation-cache-mib 0` is no longer needed. |
| **`#12317` / `#12337`** | Deadlock fallback A15 `--spec 1` | **Fixed in `v0.2.47`**. |
| **`#11931`** | Extra braces in SSE tool calls | **Fixed in `v0.2.47`**. |

When **Strata `v0.2.48+`** ships with PR `#12415` merged:
1. Verify `#12415` in the release notes (`curl -sS https://api.github.com/repos/Niko1221/Strata/releases/latest | grep -E '"tag_name"|12415|12423|mtp'`).
2. Update `Strata.app` and Metal engines (`strata.py update --yes --no-control --wait 5`).
3. Remove **only** `--suffix-draft 0 --lookup-max-t 0` from `~/.local/share/strata/install/strata-qwen4-35b-a3b-ultra.json` (keep `--max-context 524288`, `--prefill auto:16384`, and `--prompt-cache 12`).
4. Restart the daemon (`~/use-qwen4.sh`).

---

## 4. Copy-Paste TOML Config Presets

### 4.1 M1 Max 64 GB (`aristotele` / Strata `v0.2.47+`, `flow v2.8.0`)
```toml
[providers.aristotele]
type = "openai-compat"
base_url = "http://192.168.1.153:8080/v1"
model = "qwen4-35b-a3b-ultra"
context_window = 524288
max_prompt_tokens = 80000
temperature = 0.6
top_p = 0.9
max_tokens = 16384
reasoning_effort = "low"
cache_prompt = true
timeout_sec = 600

[profiles.local-fast]
runner = "native:aristotele"
max_skills_per_step = 3
max_steps = 20
max_context_tokens = 4000
step_thinking = "low"      # kept "low" for Qwen4 tool-calling reliability
step_session = "auto"      # resolves to "warm" (512K >= 128K && cache_prompt = true)

[profiles.local-native]
runner = "native:aristotele"
max_skills_per_step = 3
max_steps = 20
max_context_tokens = 4000
step_thinking = "off"      # opt-in via --step-profile local-native for targeted tests
step_session = "auto"
```

> Leave `max_files_per_step` and `max_chars_per_file` omitted so `ContextBudget::for_window()` scales them automatically from `context_window`.

### 4.2 Mac mini M4 16 GB (`parmenide` / Splash `1.8.1`, `flow v2.8.0`)
```toml
[providers.parmenide]
type = "openai-compat"
base_url = "http://192.168.1.106:8002/v1"
model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"
context_window = 65536
max_prompt_tokens = 24000
temperature = 0.7
top_p = 0.8
max_tokens = 1024          # pair with Splash fast profile (--thinking-token-budget 1024)
reasoning_effort = "low"
cache_prompt = true
timeout_sec = 600

[profiles.m4-fast]
runner = "native:parmenide"
max_skills_per_step = 3
max_steps = 10
max_context_tokens = 2400
step_thinking = "minimal"
step_session = "fresh"     # strict anti-context-rot isolation on 16 GB RAM
```

> If using `parmenide` in **non-thinking** mode (`sudo ~/.splash/set-splash-mode.sh nonthinking`), set `reasoning_effort = "none"` and keep Splash's explicit `--sampling-default` flags (`T=0.7`, `top_p=0.80`, `top_k=20`, `min_p=0.0`, `pp=1.5`, `rep=1.0`).

---

## 5. Troubleshooting & Operational Recommendations

- **Serialize jobs on Apple Silicon:** always run `flowstate` with `--slots 1` on Strata/Metal (`--max-concurrent-requests 1` on Splash). Concurrent calls stall Metal prefill and trigger prefix-cache eviction.
- **Keep `flow` on `v2.8.0` for `CONTEXT.md` drift:** do not lower `.flow.toml` below `150 / 3500 / 600`. Use `max_context_tokens` in `~/.config/flow/config.toml` for tight-RAM hosts instead of breaking shared repo checks.
- **Watch the `new` (uncached) token column in `runs.db`:** high `new` tokens on consecutive turns indicate a prefix-cache break (e.g. compaction trigger or unintended system-prompt mutation).
- **Guardrail aborts save turns:** when `repeat-failing-verify` aborts a step after 3 identical failing runs, inspect whether the test is exposing a real defect in the target repo (as happened with `harriet`'s `evaluate_rules` bug in `#223`) rather than retrying blindly.
- **Avoid running Splash + Ollama together on 16 GB:** always switch via `~/use-splash.sh` / `~/use-ollama.sh` so mutual exclusion prevents swap thrashing.
- **Optional open tuning items (deferred, measure first):**
  - Raising compaction threshold from `70%` to `80–85%` after reviewing `new` token metrics across more jobs.
  - Increasing Strata `--prompt-cache 12 -> 24` (`~+1.4 GiB` out of `21.2 GiB` free on 512K).
  - Do **not** add `--prefill auto:32768` on M1 Max (fixed `2048`-row Metal kernel).

---

## Source References

- **PicoT notes & reports:**
  - `a73c4a38-7da7-4afd-8fae-4d283e4f1601` — *Raccomandazione flow: max_prompt_tokens per hardware (M1 Max 64GB vs M4 16GB)*
  - `45d66f72-3721-4307-895e-4c1893dd6545` — *FLOW FREEZE — versione congelata v2.8.0 (31 dic 2026)*
  - `23f9292b-28d4-4e42-a24f-308a0008fed0` — *pi-flow v2.8.0 — Budget di contesto adattivo, fascia warning +20% e rollout 19 repo*
  - `c5987a63-5f96-48b5-ba6b-189c624c8fc6` — *Confronto performance Strata 0.2.46 @512K vs 0.2.47 @131072 (Feliz + job flow #215/#218/#219)*
  - `c561e369-f930-4cac-a732-6fa3e93eacef` — *aristotele: Strata v0.2.46 + fix MTP Qwen4 (--suffix-draft 0 --lookup-max-t 0)*
  - `7a26bb76-58ad-45f3-8ed1-838f0308155a` — *Analisi Crash flow-mac-studio-suite & Strata v0.2.46 (MTP 0.1.98)*
  - `eff8bfc1-8dd8-4b65-99f0-d246b8ef2ecf` — *pi-flow ADR 024 — Hardware-Adaptive Execution & Warm Step Sessions*
  - `408f05f6-b9bc-4438-bf77-efaa8e40a087` — *Report Tecnico Finale — Mac mini M4 (parmenide) con Qwen4-35B-A3B & Splash 1.8.1*
- **Repository docs:** [docs/adr/024-hardware-adaptive-execution-and-warm-step-sessions.md](adr/024-hardware-adaptive-execution-and-warm-step-sessions.md), [docs/manual.md](manual.md)
