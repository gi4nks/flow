# Spec: Create comprehensive, concise English hardware & configuration documentation in `docs/hardware-and-configuration.md` consolidating all findings and M1 Max (64GB) vs Mac mini M4 (16GB) recommendations from the specified PicoT notes, and add cross-reference links in `docs/manual.md` and `README.md`.

- **Date**: 2026-12-31 16:36:27 +0000
- **Branch**: flow/create-comprehensive-flow-hardwa-20261231
- **Status**: Completed (2/2 tasks)

## Goal

Create comprehensive, concise English hardware & configuration documentation in `docs/hardware-and-configuration.md` consolidating all findings and M1 Max (64GB) vs Mac mini M4 (16GB) recommendations from the specified PicoT notes, and add cross-reference links in `docs/manual.md` and `README.md`.

## Non-Negotiable Constraints

- Docs-only change: do NOT modify `src/`, `tests/`, `PROGRESS.md`, or `~/.config/flow`.
- Keep documentation concise, well-structured, and in English (matching `docs/manual.md` style).
- Prefer surgical `edit` operations on existing files (`docs/manual.md`, `README.md`).
- Base all numbers, benchmarks, flags, and TOML presets strictly on the specified PicoT documents and current repository docs (`docs/adr/`, `docs/manual.md`).

## Tasks

- [x] **T1**: Fetch the 8 specified PicoT source documents (`a73c4a38-7da7-4afd-8fae-4d283e4f1601`, `45d66f72-3721-4307-895e-4c1893dd6545`, `23f9292b-28d4-4e42-a24f-308a0008fed0`, `c5987a63-5f96-48b5-ba6b-189c624c8fc6`, `c561e369-f930-4cac-a732-6fa3e93eacef`, `7a26bb76-58ad-45f3-8ed1-838f0308155a`, `eff8bfc1-8dd8-4b65-99f0-d246b8ef2ecf`, `408f05f6-b9bc-4438-bf77-efaa8e40a087` via `http://platone:3030/api/documents/<id>` -> `latest_id` -> `http://platone:3030/api/version/<latest_id>/preview`) and write `docs/hardware-and-configuration.md` covering: (1) flow v2.8.0 configuration architecture (providers, profiles, adaptive context budget, +20% warning band), (2) M1 Max 64GB (`aristotele`/Strata) vs Mac mini M4 16GB (`parmenide`/Splash) comparison table with exact GB memory budgets, `context_window`, `max_prompt_tokens`, `max_tokens`, `reasoning_effort`, and `cache_prompt` settings, (3) verified benchmark findings and MTP/Strata regression notes (`--suffix-draft 0 --lookup-max-t 0`, 512K vs 131K), (4) copy-paste TOML config presets for both hardware profiles, and (5) concrete troubleshooting & operational recommendations. | Files: `docs/hardware-and-configuration.md`, `docs/manual.md`, `docs/adr/024-hardware-adaptive-execution-and-warm-step-sessions.md` | Verify: `test -s docs/hardware-and-configuration.md`
- [x] **T2**: Add a cross-reference link to `docs/hardware-and-configuration.md` in `docs/manual.md` (under Section 2 Global Configuration) and in `README.md` (under `## Documentation & Release`). | Files: `docs/manual.md`, `README.md` | Verify: `grep -q 'hardware-and-configuration.md' docs/manual.md && grep -q 'hardware-and-configuration.md' README.md && test -s docs/hardware-and-configuration.md`

## Execution Log

# Progress Log

