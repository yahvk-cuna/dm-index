---
name: dm-index
description: >-
  Query and slice DreamMaker (.dme/.dm) source code via the `dm-index` CLI.
  MANDATORY: Read FIRST before running `rg`, `fd`, or `read_file` whenever
  working in a BYOND / SS13 / DreamMaker repo—including answering gameplay or
  mechanics questions (reagents, items, mobs, effects, abilities, recipes) or
  inspecting DM types, inheritance chains, merged vars, `modular_*` overrides,
  proc implementations, macros, global vars (including dotted `GLOBAL.member`
  lookups), signal/symbol references, file outlines, or subtype trees. Only fall
  back to `rg` for literal strings, comments, or non-DM files.
---

# DreamMaker Source Indexing & Slicing (`dm-index`)

Use `dm-index` instead of multi-round `rg` + `read_file` loops when exploring BYOND / SS13 DreamMaker (`.dme` / `.dm`) codebases.

- **Project wrappers first**: If the current workspace defines a wrapper command (for example in `package.json` or `AGENTS.md`), follow the workspace convention; otherwise invoke `dm-index` directly.
- **Shared cache & auto-refresh**: By default, `dm-index` indexes `--root .` (or `DM_INDEX_ROOT`) and stores the SQLite cache at `<cache_dir>/dm-index/<repo>-<hash>.sqlite` (`$XDG_CACHE_HOME` or `$HOME/.cache` on Linux, `$HOME/Library/Caches` on macOS, `%LOCALAPPDATA%` on Windows). Multiple paths pointing to the same canonical repository share one cache. Any query command automatically builds or refreshes the index when the git `HEAD` commit (or `.dme` mtime in non-git repos) changes.
- **Uncommitted edits**: Auto-refresh tracks git `HEAD`, not dirty working-tree edits. After editing `.dm` files locally, run `dm-index index --force` if you need subsequent queries to reflect uncommitted changes.
- **Parallel over chained**: When issuing multiple large queries, launch independent commands in parallel rather than chaining them with `&&` (combined stdout is more likely to trigger tool output truncation).

---

## 1. Global Options

All subcommands accept these global flags (before or after the subcommand):

| Option | Env Var | Description | Default |
| :--- | :--- | :--- | :--- |
| `--root <DIR>` | `DM_INDEX_ROOT` | DM codebase root directory | `.` |
| `--dme <FILE>` | — | Explicit `.dme` environment file (auto-detects `SpacemanDMM.toml` or `*.dme` under `--root`) | auto |
| `--db <FILE>` | `DM_INDEX_DB` | Explicit SQLite index file path | `<cache_dir>/dm-index/<repo>-<hash>.sqlite` |
| `--max-tokens <N>` | — | Approximate output token budget (`0` = unlimited). Truncated output prints `shown/total` and narrowing hints | `2000` |
| `--json` | — | Emit compact JSON (use only for script pipelines; default plain text is more token-efficient to read directly) | off |
| `--no-auto-index` | — | Fail instead of automatically building or refreshing a stale index | off |
| `--fold-macro <NAME>` | — | Fold calls to `<NAME>(...)` in `--code` slices (repeatable; useful for noisy i18n macros such as `--fold-macro LANG`) | none |

---

## 2. Subcommands

### `type <targets...>` — Type metadata, inheritance, merged vars, and overrides
Accepts one or more full type paths (`/datum/reagent/medicine/sal_acid`) or short names (`sal_acid`; ambiguous short names list all candidate paths). Output separates `vars:` and `procs:`; members in the type's primary definition file (`def:`) use `[:line]` shorthand, while overrides and inherited members show their relative path.

- `--inherited`: Include inherited vars and procs (skips `/datum` root boilerplate by default).
- `--include-root`: With `--inherited`, also include `/datum` root members.
- `--no-vars` / `--no-procs`: Omit the `vars:` or `procs:` section.

### `proc <targets...>` — Proc definitions, override chains, and source slicing
Accepts bare proc names (`on_mob_life`) or qualified paths (`/datum/reagent/proc/on_mob_add` or `/datum/reagent/on_mob_add`), and supports multiple targets in one call. Prints newest overrides first. When an exact type path does not override the proc itself, prints `inherited: <requested> -> <parent> [file:start-end]`.

- `--owner <FILTER>`: Filter by owner type:
  - Leading `/` (exact): `--owner /datum/reagent` matches only `/datum/reagent`.
  - Leading `/` + trailing `/*` (subtree): `--owner /datum/reagent/*` matches the type and all descendants.
  - Otherwise (substring): `--owner lidocaine` matches case-insensitively.
- `--file <SUBSTR>`: Filter by relative file path substring (e.g. `--file modular_`).
- `--code`: Slice the proc body (strips comments by default, applies `--fold-macro`, expands multi-line macro calls to their closing `)`, and appends deduplicated `[macros]` and `[vars]` footers at the end; `[vars]` resolves non-empty default values for referenced top-level global fields like `SSmobs.wait` across both the proc body and expanded macros, showing `(default, expr: ...)`).
- `--hash`: Compute a normalized XXH3-64 fingerprint (`xxh3:<16-hex-chars>`) for each matched proc body (ignores comments, whitespace, and folded `--fold-macro` arguments; works with or without `--code`).
- `--with-parents`: Implies `--code` and recursively expands `..()` parent/prior-override implementations.
- `--macros <smart|all|none>`: Control the `[macros]` section in `--code` output (default `smart`: omits pure string tags and bitmasks, keeps signatures only for long functional macros, exempts same-file local macros, and expands nested macros; `all` includes full bodies; `none` omits `[macros]`).
- `--keep-comments`: Keep source comments while still applying `--fold-macro`.
- `--no-fold` / `--raw`: Disable `--fold-macro` folding (`--raw` = `--keep-comments --no-fold`).

