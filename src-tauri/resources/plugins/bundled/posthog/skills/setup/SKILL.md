---
name: setup
description: "检查 PostHog 官方插件在 Kivio 中的组件、MCP 连接与 CLI 可用性。"
---

# 配置 PostHog

从插件市场安装时，Kivio 会从固定的官方版本准备组件，注册 MCP，并把 `posthog-cli` 安装到插件的运行目录。插件启用后，Kivio 终端可使用这些命令。

在「设置 → 插件 → MCP」展开 PostHog，点「授权」完成厂商账号登录，再用「测试连接」检查工具。CLI 登录按官方说明单独完成。

PostHog 的官方插件通过 MCP 的 `learn` 按需获取 Skill。请按当前工具列表调用。

[官方文档](https://posthog.com/docs/model-context-protocol)
