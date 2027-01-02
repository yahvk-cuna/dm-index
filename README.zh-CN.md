# dm-index

[English](README.md) | 简体中文

面向 AI Agent 的 DreamMaker（`.dme` / `.dm`）源码索引与符号精准切片工具，基于 [`SpacemanDMM` 的 `dreammaker`](https://github.com/SpaceManiac/SpacemanDMM) 完整预处理器/对象树解析器与 SQLite FTS5 构建。

## 为什么需要 dm-index？

用纯文本搜索（`grep` + `read_file`）在大型 BYOND / SS13 代码库中检索代码，对 AI 编程 Agent 而言既慢又容易出错，而且成本高昂：

- **严重的 Token 浪费与多轮往返** — 弄清一个类型或 proc 的行为往往需要几十轮搜索加读文件，把整份 `.dm` 源码、注释和样板代码都塞进上下文窗口。`dm-index` 将这一流程压缩为单次精准查询，只返回真正有用的内容，大幅节省 Token 和等待时间。
- **容易静默漏掉覆写** — 下游按 `.dme` 加载顺位生效的覆写（如 `modular_*`）、继承变量和 `..()` 父类链在文本搜索中极易被遗漏。`dm-index` 解析真实的对象树，确保 Agent 每次看到的都是最终生效的行为。
- **宏与信号追踪盲区** — 多层 `#define` 宏、编译期常量以及 `COMSIG_*` 信号需要跨多个无关文件层层追查定义。`dm-index` 直接完成常量求值，并在代码切片末尾自动附上引用到的宏定义。
- **上下文撑爆** — 宽泛搜索动辄把几千行内容倾倒进上下文。`dm-index` 默认以紧凑文本输出，并通过内置 Token 预算护栏控制体积，发生截断时给出可执行的缩小范围提示。

## 核心特性

- **真实的 DreamMaker 解析** — 依托 `dreammaker` 实现完整的 `#include` / `#define` / `#ifdef` 预处理、`ObjectTree` 常量求值，以及 `.dme` 加载顺位与 `modular_*` 覆写链追踪。
- **精准 Proc 切片（`--code --with-parents`）** — 提取 proc 代码体的同时附上 `..()` 父类链和引用到的 `[macros]` 附录；支持默认去注释、通过 `--fold-macro` 折叠噪音宏（例如国际化包装宏）以及多行宏调用处理。
- **跨文件符号查询** — 基于 SQLite + FTS5 提供高速查询：模糊搜索（`find`）、单文件大纲（`file`）、子类型树（`children`）、有效类型视图（`type`）、批量查宏（`macro`）、全量引用查找（`refs`，覆盖信号、宏、类型、proc 与成员 var）以及只读 `sql`。
- **面向 Agent 的输出与自动刷新缓存** — 默认输出紧凑纯文本（同时支持 `--json`），内置 `--max-tokens` 预算护栏（文本默认 `2000`，`--json` 默认不限制除非显式传入），并在 git `HEAD`（非 git 目录回退 `.dme` mtime）变化时自动重建索引。

## 安装

将以下提示词粘贴给你的编程 Agent，即可自动完成 CLI 与 Skill 的安装：

> Read https://raw.githubusercontent.com/yahvk-cuna/dm-index/master/INSTALL.md and follow it to install `dm-index` and its skill for this environment.

如果你更喜欢手动配置，请参阅下方的[手动安装](#手动安装)。

## 手动安装

`dm-index` 由两部分组成：

- **`dm-index` CLI（必需）** — 必须安装二进制文件并确保其在 `PATH` 中，索引与查询功能才能正常运行。
- **Agent 插件 / Skill（可选）** — 教会你的 AI 编程 Agent 何时以及如何调用 `dm-index`。

### 1. 安装 CLI

从 [GitHub Releases](https://github.com/yahvk-cuna/dm-index/releases/latest) 下载预编译二进制文件（Linux x86_64/arm64、macOS Apple Silicon、Windows x86_64），或通过 Nix / Cargo 安装：

- **Nix**：将 `github:yahvk-cuna/dm-index`（`packages.<system>.default`）添加到项目的 Nix `devShell`，或你的 NixOS / nix-darwin / Home Manager 配置中。
- **Cargo**：

```bash
cargo install --git https://github.com/yahvk-cuna/dm-index
```

### 2. 安装 Agent 插件 / Skill

本仓库在 [`plugins/dm-index/`](plugins/dm-index/) 下提供统一插件，内含单个 [`SKILL.md`](plugins/dm-index/skills/dm-index/SKILL.md)，适用于 Antigravity、Claude Code、OpenAI Codex 及其他兼容 Skill 的工具。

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

### 3. 配置与集成

- **共享索引缓存（零配置默认行为）**：默认情况下，`dm-index` 索引当前目录（`.`），并将 SQLite 数据库存储在 `<cache_dir>/dm-index/<repo>-<hash>.sqlite`，因此同一仓库的多个工作区或 worktree 可以共享同一份缓存，而不污染工作树。如需固定自定义路径，可在 shell 或项目环境中设置 `DM_INDEX_ROOT` 或 `DM_INDEX_DB`。
  - **Linux**：`$XDG_CACHE_HOME/dm-index` 或 `$HOME/.cache/dm-index`
  - **macOS**：`$HOME/Library/Caches/dm-index`
  - **Windows**：`%LOCALAPPDATA%\dm-index`
- **沙盒中的 Agent 终端**：如果你的编程 Agent 在沙盒内执行命令（例如 Antigravity），请将 `<cache_dir>/dm-index` 加入沙盒允许读写的路径，以便建库与自动刷新无需跳出沙盒；或者将 `DM_INDEX_DB` 指向沙盒可写的路径。
- **仓库约定（`AGENTS.md`）**：如果你的代码库存在大量重复的包装宏（例如 `LANG(...)` 等国际化宏）或多个 `.dme` 文件，建议在项目的 Agent 说明文件中记录推荐的 `--fold-macro` 或 `--dme` 用法，以便 Agent 保持一致调用。

## 用法

在 DM 仓库目录内运行 `dm-index`（或通过 `--root /path/to/repo` 指定路径）。当索引缺失或过期时，查询命令会自动构建或刷新 SQLite 索引。

### 探索与检查

```bash
# 模糊搜索类型、proc 与宏
dm-index find cryo_cell

# 查看单个 .dm 文件的紧凑符号大纲
dm-index file code/modules/reagents/chemistry/reagents/medicine_reagents.dm

# 列出指定类型路径下的子类型层级
dm-index children /datum/reagent/medicine --depth 2

# 检查类型（继承链、合并变量、覆写文件、proc 列表）
dm-index type lidocaine
dm-index type /datum/reagent/medicine/lidocaine --inherited
```

### 切片 Proc 与查询宏

```bash
# 提取 proc 代码体 + ..() 父类链 + 引用到的 [macros] 附录
# --owner：以 '/' 开头表示精确类型，以 '/*' 结尾表示子树，否则为子串匹配
dm-index --fold-macro LANG proc acid_act --owner human --code --with-parents

# 保留注释但仍折叠指定宏（若要两者都不处理，可传 --raw）
dm-index proc /datum/reagent/on_mob_add --code --keep-comments

# 批量查询 #define 宏定义
dm-index macro BLOOD_VOLUME_NORMAL REM
```

### 追踪引用与执行 SQL

```bash
# 查找信号、宏、类型路径、proc 调用或成员 var 的引用点
dm-index refs COMSIG_MOB_REAGENT_TICK
dm-index refs overdose_threshold --kind var

# 只读 SQL 逃生口（会自动刷新索引，同样遵守 --max-tokens 与 --json）
dm-index sql --schema
dm-index sql "SELECT type_path, const_value FROM type_vars WHERE name = 'ph' LIMIT 20"
```

### 索引与缓存管理

```bash
# 显式构建或刷新索引，或查看索引元数据
dm-index index
dm-index status

# 查看或清理默认缓存目录中的 SQLite 索引
dm-index cache ls
dm-index cache prune --dry-run
dm-index cache prune --older-than 30
dm-index cache clear
```

## 许可证

基于 [GPL-3.0-or-later](LICENSE) 许可证发布。