### `macro <names...>` — Batch `#define` lookup with nested expansion
Look up one or more macros in one call, returning definitions, parameter lists, and file/line locations in load order. Nested macro dependencies are expanded by default under a `[macros]` footer (all referenced deps, no `[file:line]`), and non-empty default values for dotted global fields (e.g. `SSmobs.wait`) referenced in macro bodies are listed under `[vars]` (filtered of `null`/`list()`/`""`, keeping `expr` with a `default` hint).

- `--depth <N>`: Maximum nesting depth for expanding referenced macros (default `4`; `0` disables expansion).

### `get <symbols...>` — Unified exact symbol and dotted-expression lookup
Use when you see an unfamiliar symbol in code and do not want to guess its kind. Accepts one or more targets:
- `IDENT.member` or `/type/path.member`: Resolves the effective member var along the inheritance chain (including empty defaults such as `null` or `list()`, with `default` and `expr`), or falls back to the proc/verb on that type.
- Bare macro name: Delegates to `macro` (with nested `[macros]` and `[vars]`).
- Bare top-level global `var` name (e.g. `SSmobs`): Prints its normalized declared type (or default value) and definition location.
- `/type/path` or `/type/path/proc/name`: Delegates to `type` (compact summary) or `proc --code --with-parents`.

### `refs <symbol>` — Symbol reference lookup
Find references to a type path, proc call, macro/signal (`COMSIG_*`), or member `var` read/write inside procs (for `var`, automatically filters out type declarations and local variables).
- `--kind <type|proc|macro|var>`: Restrict reference kind.
- `--file <SUBSTR>`: Filter by relative file path substring.

### `find <query>` — Fuzzy / FTS5 symbol search
Search across types, procs, macros, and top-level global vars (`type_path = ''`, displaying normalized declared type when known).
- `--kind <type|proc|macro|var>`: Restrict symbol kind.
- `--file <SUBSTR>`: Filter by relative file path substring.
- `--limit <N>`: Maximum candidate rows to consider (default `30`).

### `file <path>` — Single-file symbol outline
List all macros, types, and procs/verbs with line ranges in a `.dm` file (accepts a path relative to `--root` or a unique path suffix).

### `children <type_path>` — Subtype hierarchy
List descendants of a type path in DFS order.
- `--depth <N>`: Limit expansion depth.

### `status` / `index` / `cache` — Index inspection and cache management
- `status`: Show index path, size, recorded vs. current `HEAD`, `stale`/`dirty` status, and symbol counts (never triggers a rebuild).
- `index [--force]`: Build or refresh the index (`--force` rebuilds even when `HEAD` has not changed).
- `cache ls`: List all cached SQLite indexes in `<cache_dir>/dm-index/` with status (`ok`, `orphan`, `stale-schema`, `corrupt`, `temp`) and total size.
- `cache prune [--dry-run] [--older-than <DAYS>]`: Remove orphan, corrupt, stale-schema, and stale temporary cache files (and optionally indexes older than `DAYS`).
- `cache clear [--dry-run]`: Remove all cached indexes and temporary files from `<cache_dir>/dm-index/`.

### `sql [query]` — Read-only SQL escape hatch
For complex cross-table queries, aggregations, or multi-condition filtering (auto-refreshes stale indexes, strictly read-only, respects `--max-tokens` and `--json`):
- `--schema`: Print full SQLite DDL.
- Core tables:
  - `files(id, rel_path, load_order)`
  - `types(id, path, parent_path, file_id, line)`
  - `type_vars(id, type_path, name, var_type, const_value, raw_expr, file_id, line, load_order, is_decl)` (own declarations/overrides only; no inheritance merge)
  - `procs(id, owner_path, name, is_verb, params, file_id, line_start, line_end, load_order, override_index, has_parent_call)`
  - `macros(id, name, params, body, file_id, line, load_order)`
  - `refs(id, symbol, kind, from_owner, from_proc, file_id, line)` (`kind`: `type` / `proc` / `macro` / `var`)

---

## 3. High-Efficiency Query Patterns

### Pattern 1: Inspect a known type and slice its key procs (parallel calls)
```bash
# Call 1: batch-inspect related types (vars, overrides, proc list)
dm-index type /datum/reagent/medicine/sal_acid /datum/chemical_reaction/medicine/sal_acid

# Call 2: slice core procs with ..() parent chain and referenced macros
dm-index proc on_mob_life overdose_process --owner /datum/reagent/medicine/sal_acid --code --with-parents
```
If you also need inherited defaults from parent types, follow up with `--inherited --no-procs`:
```bash
dm-index type /datum/reagent/medicine/sal_acid --inherited --no-procs
```

### Pattern 2: Exact `--owner` for `--code`, `/*` subtree for listing overrides
Never pair a broad substring `--owner` with `--code`. Use exact paths when slicing code, and `/*` without `--code` when surveying overrides:
```bash
# Exact base procs (omitting /proc/ is supported)
dm-index proc /datum/reagent/on_mob_add /datum/reagent/compute_metabolization --code

# Survey which subtypes override a proc (no --code = minimal tokens)
dm-index proc on_mob_life --owner /datum/reagent/medicine/*
```

### Pattern 3: Narrow down unfamiliar areas before slicing
```bash
dm-index find cryo_cell --kind type
dm-index children /obj/item/organ/liver --depth 2
dm-index file medicine_reagents.dm
```

### Pattern 4: Batch macros, exact `get`, and cross-system references
```bash
dm-index get SSmobs.wait REM
dm-index macro REM --depth 2
dm-index find SSmobs --kind var
dm-index refs COMSIG_MOB_REAGENT_TICK
dm-index refs overdose_threshold --kind var --file code/modules/reagents
```