## Goal
Create comprehensive flow hardware & configuration documentation in docs/hardware-and-configuration.md consolidating all findings and M1 Max (64GB) vs Mac mini M4 (16GB) recommendations from PicoT notes: Docs-only change (do NOT modify Rust src/, tests/, PROGRESS.md, or ~/.config/flow). Keep the document concise, well-structured, and in English (or bilingual headings matching docs/manual.md). Source documents in PicoT (fetch via http://platone:3030/api/documents/<id> to get latest_id, then http://platone:3030/api/version/<latest_id>/preview): - a73c4a38-7da7-4afd-8fae-4d283e4f1601 (Raccomandazione flow: max_prompt_tokens per hardware M1 Max 64GB vs M4 16GB) - 45d66f72-3721-4307-895e-4c1893dd6545 (FLOW FREEZE v2.8.0) - 23f9292b-28d4-4e42-a24f-308a0008fed0 (pi-flow v2.8.0 adaptive context budget & warning band +20%) - c5987a63-5f96-48b5-ba6b-189c624c8fc6 (Strata 0.2.46 @512K vs 0.2.47 @131072 benchmark) - c561e369-f930-4cac-a732-6fa3e93eacef (aristotele Strata v0.2.46 + fix MTP Qwen4) - 7a26bb76-58ad-45f3-8ed1-838f0308155a (Crash analysis flow-mac-studio-suite & Strata v0.2.46) - eff8bfc1-8dd8-4b65-99f0-d246b8ef2ecf (ADR 024 Hardware-Adaptive Execution & Warm Step Sessions) - 408f05f6-b9bc-4438-bf77-efaa8e40a087 (Mac mini M4 parmenide Qwen4-35B-A3B & Splash 1.8.1) Micro-tasks: - T1: Read the PicoT documents listed above (plus docs/manual.md and docs/adr/ index to match repo style) and write docs/hardware-and-configuration.md covering: (1) flow v2.8.0 configuration architecture (providers, profiles, adaptive context budget, +20% warning band), (2) M1 Max 64GB (aristotele/Strata) vs Mac mini M4 16GB (parmenide/Splash) comparison table with exact GB memory budgets, context_window, max_prompt_tokens, max_tokens, reasoning_effort, and cache_prompt settings, (3) verified benchmark findings and MTP/Strata regression notes (--suffix-draft 0 --lookup-max-t 0, 512K vs 131K), (4) copy-paste TOML config presets for both hardware profiles, and (5) concrete troubleshooting & operational recommendations. | Files: docs/hardware-and-configuration.md | Verify: test -s docs/hardware-and-configuration.md - T2: Add a cross-reference link to docs/hardware-and-configuration.md in docs/manual.md (and README.md if there is a docs table). | Files: docs/manual.md, README.md | Verify: test -s docs/hardware-and-configuration.md

Next task: done

## T1 — Fetch the 8 specified PicoT source documents (`a73c4a38-7da7-4afd-8fae-4d283e4f1601`, `45d66f72-3721-4307-895e-4c1893dd6545`, `23f9292b-28d4-4e42-a24f-308a0008fed0`, `c5987a63-5f96-48b5-ba6b-189c624c8fc6`, `c561e369-f930-4cac-a732-6fa3e93eacef`, `7a26bb76-58ad-45f3-8ed1-838f0308155a`, `eff8bfc1-8dd8-4b65-99f0-d246b8ef2ecf`, `408f05f6-b9bc-4438-bf77-efaa8e40a087` via `http://platone:3030/api/documents/<id>` -> `latest_id` -> `http://platone:3030/api/version/<latest_id>/preview`) and write `docs/hardware-and-configuration.md` covering: (1) flow v2.8.0 configuration architecture (providers, profiles, adaptive context budget, +20% warning band), (2) M1 Max 64GB (`aristotele`/Strata) vs Mac mini M4 16GB (`parmenide`/Splash) comparison table with exact GB memory budgets, `context_window`, `max_prompt_tokens`, `max_tokens`, `reasoning_effort`, and `cache_prompt` settings, (3) verified benchmark findings and MTP/Strata regression notes (`--suffix-draft 0 --lookup-max-t 0`, 512K vs 131K), (4) copy-paste TOML config presets for both hardware profiles, and (5) concrete troubleshooting & operational recommendations. [2026-12-31 16:36:04]
- **Verify**: `test -s docs/hardware-and-configuration.md` passed (auto-verified by `flow`).

## T2 — Add a cross-reference link to `docs/hardware-and-configuration.md` in `docs/manual.md` (under Section 2 Global Configuration) and in `README.md` (under `## Documentation & Release`). [2026-12-31 16:36:14]
- **Verify**: `grep -q 'hardware-and-configuration.md' docs/manual.md && grep -q 'hardware-and-configuration.md' README.md && test -s docs/hardware-and-configuration.md` passed (auto-verified by `flow`).
