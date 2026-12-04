# 原生模块源码图

在仓库根目录运行，工具只编译独立的 Rust 解析程序。末尾路径可改成另一个 Kivio 工作树。

```sh
cargo run --locked --release --manifest-path scripts/native-module-graph/Cargo.toml -- . > native-module-graph.json
```

`modules` 来自 `src-tauri/src/lib.rs` 的顶层声明。`files` 是沿声明读取的源码，包括通过 `#[path]` 装入的扩展。`edges` 逐条给出方向、文件、目标模块标识所在行、显式路径和 `test_only` 标记。组合根的引用用 `<lib>` 表示，分量只统计已声明模块。

图记录 Rust AST 中显式 `crate::` 路径和回到根的 `super::`、`self::` 路径，包括分组导入和再导出。它按源码合并各平台声明，不展开宏或 `include!`，不解析别名、未限定名称、类型分发或运行时调用。缺少边不能证明独立，强连通分量也不能证明初始化或执行顺序存在循环。

`strongly_connected` 包含全部记录。`strongly_connected_without_test_only_references` 剔除标记明确要求 `test` 的模块、导入和函数内引用，保留平台分支。其中包含 `#[tokio::test]` 和 `#[cfg(test)] impl`。后者仍是源码视图，不代表任一编译配置的精确依赖图。

CI 的质量任务运行 `cargo test --locked --manifest-path scripts/native-module-graph/Cargo.toml`。该测试核对夹具的源码行号与测试边，也检查实际仓库的生产源码图，防止 `atomic_file` 依赖 `chat`，以及 `proc` 依赖 `chat` 或 `dock`。

[实仓测试中的 `HISTORICAL_COMPONENTS`](tests/graph.rs) 记录当前待治理的 30 模块分量。新增分量或独立模块进入历史分量时，门禁会列出新增的分量及源码位置。已经拆出的模块和已经拆开的分量应在同一提交中从基线移除或拆分，测试会要求同步收紧记录。这份基线仅记录历史现状。依赖规则见[统一工程规范](../../docs/engineering-standards.md)，剩余边界见[治理任务池](../../docs/research/architecture-governance.md#需要架构决定的原生依赖)。
