# dm-index Antigravity Plugin

This plugin teaches Antigravity how to use [`dm-index`](../../README.md) to query and slice DreamMaker (`.dme` / `.dm`) codebases efficiently.

## Prerequisites

Install the `dm-index` CLI binary so it is available in `PATH`, for example via Nix or Cargo:

```bash
# Nix
nix profile install github:<owner>/dm-index

# Or from a local checkout
cargo install --path /path/to/dm-index
```

By default, `dm-index` stores its SQLite index under `<cache_dir>/dm-index/<repo>-<hash>.sqlite` (`$XDG_CACHE_HOME` or `$HOME/.cache` on Linux, `$HOME/Library/Caches` on macOS, `%LOCALAPPDATA%` on Windows) so multiple workspaces referencing the same repository automatically share one cache. You can override the defaults via `--root` / `DM_INDEX_ROOT` and `--db` / `DM_INDEX_DB`.

> **Sandbox access:** When running in a sandboxed terminal (such as Antigravity), add `<cache_dir>/dm-index` to the sandbox's allowed read/write paths so index builds and auto-refreshes work without leaving the sandbox. If you prefer not to widen sandbox access, override `--db` / `DM_INDEX_DB` to a sandbox-writable path.

## Local Registration

Add the parent `plugins/` directory to `~/.gemini/config/plugins.json`:

```json
{
  "entries": [
    { "path": "/path/to/dm-index/plugins" }
  ]
}
```
