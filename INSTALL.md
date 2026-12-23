# Agent-Assisted Installation Guide for `dm-index`

Follow these steps to install the `dm-index` CLI and its agent skill/plugin for the current user's environment.

## 1. Install the `dm-index` CLI

First check whether `dm-index` is already available on `PATH` (`dm-index --version`). If it is missing or needs upgrading, choose the option below that best fits the user's environment (or ask the user if unsure):

### Option A: Nix

In a Nix environment (e.g. `IN_NIX_SHELL`, `flake.nix`/`shell.nix`/`.envrc`, NixOS, nix-darwin, Home Manager), prefer declarative installation:

- **Nix devShell**: If running inside a Nix devShell or a repo that defines one, find the corresponding Nix file and add `github:yahvk-cuna/dm-index` (`packages.<system>.default`) to that devShell.
- **System / user Nix config**: Add `dm-index` to the user's declarative NixOS, nix-darwin, or Home Manager configuration.
- **Imperative**: `nix profile install github:yahvk-cuna/dm-index` (consider asking the user whether they prefer Nix or a prebuilt binary before installing imperatively).

### Option B: Prebuilt binary from GitHub Releases

1. Detect the host OS and CPU architecture, and map it to one of the release archives at `https://github.com/yahvk-cuna/dm-index/releases/latest`:
   - Linux x86_64: `dm-index-<tag>-x86_64-unknown-linux-gnu.tar.gz`
   - Linux arm64: `dm-index-<tag>-aarch64-unknown-linux-gnu.tar.gz`
   - macOS Apple Silicon: `dm-index-<tag>-aarch64-apple-darwin.tar.gz`
   - Windows x86_64: `dm-index-<tag>-x86_64-pc-windows-msvc.zip`
2. Download the matching archive and `SHA256SUMS` from the latest release, verify the checksum, extract the `dm-index` (or `dm-index.exe`) binary, and place it into a user-writable directory on `PATH` (for example `~/.local/bin` on Linux/macOS, adding it to the shell profile if not already in `PATH`).

### Option C: Cargo (build from source)

If Rust/Cargo (`>= 1.91`) is available:

```bash
cargo install --git https://github.com/yahvk-cuna/dm-index
```

## 2. Install the Skill / Plugin for Your Harness

Identify which coding agent harness you are running in and install the matching integration:

- **Antigravity**:
  ```bash
  agy plugin install https://github.com/yahvk-cuna/dm-index
  ```
- **Claude Code**:
  ```bash
  /plugin marketplace add yahvk-cuna/dm-index
  /plugin install dm-index@dm-index
  ```
- **OpenAI Codex**:
  ```bash
  codex plugin marketplace add yahvk-cuna/dm-index
  codex plugin add dm-index@dm-index
  ```
- **DeepSeek Harness** (or any harness that scans `~/.agents/skills/`):
  ```bash
  npx skills add yahvk-cuna/dm-index --skill dm-index
  ```
- **Other harnesses**:
  Use the plugin or skill installation method native to your current harness, or download `https://raw.githubusercontent.com/yahvk-cuna/dm-index/master/plugins/dm-index/skills/dm-index/SKILL.md` into your harness's skills or rules directory.

## 3. Verify

Run:

```bash
dm-index --version
```

If installed into a Nix devShell, verify inside the updated devShell (e.g. `nix develop -c dm-index --version`) and remind the user to reload it.

## 4. Share Post-Install & Project Integration Tips

After verifying the installation, briefly share the relevant setup and integration tips with the user:

- **Target repository (`--root` / `DM_INDEX_ROOT`)**: By default, `--root` points to the current working directory (`.`). If the user runs commands from outside the DM repository root (or works in a nested workspace/monorepo), mention that they can pass `--root <path>` or set `DM_INDEX_ROOT` in their shell or project environment.
- **Sandboxed terminals**: If you run in a sandboxed terminal, remind the user to allow read/write access to `<cache_dir>/dm-index` (`$XDG_CACHE_HOME/dm-index` or `$HOME/.cache/dm-index` on Linux, `$HOME/Library/Caches/dm-index` on macOS, `%LOCALAPPDATA%\dm-index` on Windows), or set `DM_INDEX_DB` / `--db` to a sandbox-writable path.
- **Project conventions (`AGENTS.md` / agent rules)**: Suggest documenting repo-specific conventions in their project's agent instructions — for example, `--fold-macro <NAME>` for repetitive wrapper macros (such as i18n macros), `--dme <path>` if the repo has multiple `.dme` files, or `DM_INDEX_ROOT` / `DM_INDEX_DB` if non-default paths are needed.
