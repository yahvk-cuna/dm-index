# 暂不修复的问题清单（针对 `../Tianguan13` 不受影响）

- **评估基线**：`../Tianguan13`（共 11,792 个 `.dm` 文件，主工程入口为 `tgstation.dme`）
- **检查日期**：2026-12-22
- **处置策略**：以下问题经实证扫描确认在 `../Tianguan13` 当前代码库与正常使用方式下不会触发，暂时不修复；若未来目标仓库代码形态变化，或将 `dm-index` 推广至其他 DreamMaker 代码库时，再按各条的复评触发条件重新评估。

---

## 一、整项暂不修复（3 项）

### 1. `C1` — 字符串转义 `\` 后紧跟多字节 UTF-8 字符触发 `&str` 边界 panic
- **涉及位置**：`src/slicer.rs`（`strip_comments`、`fold_macro_calls` 等多处 `i += 2` / `&code[i..i + 2]`）
- **暂不修复依据**：扫描全库 11,792 个 `.dm` 及 `.dme` 文件，`\` 后紧跟非 ASCII 字符仅出现 1 处（`modular_zh/modules/i18n/code/runtime.dm`，位于 `///` 单行注释内），不在任何字符串字面量中，当前版本零触发。
- **复评触发条件**：若 `modular_zh` 等模块未来在普通或 `{"..."}` 多行字符串字面量内写入 `\` + 中文/非 ASCII 字符，会直接导致建库或 `proc --code` panic。

### 2. `C2` — 并发自动重建索引使用固定 `.sqlite.tmp` 临时文件名导致竞态损坏数据库
- **涉及位置**：`src/indexer.rs`、`src/main.rs`
- **暂不修复依据**：用户决定当前单进程串行使用场景下暂不修复。
- **复评触发条件**：若未来多个 Agent 或终端并发执行查询并同时触发自动建库。

### 3. `m5` — `read_source_lines` 未拦截绝对路径或 `..` 路径逃逸
- **涉及位置**：`src/query.rs`（`read_source_lines`）、`src/indexer.rs`（`to_rel_path`）
- **暂不修复依据**：`tgstation.dme` 不存在指向仓库根目录之外的 `#include`（`code/modules/unit_tests/_unit_tests.dm` 中的 `..\..\..\modular_zh\...` 解析后仍在仓库根目录内），正常建库写入的 `files.rel_path` 全部为仓内相对路径；仅外部篡改 SQLite 索引库时才会触发。
- **复评触发条件**：若未来支持加载不可信来源的 `.sqlite` 索引文件，或引入指向仓库外部的 `#include`。

---

## 二、复合问题中暂不修复的子项（11 个子项）

