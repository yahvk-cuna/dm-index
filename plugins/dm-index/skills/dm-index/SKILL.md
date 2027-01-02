---
name: dm-index
description: >-
  Query and slice DreamMaker (.dme/.dm) code via `dm-index`. MANDATORY: Read
  FIRST before `rg`, `fd`, or `read_file` in any BYOND / SS13 / DreamMaker
  repo, for gameplay questions (reagents, items, mobs, recipes) or for
  inspecting types, vars, procs, overrides, macros, globals, or references.
  Fall back to `rg` only for literal strings, comments, or non-DM files.
---

# DreamMaker Source Indexing & Slicing (`dm-index`)

Use `dm-index` instead of `rg` + `read_file` loops in BYOND / SS13 DreamMaker (`.dme` / `.dm`) repos. If the workspace defines a wrapper command (e.g. in `AGENTS.md`), use it; otherwise invoke `dm-index` directly. Indexes auto-build and auto-refresh on git `HEAD` changes (run `dm-index index --force` after uncommitted `.dm` edits).

Global flags (anywhere in command):
- `--root <DIR>` (default `.`)
- `--max-tokens <N>` (default `2000` for text, `0` = unlimited for `--json` unless explicitly passed)
- `--fold-macro <NAME>` (repeatable, e.g. `LANG`)
- `--json`: compact JSON output. Use only when piping output into a script; do not use it when reading results yourself (plain text is more token-efficient). Run `dm-index schema <cmd>` (compact TS-style; add `--json` for Draft 2020-12 JSON Schema) before writing parsing scripts.

Run `dm-index --help` or `dm-index <cmd> --help` when you need:
- non-default `.dme` / index path or strict no-rebuild (`--dme`, `--db`, `--no-auto-index`)
- normalized proc fingerprinting (`proc --hash`) or unfolded source slices (`--raw`, `--no-fold`)

## Token-Saving Rules (Follow Strictly)

1. **Never pass `--inherited` on the first `type` call**: Run `dm-index type <path>` first to inspect own vars and overridden procs. Only follow up with `type <path> --inherited --no-procs` when you specifically need parent default values.
2. **Batch short procs in one call**: Pass multiple targets to one command (`dm-index proc /a/foo /b/bar /c/baz --code`) instead of splitting 3–5 small procs into separate shell calls. Only run separate parallel commands when distinct large queries might hit output truncation.
3. **Use exact `--owner` with `--code`**: Never pair a broad substring `--owner` with `--code`. Use exact `/type/path` when slicing, and `/type/*` without `--code` to survey overrides.

## Core Commands

- `find <query> [--kind type|proc|macro|var] [--file <SUBSTR>] [--limit N]` — Fuzzy/FTS5 search across types, procs, macros, and top-level global vars (default `--limit 30`).
- `type <targets...> [--inherited] [--var <NAMES>] [--no-vars] [--no-procs]` — Type inheritance, own merged vars, and overridden procs. Accepts one or more full paths, subtree wildcards (`/datum/reagent/medicine/*`), or short names. `--var` keeps only the specified var names (exact match; comma-separated or repeatable).
- `proc <targets...> [--owner <FILTER>] [--file <SUBSTR>] [--code] [--with-parents] [--macros smart|all|none] [--keep-comments]` — Proc overrides and source slicing. Accepts bare names or qualified paths (`/type/proc/name` or `/type/name`); multiple targets per call. `--code` strips comments, folds `--fold-macro`, and appends deduplicated `[macros]` (smart-filtered) and `[vars]` footers. `--with-parents` implies `--code` and expands `..()`. `--owner` supports `/exact`, `/subtree/*`, or substring.
- `get <symbols...>` — Unified exact lookup for `IDENT.member`, `/type.member`, bare macros, global vars, `/type`, or `/type/proc/name`.
- `macro <names...> [--depth N]` — Batch `#define` lookup (supports `*` wildcards like `TRAIT_*`) with static scalar `eval_value` (in `--json`; `(= ...)` in text when non-trivial) and nested `[macros]` / `[vars]` expansion (default `--depth 4`).
- `refs <symbol> [--kind type|proc|macro|var] [--file <SUBSTR>] [--snippet]` — Find references to a type, proc, macro/signal (`COMSIG_*`), or member var (`--snippet` / `--code` appends the call-site line or multi-line call expression). Exact matches use full paths for types (`/type/path`) and bare names for `proc`/`var`; qualified member paths (`/type/var`, `/type.var`, `/type/proc/name`, `/type/var/name`, `/proc/name`, `/var/name`) automatically resolve to bare-name references ranked by relevance (`hierarchy` / `co-ref` / `other`) plus subtype `var` overrides. Narrow with `--kind` / `--file`.
- `children <type_path> [--depth N]` — List subtypes in DFS order.
- `file <path>` — Single-file outline of macros, types, and procs with line ranges.
- `status` / `index [--force]` / `cache <ls|prune|clear>` / `sql [query] [--schema]` / `schema [command]` — Index diagnostics, cache cleanup, read-only SQL queries, and `--json` output schemas (compact TS-style by default; `--json` for Draft 2020-12 JSON Schema; run `<cmd> --help` for details).

## Recommended Query Patterns

### Pattern 1: Inspect a type, then batch-slice its actual procs
```bash
# Step 1: get own vars, overridden procs, subtypes, and references (no --inherited!)
dm-index type /datum/reagent/medicine/sal_acid
dm-index refs /datum/reagent/medicine/sal_acid

# Step 2: batch-slice only the procs confirmed above (with ..() parent chain)
dm-index proc on_mob_life overdose_process --owner /datum/reagent/medicine/sal_acid --code --with-parents

# Optional: only if parent defaults are needed
dm-index type /datum/reagent/medicine/sal_acid --inherited --no-procs
```

### Pattern 2: Batch-slice cross-type procs and resolve unknown symbols
```bash
# Batch multiple short procs from different owners in one call
dm-index proc /datum/reagent/on_mob_add /datum/reagent/compute_metabolization --code

# Survey overrides across a subtree (no --code)
dm-index proc on_mob_life --owner /datum/reagent/medicine/*

# Extract specific inherited/overridden vars across a whole subtree
dm-index type '/datum/reagent/medicine/*' --inherited --no-procs --var metabolization_rate,overdose_threshold

# Resolve unfamiliar globals, macros, or signals in batch
dm-index get SSmobs.wait REM
dm-index refs COMSIG_MOB_REAGENT_TICK
```
