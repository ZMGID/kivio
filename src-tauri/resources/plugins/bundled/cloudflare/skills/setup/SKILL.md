---
name: setup
description: "检查 Cloudflare 官方插件在 Kivio 中的组件、MCP 连接与 CLI 可用性。"
---

# 配置 Cloudflare

从插件市场安装时，Kivio 会从固定的官方版本准备组件，注册 MCP，并把 `wrangler`、`cf`、`cloudflare` 安装到插件的运行目录。插件启用后，Kivio 终端可使用这些命令。

在「设置 → 插件 → MCP」展开 Cloudflare，点「授权」完成厂商账号登录，再用「测试连接」检查工具。CLI 登录按官方说明单独完成。

工作流按当前技能目录中的官方 Skill 执行。

[官方文档](https://developers.cloudflare.com/agents/model-context-protocol/cloudflare/servers-for-cloudflare/)
