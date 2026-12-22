# dm-index

Token-efficient DreamMaker (`.dme` / `.dm`) codebase indexer and symbol slicer backed by [`SpacemanDMM`'s `dreammaker`](https://github.com/SpaceManiac/SpacemanDMM) full preprocessor/object-tree parser and SQLite FTS5.

## Features

- Full DM preprocessor (`#include`, `#define`, `#ifdef`) & `ObjectTree` constant evaluation via `dreammaker`
- Tracks `.dme` load order and `modular_*` override chains
- Auto-rebuilds on upstream git `HEAD` commit change (or `.dme` mtime change)
- Built-in `--max-tokens` budget guard (default `2000`) to avoid context blowups for AI agents
- Single-call `--code --with-parents` proc slicing with comment stripping, `--fold-macro` (e.g. `LANG(...)`), and referenced `[macros]` footer

## Usage

```bash
# Build/refresh SQLite index (auto-runs on query commands when stale)
dm-index --root /path/to/repo --db /path/to/index.sqlite index

# Inspect a type (inheritance chain, merged vars, override files, procs)
dm-index --root /path/to/repo type lidocaine

# Slice a proc + ..() parent chain + referenced macro definitions
dm-index --root /path/to/repo --fold-macro LANG proc acid_act --owner human --code --with-parents

# Batch macro lookup
dm-index --root /path/to/repo macro BLOOD_VOLUME_NORMAL REM

# Find references (signals, macros, type paths, proc calls)
dm-index --root /path/to/repo refs COMSIG_MOB_REAGENT_TICK

# File outline / fuzzy find / subtype tree
dm-index --root /path/to/repo file code/modules/reagents/chemistry/reagents/medicine_reagents.dm
dm-index --root /path/to/repo find cryo_cell
dm-index --root /path/to/repo children /datum/reagent/medicine --depth 2
```

## License

Licensed under [GPL-3.0-or-later](LICENSE).
