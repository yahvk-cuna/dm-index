# dm-index

English | [简体中文](README.zh-CN.md)

Token-efficient DreamMaker (`.dme` / `.dm`) codebase indexer and symbol slicer backed by [`SpacemanDMM`'s `dreammaker`](https://github.com/SpaceManiac/SpacemanDMM) full preprocessor/object-tree parser and SQLite FTS5.

## Why dm-index?

Navigating large BYOND / SS13 codebases with plain text search (`grep` + `read_file`) is slow, error-prone, and expensive for AI coding agents:

- **Massive token waste & multi-turn overhead** — answering a single question about a type or proc often takes dozens of search-and-read turns, pulling entire `.dm` files, comments, and boilerplate into the context window. `dm-index` collapses that loop into a single targeted query that returns only what matters, saving substantial tokens and latency.
- **Silent missed overrides** — downstream `.dme` load-order overrides (such as `modular_*`), inherited vars, and `..()` parent chains are easy to overlook with text search. `dm-index` resolves the actual object tree so agents see the true effective behavior every time.
- **Macro & signal blind spots** — layered `#define` macros, compile-time constants, and `COMSIG_*` signals require chasing definitions across unrelated files. `dm-index` evaluates constants and attaches referenced macro definitions directly to code slices.
- **Context blowups** — broad searches routinely dump thousands of lines into an agent's context. `dm-index` outputs compact text under a built-in token budget with actionable narrowing hints whenever results are truncated.

## Features

- **Real DreamMaker parsing** — full `#include` / `#define` / `#ifdef` preprocessing, `ObjectTree` constant evaluation, and `.dme` load-order / `modular_*` override tracking via `dreammaker`.
- **Precision proc slicing (`--code --with-parents`)** — extracts a proc body together with its `..()` parent chain and referenced `[macros]` footer, with comment stripping, configurable `--fold-macro` folding (e.g. i18n wrappers), and multi-line macro handling.
- **Cross-cutting symbol queries** — fast SQLite + FTS5 lookups for fuzzy search (`find`), file outlines (`file`), subtype trees (`children`), effective types (`type`), batch macro lookup (`macro`), references (`refs` for signals, macros, types, procs, and member vars), and read-only `sql`.
- **Agent-friendly output & auto-refreshing cache** — compact plain-text output by default (plus `--json`), `--max-tokens` budget guard (default `2000` for text, unlimited for `--json` unless explicitly set), and automatic index rebuilds on git `HEAD` (or `.dme` mtime) changes.

## Install

Paste this prompt into your coding agent to install both the CLI and skill automatically:

> Read https://raw.githubusercontent.com/yahvk-cuna/dm-index/master/INSTALL.md and follow it to install `dm-index` and its skill for this environment.

Prefer to set things up yourself? Follow [Manual Install](#manual-install) below.

## Manual Install

`dm-index` consists of two parts:

- **`dm-index` CLI (required)** — the binary must be installed and available on `PATH` for any indexing or querying to work.
- **Agent Plugin / Skill (optional)** — teaches your AI coding agent when and how to invoke `dm-index`.

### 1. Install the CLI

Download a prebuilt binary from [GitHub Releases](https://github.com/yahvk-cuna/dm-index/releases/latest) (Linux x86_64/arm64, macOS Apple Silicon, Windows x86_64), or install via Nix / Cargo:

- **Nix**: Add `github:yahvk-cuna/dm-index` (`packages.<system>.default`) to your project's Nix `devShell` or your NixOS / nix-darwin / Home Manager configuration.
- **Cargo**:

```bash
cargo install --git https://github.com/yahvk-cuna/dm-index
```

### 2. Install the Agent Plugin / Skill

This repository ships a shared plugin under [`plugins/dm-index/`](plugins/dm-index/) with a single [`SKILL.md`](plugins/dm-index/skills/dm-index/SKILL.md) for Antigravity, Claude Code, OpenAI Codex, and other skill-compatible harnesses.

<details>
<summary><strong>Google Antigravity</strong></summary>

```bash
agy plugin install https://github.com/yahvk-cuna/dm-index
```

</details>

<details>
<summary><strong>Claude Code</strong></summary>

```bash
/plugin marketplace add yahvk-cuna/dm-index
/plugin install dm-index@dm-index
```

</details>

<details>
<summary><strong>OpenAI Codex</strong></summary>

```bash
codex plugin marketplace add yahvk-cuna/dm-index
codex plugin add dm-index@dm-index
```

</details>

<details>
<summary><strong>DeepSeek Harness / <code>~/.agents/skills/</code></strong></summary>

```bash
npx skills add yahvk-cuna/dm-index --skill dm-index
```

</details>

### 3. Configure & Integrate

- **Shared index cache (zero-config default)**: By default, `dm-index` indexes the current directory (`.`) and stores the SQLite database at `<cache_dir>/dm-index/<repo>-<hash>.sqlite`, so multiple workspaces or worktrees of the same repository share one cache without polluting the working tree. Set `DM_INDEX_ROOT` or `DM_INDEX_DB` in your shell/project environment if you want to pin custom paths.
  - **Linux**: `$XDG_CACHE_HOME/dm-index` or `$HOME/.cache/dm-index`
  - **macOS**: `$HOME/Library/Caches/dm-index`
  - **Windows**: `%LOCALAPPDATA%\dm-index`
- **Sandboxed agent terminals**: If your coding agent runs commands inside a sandbox (e.g., Antigravity), add `<cache_dir>/dm-index` to the sandbox's allowed read/write paths so index builds and auto-refreshes work without escaping the sandbox — or point `DM_INDEX_DB` to a sandbox-writable path.
- **Repository conventions (`AGENTS.md`)**: If your codebase has repetitive wrapper macros (such as i18n macros like `LANG(...)`) or multiple `.dme` files, document the recommended `--fold-macro` or `--dme` convention in your project's agent instructions so agents use it consistently.

## Usage

Run `dm-index` from inside a DM repository (or pass `--root /path/to/repo`). Query commands automatically build or refresh the SQLite index whenever it is missing or stale.

### Explore & Inspect

```bash
# Fuzzy-search types, procs, and macros
dm-index find cryo_cell

# Show a compact symbol outline for a single .dm file
dm-index file code/modules/reagents/chemistry/reagents/medicine_reagents.dm

# List subtype hierarchy under a type path
dm-index children /datum/reagent/medicine --depth 2

# Inspect a type (inheritance chain, merged vars, override files, procs)
dm-index type lidocaine
dm-index type /datum/reagent/medicine/lidocaine --inherited
```

### Slice Procs & Macros

```bash
# Slice a proc body + ..() parent chain + referenced [macros] footer
# --owner: leading '/' = exact type, trailing '/*' = subtree, otherwise substring
dm-index --fold-macro LANG proc acid_act --owner human --code --with-parents

# Keep comments in the slice while still folding configured macros (or pass --raw for neither)
dm-index proc /datum/reagent/on_mob_add --code --keep-comments

# Batch-lookup #define macros
dm-index macro BLOOD_VOLUME_NORMAL REM
```

### Trace References & Query SQL

```bash
# Find references to signals, macros, type paths, proc calls, or member vars
dm-index refs COMSIG_MOB_REAGENT_TICK
dm-index refs overdose_threshold --kind var

# Read-only SQL escape hatch (auto-refreshes index, respects --max-tokens and --json)
dm-index sql --schema
dm-index sql "SELECT type_path, const_value FROM type_vars WHERE name = 'ph' LIMIT 20"
```

### Index & Cache Management

```bash
# Build or refresh the index explicitly, or inspect its metadata
dm-index index
dm-index status

# Inspect or clean cached SQLite indexes in the default cache directory
dm-index cache ls
dm-index cache prune --dry-run
dm-index cache prune --older-than 30
dm-index cache clear
```

## License

Licensed under [GPL-3.0-or-later](LICENSE).