| 编号 | 涉及位置 | 问题描述 | 暂不修复依据 | 复评触发条件 |
| --- | --- | --- | --- | --- |
| `M4.1` | `src/slicer.rs` | 多行块注释结束行同行续非注释代码（如 `*/ return 1`）污染词法状态 | 全库 0 处多行块注释 `*/` 后同行接非注释代码；所有 `*/` 后内容均为 `// ...` 注释，`is_blank_or_comment_only` 返回 `true`，不会落入 `scan_line_state` 重扫。 | 代码中出现 `*/` 后同行紧跟非注释语句。 |
| `M4.2` | `src/slicer.rs` | `//` 注释行尾 `\` 触发续行并吞并下一个 proc | 全库无任何 proc 内缩进的 `// ...\`；仅有的 5 处顶格 `// ...\` 中，`code/__DEFINES/_flags.dm` 不含 proc，`code/modules/mob/living/simple_animal/hostile/ooze.dm`（2 处）与 `code/modules/research/relics.dm`（1 处）下方均紧跟空行（空行立即重置 `continued = false`），不吞并后续 proc。 | proc 内或紧贴下一 proc 上方出现以 `\` 结尾的 `//` 注释。 |
| `M4.4b` | `src/slicer.rs` | 原始字符串 `@"..."` / `@{"..."}` 内 `\` 误转义闭合引号 | 虽有少量 `@"..."` 及 16 处 `@{"..."}`（正则/音频滤镜等），但全库 0 处以 `\"` 或 `\"}"` 结尾的原始字符串，当前扫描不会发生引号反转。 | 新增以 `\` 结尾的原始字符串字面量。 |
| `M4.4c` | `src/slicer.rs` | `{ ... }` 花括号风格 proc 体被提前截断 | 全库 0 处手写花括号风格 proc 定义（仅 `code/__DEFINES/verb.dm` 的宏展开体内含 `{ ... }`，调用点为标准缩进）。 | 出现手写 `{ ... }` 花括号风格 proc 定义。 |
| `M6.1a` | `src/db.rs` | `is_index_stale` 未校验 `--dme` 切换 | `../Tianguan13` 根目录仅有一个主项目 `tgstation.dme`（`code/genesis_call.dme` 仅由 `tgstation.dme` `#include`，其余 3 个 `.dme` 在独立小工具目录 `tools/*/` 下）；单仓固定索引 `tgstation.dme` 时不触发。（`--root` 切换、Git 脏工作区提示及 `open_readonly` 真只读仍保留为待修复项。） | 需要在同一 `--db` 路径下切换多个 `.dme` 入口。 |
| `M7.2` | `src/indexer.rs`、`src/query.rs` | 嵌套 `#include` 导致 `load_order` 与 `override_index` 倒置 | 全库仅 5 个 `.dm` 文件含 `#include`：`__odlint.dm`、`_maps/_basemap.dm`、`code/modules/tgs/includes.dm`、`code/modules/unit_tests/_unit_tests.dm` 在 `#include` 后均无 proc/var 覆写代码；`code/modules/tgs/v5/api.dm` 仅包含只含 `"5.11.0"` 的 `__interop_version.dm`，不存在覆写顺序失真。 | `.dm` 文件在 `#include` 其他含覆写代码的文件后再定义/覆写 proc 或 var。 |
| `M7.3c (部分)` | `src/slicer.rs` | 单行 proc（如 `/mob/proc/a() return b()`）因 `offset == 0` 漏检调用 | 全库 0 处单行 proc 定义。（同条中的根类型 `/mob`/`/turf`/`/area` 漏检与首行默认参数调用漏检均影响 `../Tianguan13`，仍保留为待修复项。） | 出现单行 proc 体定义。 |
| `m2.2` | `src/query.rs` | `cmd_proc --with-parents` 的 `parent_def` 对 `verb` 硬编码 `/proc/` | 排除 `tools/` 后全库仅 4 处手写 `/verb/` 与 1 处测试 `verb` 块（均无父类及 `..()`），其余由 `GAME_VERB*` 宏生成且宏体不含 `..()`，不存在调用 `..()` 的 `verb` 覆写链。 | 出现继承并调用 `..()` 的 `verb` 覆写链。 |
| `m2.4` | `src/query.rs` | 祖先链遍历缺少 `visited` 环路保护 | DreamMaker 语法与 `dreammaker` `ObjectTree` 按路径前缀父子层级建树，合法索引不会出现类型继承环路，仅手动篡改 SQLite DB 时可能触发。 | 需要防范非正常生成的索引文件。 |
| `m2.5` | `src/query.rs` | `SELECT f.rel_path || ':' || t.line` 遇 `file_id` 非空而 `line` 为 `NULL` 解码报错 | `src/indexer.rs` 的 `resolve_loc` 返回 `fid = Some(...)` 时必然同时返回 `line = Some(loc.line as i64)`，正常建库不会产生该状态，仅手动篡改 SQLite DB 时可能触发。 | 建库逻辑改动允许 `file_id` 非空但 `line` 为空，或需要防范损坏/篡改 DB。 |
| `m6 (部分)` | `src/query.rs` | `&recorded_head[..12]` 遇到非 ASCII 字节可能 panic | `../Tianguan13` 为标准 Git 仓库，`git rev-parse HEAD` 输出恒为 40 位 ASCII 十六进制 SHA。 | `meta.head_commit` 可能被写入非 ASCII 内容。 |
