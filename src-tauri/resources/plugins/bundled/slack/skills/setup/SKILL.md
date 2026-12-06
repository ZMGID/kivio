---
name: setup
description: "配置 Slack 官方组件，检查连接与授权。"
---

# 配置 Slack

安装会注册 Slack MCP 和原版 Slack Skills，并提供 `slack` CLI。MCP 要求已发布或工作区内部 Slack 应用，在 OAuth 应用配置中填入该应用的 Client ID 和 Client Secret。将 `http://localhost:3118/callback` 加到应用允许的重定向地址。CLI 用于 Slack 应用开发，可用 `slack login` 登录。 [官方 CLI](https://docs.slack.dev/tools/slack-cli/)

[官方文档](https://docs.slack.dev/ai/slack-mcp-server/)
