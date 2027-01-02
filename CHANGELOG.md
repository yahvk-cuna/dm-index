# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/2.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.1] - 2027-01-02

### Added
- `dm-index schema [COMMAND]` subcommand to print `--json` output schemas for every command (`index`, `status`, `find`, `file`, `type`, `proc`, `macro`, `get`, `refs`, `children`, `sql`, `sql-schema`, `cache-ls`, `cache-prune`, `cache-clear`), or all commands when `COMMAND` is omitted. Emits a compact TypeScript-style schema rendered from the `schemars` IR by default, and standard JSON Schema (Draft 2020-12) with `--json`.

## [0.3.0] - 2027-01-02

### Added
- Subtree wildcard (`/*`) targeting and `--var <name,...>` filtering in `type` (e.g. `dm-index type '/datum/species/*' --inherited --no-procs --var id,reagent_flags`), with deduplicated results and cached ancestor lookups.
- Wildcard (`*`) pattern matching (e.g. `dm-index macro 'TRAIT_*'`) and static scalar expression evaluation (`eval_value` in `--json`, `(= ...)` in text when non-trivial) in `macro` for object-like `#define` macros.
- `--snippet` (alias `--code`) flag in `refs` to attach the trimmed source line (joining unclosed multi-line call expressions) at each reference site.

### Changed
- Default `--max-tokens` to `0` (unlimited) when `--json` is passed without an explicit `--max-tokens`; plain-text output still defaults to `2000`, and explicit `--max-tokens <N>` continues to apply in both modes.
- Shard default cache files by the 12-character git `HEAD` commit prefix (`<repo>-<hash>-<head12>.sqlite`, falling back to `<repo>-<hash>.sqlite` outside git) so switching between indexed branches/commits reuses existing caches without rebuilding.
- Automatically evict the least-recently-accessed default cache files beyond 3 entries per `(root, dme)` pair on index build; update cache `mtime` on cache hits (best-effort) so LRU tracking works even on `relatime`/`noatime` filesystems.

### Fixed
- Raised `type_vars.raw_expr` extraction caps from 20 lines / 512 bytes to 200 lines / 4096 bytes with an explicit `...` suffix when truncated, and bumped `SCHEMA_VERSION` to `4` so cached indexes rebuild automatically.

## [0.2.0] - 2026-12-24

### Added
- Qualified member path resolution in `refs` (`/type/var`, `/type.var`, `/type/var/name`, `/type/proc/name`, `/type/verb/name`, `/proc/name`, `/var/name`), resolving to bare-name references ranked by relevance (`[hierarchy]` -> `[overrides]` -> `[co-ref]` -> `[other]`) without dropping any potential matches.
- Subtype `var` override reporting (`[overrides]`) in qualified `refs` queries (respecting `--file`), plus `tier` (and `value` for overrides) in `--json` output.

### Changed
- Prefer declarative Nix installation in `INSTALL.md` and READMEs.
- Document qualified member paths and tiered ranking in `refs --help` and `plugins/dm-index/skills/dm-index/SKILL.md`.

### Fixed
- Include `var` in `refs` truncation hint.

## [0.1.0] - 2026-12-23

### Added
- Initial `dm-index` CLI and SQLite (with FTS5) indexer powered by `SpacemanDMM`'s `dreammaker` preprocessor, object tree, lexer, and `AnnotationTree`.
- Core query commands: `find`, `type` (with `--inherited`, `--no-vars`, `--no-procs`), `proc` (with `--owner`, `--code`, `--with-parents`, `--hash` XXH3-64 fingerprinting, `--macros smart|all|none`, `--keep-comments`, `--no-fold`, `--raw`), `macro` (with nested `--depth` expansion), `get` (unified symbol/dotted lookup), `refs` (types, procs, macros/signals, and member vars), `children`, `file`, `status`, `index`, `cache` (`ls`, `prune`, `clear`), and read-only `sql` escape hatch.
- Global var indexing and deduplicated `[vars]` / `[macros]` footers in sliced output.
- Shared OS cache directory, environment variable configuration (`DM_INDEX_DB`, etc.), and writable `--db` / `DM_INDEX_DB` hints on index write errors.
- Multi-harness plugin manifests, `dm-index` agent skill (`SKILL.md`), and GitHub Actions cross-platform release workflow.
- GPL-3.0-or-later license, `AGENTS.md`, and Nix flake migrated to `crane`.

### Fixed
- Atomic index writes via `tempfile` and file-locked serialization for concurrent index builds.
- Track `dme_path` in default cache keys and staleness checks.
- Compute segmented `load_order` across nested `#include` directives.
- Emit `/verb/` for verb parents in `parent_def`.
- Bump MSRV to 1.91 and use `str::floor_char_boundary` for UTF-8 safe slicing.

[Unreleased]: https://github.com/yahvk-cuna/dm-index/compare/v0.3.1...HEAD
[0.3.1]: https://github.com/yahvk-cuna/dm-index/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/yahvk-cuna/dm-index/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/yahvk-cuna/dm-index/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/yahvk-cuna/dm-index/releases/tag/v0.1.0
