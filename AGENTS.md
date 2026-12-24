## 项目定位与目的

`dm-index` 是一个面向 AI Agent 的 DreamMaker（`.dme` / `.dm`）源码索引与精准切片 CLI 工具，使用 `SpacemanDMM` 的 `dreammaker` 完整预处理器/对象树解析器构建本地 SQLite（含 FTS5）索引。

**核心目的**：大幅减少 Agent 检索大型 BYOND / SS13 代码库时的 token 消耗与多轮工具往返——将原本多轮 `rg` + `read_file` + 追宏 + 查覆写的探索流程，压缩为单轮精准查询，直接获取：

- 继承链、按 `.dme` 加载顺位合并后的有效变量（含编译期常量求值）与 `modular_*` 覆写链
- 精确切出的 proc 代码体（默认去注释、支持折叠指定宏）、引用到的 `[macros]` 定义表及 `..()` 父类链
- 宏定义批量查询、引用点（类型路径/宏/信号/proc 调用）及单文件符号大纲

本仓库保持独立且通用，供任意 SS13 / BYOND 项目通过 Nix `devShells` 引入使用。

## 关键设计原则与不变量

- **优先使用外部库，不要重复造轮子**：遇到通用能力（解析、算法、数据结构、系统交互等）优先复用成熟可靠的外部 crate 或现有工具，避免手写维护成本高的重复实现。
- **通用性优先**：禁止在工具中硬编码特定下游仓库的业务路径或宏名（例如 `LANG(...)` 折叠必须通过 `--fold-macro` 传入）。
- **Token 效率优先**：默认输出紧凑纯文本（保留 `--json` 供脚本消费）；所有查询命令须遵守 `--max-tokens` 预算护栏，截断时输出准确总数（`shown/total`）与缩小范围提示。
- **索引一致性与静默解析**：所有文件路径统一归一化为相对 `--root` 的 `/` 分隔路径；建库期间静音 `dreammaker` 诊断输出（避免污染 stdout/`--json`），通过临时文件原子替换落盘；查询时自动对比 git `HEAD`（非 git 目录回退 `.dme` mtime）刷新陈旧索引。
- **Schema 变更须升版本**：修改 SQLite 表结构或索引内容语义时，必须递增 `src/db.rs` 的 `SCHEMA_VERSION`，使旧索引自动重建。
- **同步维护 CHANGELOG**：完成面向用户的变更（新增功能、行为调整、Bug 修复等）时，同步按 Keep a Changelog 2.0.0 格式更新 `CHANGELOG.md` 的 `[Unreleased]` 对应小节（`Added` / `Changed` / `Deprecated` / `Removed` / `Fixed` / `Security`）。

## 常用验证命令

日常开发可使用 `cargo test` / `cargo clippy` 做快速增量验证；修改完成收尾时确认以下检查通过：

```bash
cargo fmt --check
nix flake check
```

其中 `nix flake check` 已在 Nix 沙盒内完整覆盖 release 构建、`cargo test` 与 `cargo clippy --all-targets -- -D warnings`（需查看实时构建/测试日志时加 `-L`）。

注意事项：
- 沙盒内允许访问 `index.crates.io`，新增依赖时可直接先在沙盒内运行 `cargo add` 解析版本并更新 `Cargo.lock`（仅下载新 `.crate` 包到 `~/.cargo` 时再单独执行 `cargo fetch`）。
- Nix 纯 Flake 评估仅可见已跟踪文件，新增（未跟踪）文件需先 `git add`（或 `git add -N`）再跑 `nix flake check`。
- 升级 `Cargo.toml` 中 `SpacemanDMM` 的 `rev` 后，须同步更新 `flake.nix` 中 `vendorCargoDeps.outputHashes` 的 key 与 hash。
- 发版 bump version 统一使用 `cargo release <patch|minor|major> --execute`（配置见 `release.toml`，会同步更新 `Cargo.toml`、`Cargo.lock`、三个插件清单 `plugin.json` 与 `CHANGELOG.md` 并创建 commit 与 `v*` tag；默认 `push = false`，确认后手动执行 `git push origin master --follow-tags`）。
