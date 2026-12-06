# Repository guidance

新增功能、修复缺陷、改变调用流程或审查架构前，先读 [统一工程规范](docs/engineering-standards.md)，按其中的简化规则和验收标准工作。该文件是规则的唯一维护入口；不要另建平行规范。

构建与测试命令见 `package.json` 和项目 README；领域命名见 [CONTEXT.md](CONTEXT.md)。修改所涉领域前，读取适用的 `docs/adr/` 决策；发现冲突先说明，不静默覆盖。

准备发版（升版本号、编写 `docs/releases/vX.Y.Z.md` 或推送 `v*` tag）前，必须对照 [发版检查清单](docs/RELEASE_PACKAGING.md) 执行，并**先向用户确认本次发版是否需要制作「重大更新专属导览弹窗」**（位于 [catalog.ts](src/chat/releaseHighlights/catalog.ts)）；用户确认要做时先完成弹窗内容与截图预览确认再打 tag，确认不做则保持无对应版本条目。
