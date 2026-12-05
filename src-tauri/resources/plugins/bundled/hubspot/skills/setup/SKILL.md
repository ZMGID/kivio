---
name: setup
description: "配置 HubSpot 官方组件，检查连接与授权。"
---

# 配置 HubSpot

安装会注册 CRM 远程 MCP 和 Developer 本地 MCP，并提供 `hubspot`、`hs`。在 HubSpot 的 Development → MCP Connectors 创建连接器，登记 `http://localhost:3336/oauth/callback`，再在 MCP 设置填写 Client ID 和 Client Secret 并授权；Agent CLI 和开发 CLI 分别使用 `hubspot auth login` 和 `hs account auth` 关联账号。

[官方文档](https://developers.hubspot.com/ai-tools/mcp)
