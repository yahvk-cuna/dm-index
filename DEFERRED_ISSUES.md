# 暂不修复的问题清单（针对 `../Tianguan13` 不受影响）

- **评估基线**：`../Tianguan13`（共 11,792 个 `.dm` 文件，主工程入口为 `tgstation.dme`）
- **复核日期**：2026-12-23
- **处置策略**：以下问题经实证扫描确认在 `../Tianguan13` 当前代码库与正常使用方式下不会触发，暂时不修复；若未来目标仓库代码形态变化，或将 `dm-index` 推广至其他 DreamMaker 代码库时，再按各条的复评触发条件重新评估。

| 编号 | 涉及位置 | 问题描述 | 暂不修复依据 | 复评触发条件 |
| --- | --- | --- | --- | --- |
| `M7.2` | `src/indexer.rs`、`src/query.rs` | 嵌套 `#include` 导致 `load_order` 与 `override_index` 倒置 | 全库仅 5 个 `.dm` 文件含 `#include`：`__odlint.dm`、`_maps/_basemap.dm`、`code/modules/tgs/includes.dm`、`code/modules/unit_tests/_unit_tests.dm` 在 `#include` 后均无 proc/var 覆写代码；`code/modules/tgs/v5/api.dm` 仅包含只含 `"5.11.0"` 的 `__interop_version.dm`，不存在覆写顺序失真。 | `.dm` 文件在 `#include` 其他含覆写代码的文件后再定义/覆写 proc 或 var。 |
| `m2.2` | `src/query.rs` | `cmd_proc --with-parents` 的 `parent_def` 对 `verb` 硬编码 `/proc/` | 排除 `tools/` 后全库仅 4 处手写 `/verb/` 与 1 处测试 `verb` 块（均无父类及 `..()`），其余由 `GAME_VERB*` 宏生成且宏体不含 `..()`，不存在调用 `..()` 的 `verb` 覆写链。 | 出现继承并调用 `..()` 的 `verb` 覆写链。 |
