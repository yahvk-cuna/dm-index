# dm-index Agent Plugin

This plugin teaches AI coding agents how to use [`dm-index`](../../README.md) to query and slice DreamMaker (`.dme` / `.dm`) codebases efficiently. It ships a single shared [`skills/dm-index/SKILL.md`](skills/dm-index/SKILL.md) for Antigravity, Claude Code, OpenAI Codex, and other skill-compatible harnesses.

## Prerequisites

The `dm-index` CLI binary must be installed and available on `PATH`. Download a prebuilt binary from [GitHub Releases](https://github.com/yahvk-cuna/dm-index/releases/latest) (Linux x86_64/arm64, macOS Apple Silicon, Windows x86_64), or install via Nix / Cargo:

```bash
# Nix
nix profile install github:yahvk-cuna/dm-index

# Cargo
cargo install --git https://github.com/yahvk-cuna/dm-index
```

## Installation

### Antigravity

```bash
agy plugin install https://github.com/yahvk-cuna/dm-index
```

### Claude Code

```bash
/plugin marketplace add yahvk-cuna/dm-index
/plugin install dm-index@dm-index
```

### OpenAI Codex

```bash
codex plugin marketplace add yahvk-cuna/dm-index
codex plugin add dm-index@dm-index
```

### DeepSeek Harness / `~/.agents/skills/`

```bash
npx skills add yahvk-cuna/dm-index --skill dm-index
```

## Configuration

- **Target repository (`--root` / `DM_INDEX_ROOT`)**: Defaults to the current working directory (`.`). Pass `--root <path>` or set `DM_INDEX_ROOT` when running outside the DM repository root.
- **Shared index cache (`--db` / `DM_INDEX_DB`)**: Defaults to `<cache_dir>/dm-index/<repo>-<hash>.sqlite`, allowing multiple workspaces of the same repository to share one cache without polluting the working tree:
  - **Linux**: `$XDG_CACHE_HOME/dm-index` or `$HOME/.cache/dm-index`
  - **macOS**: `$HOME/Library/Caches/dm-index`
  - **Windows**: `%LOCALAPPDATA%\dm-index`

> **Sandbox access:** When running in a sandboxed terminal (such as Antigravity, Claude Code, or Codex), add `<cache_dir>/dm-index` to the sandbox's allowed read/write paths so index builds and auto-refreshes work without leaving the sandbox — or point `--db` / `DM_INDEX_DB` to a sandbox-writable path.
