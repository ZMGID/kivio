# Repository guidance

修改或审查前先读 [工程简化准则](docs/engineering-standards.md)；涉及领域概念时核对 [CONTEXT.md](CONTEXT.md) 与适用的 `docs/adr/`，冲突先说明，不静默覆盖。验证命令以 `package.json` 为准。

准备发版（升版本号、编写 `docs/releases/vX.Y.Z.md` 或推送 `v*` tag）前，必须对照 [发版检查清单](docs/RELEASE_PACKAGING.md) 执行，并**先向用户确认本次发版是否需要制作「重大更新专属导览弹窗」**（位于 [catalog.ts](src/chat/releaseHighlights/catalog.ts)）；用户确认要做时先完成弹窗内容与截图预览确认再打 tag，确认不做则保持无对应版本条目。
