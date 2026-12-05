---
name: setup
description: "检查 Shopify 官方插件在 Kivio 中的组件、MCP 连接与 CLI 可用性。"
---

# 配置 Shopify

从插件市场安装时，Kivio 会从固定的官方版本准备组件，注册 MCP，并把 `shopify`、`shopify-dev-mcp`、`ucp` 安装到插件的运行目录。插件启用后，Kivio 终端可使用这些命令。

在「设置 → 插件 → MCP」展开 Shopify 并点「测试连接」。使用 CLI 前按官方说明检查本机依赖和登录状态。

工作流按当前技能目录中的官方 Skill 执行。安装包保留上游的 Claude 专属 Skill Hook，Kivio 加载技能时忽略该 Hook。官方脚本的使用数据选项见下方文档。

[官方文档](https://shopify.dev/docs/api/ai-toolkit)
