# Repository guidance

修改或审查前先读 [工程简化准则](docs/engineering-standards.md)；涉及领域概念时核对 [CONTEXT.md](CONTEXT.md) 与适用的 `docs/adr/`，冲突先说明，不静默覆盖。验证命令以 `package.json` 为准。

**绝对禁止使用系统钥匙串（macOS Keychain / Windows Credential Manager / Linux Secret Service / Rust `keyring`）存储任何凭据、密钥或 Token**（会因重编译与签名变化反复弹出系统密码框）。所有本机敏感凭据必须存放在应用数据目录（`app_data_dir()`）下的私有 JSON 文件中，采用原子写入并限制 Unix 目录 `0700`、文件 `0600` 权限，且严禁暴露到业务 SQLite、前端快照或日志（详见 [工程简化准则](docs/engineering-standards.md#严禁使用系统钥匙串存储凭据)）。

准备发版（升版本号、编写 `docs/releases/vX.Y.Z.md` 或推送 `v*` tag）前，必须对照 [发版检查清单](docs/RELEASE_PACKAGING.md) 执行，并**先向用户确认本次发版是否需要制作「重大更新专属导览弹窗」**（位于 [catalog.ts](src/chat/releaseHighlights/catalog.ts)）；用户确认要做时先完成弹窗内容与截图预览确认再打 tag，确认不做则保持无对应版本条目。
