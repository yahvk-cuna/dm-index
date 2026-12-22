# dm-index

Token-efficient DreamMaker (`.dme` / `.dm`) codebase indexer and symbol slicer backed by [`SpacemanDMM`'s `dreammaker`](https://github.com/SpaceManiac/SpacemanDMM) full preprocessor/object-tree parser and SQLite FTS5.

## Features

- Full DM preprocessor (`#include`, `#define`, `#ifdef`) & `ObjectTree` constant evaluation via `dreammaker`
- Tracks `.dme` load order and `modular_*` override chains
- Auto-rebuilds on upstream git `HEAD` commit change (or `.dme` mtime change)
- Built-in `--max-tokens` budget guard (default `2000`) to avoid context blowups for AI agents
- Single-call `--code --with-parents` proc slicing with comment stripping, `--fold-macro` (e.g. `LANG(...)`), multi-line macro call expansion (e.g. `GLOBAL_LIST_INIT(...)`), inherited proc hints, and referenced `[macros]` footer
- Compact human- and agent-readable output (`vars:`/`procs:` sections, same-file `[:line]` shorthand, and `--inherited` skipping `/datum` root boilerplate unless `--include-root` is set)

## Usage

By default, `--root` defaults to `.` (`DM_INDEX_ROOT`) and `--db` defaults to `<cache_dir>/dm-index/<repo>-<hash>.sqlite` (`DM_INDEX_DB`; uses the OS cache directory via `dirs::cache_dir()`: `$XDG_CACHE_HOME` / `$HOME/.cache` on Linux, `$HOME/Library/Caches` on macOS, `%LOCALAPPDATA%` on Windows), so multiple workspaces referencing the same canonical repository share one cache without polluting the working tree.

> **Sandboxed agents:** When running `dm-index` inside a sandboxed terminal (e.g., Antigravity or other AI coding agents), add `<cache_dir>/dm-index` to the sandbox's allowed read/write paths so index builds and auto-refreshes succeed without escaping the sandbox. Alternatively, point `--db` / `DM_INDEX_DB` to a sandbox-writable path.

```bash
# Build/refresh SQLite index (auto-runs on query commands when stale)
dm-index --root /path/to/repo index
# Or configure via environment variables
export DM_INDEX_ROOT=/path/to/repo
export DM_INDEX_DB=/path/to/index.sqlite

# Inspect a type (inheritance chain, merged vars, override files, procs)
dm-index --root /path/to/repo type lidocaine
dm-index --root /path/to/repo type /datum/reagent/medicine/lidocaine --inherited

# Slice a proc + ..() parent chain + referenced macro definitions
# (--owner: leading '/' = exact type, trailing '/*' = subtree, otherwise substring;
#  use --keep-comments to preserve comments while keeping --fold-macro folded)
dm-index --root /path/to/repo --fold-macro LANG proc acid_act --owner human --code --with-parents
dm-index --root /path/to/repo proc /datum/reagent/on_mob_add --code --keep-comments

# Batch macro lookup
dm-index --root /path/to/repo macro BLOOD_VOLUME_NORMAL REM

# Find references (signals, macros, type paths, proc calls, member var usages)
dm-index --root /path/to/repo refs COMSIG_MOB_REAGENT_TICK
dm-index --root /path/to/repo refs overdose_threshold --kind var

# File outline / fuzzy find / subtype tree
dm-index --root /path/to/repo file code/modules/reagents/chemistry/reagents/medicine_reagents.dm
dm-index --root /path/to/repo find cryo_cell
dm-index --root /path/to/repo children /datum/reagent/medicine --depth 2

# Read-only SQL escape hatch (auto-refreshes index, enforces --max-tokens & --json)
dm-index --root /path/to/repo sql --schema
dm-index --root /path/to/repo sql "SELECT type_path, const_value FROM type_vars WHERE name = 'ph' LIMIT 20"

# Inspect or clean the default cache directory
dm-index cache ls
dm-index cache prune --dry-run
dm-index cache prune --older-than 30
dm-index cache clear
```

## Antigravity Plugin

This repository bundles an Antigravity plugin under [`plugins/dm-index/`](plugins/dm-index/). Mount it locally by adding its parent directory to `~/.gemini/config/plugins.json`:

```json
{
  "entries": [
    { "path": "/path/to/dm-index/plugins" }
  ]
}
```

## License

Licensed under [GPL-3.0-or-later](LICENSE).
