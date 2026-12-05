---
name: setup
description: "配置 Google Workspace 官方组件，检查连接与授权。"
---

# 配置 Google Workspace

安装会准备 `gwscli`、其内置原版 Skill 和 9 个官方 MCP。在 Google Cloud 为个人使用创建允许 AI Agent 的桌面 OAuth 客户端，启用所需 API 和 MCP 服务，再给要使用的 MCP 服务填入 Client ID、Client Secret 与所需权限。CLI 认证流程见 `google-workspace:gwscli`。MCP 使用 Google 为不支持表单确认的客户端提供的 `v1self` 端点，People 使用 `v1`。需要交互确认的操作按官方 CLI 流程执行。 [官方 CLI](https://developers.google.com/workspace/guides/workspace-cli) · [v1self 接口说明](https://developers.google.com/workspace/guides/mcp-elicitation)

[官方文档](https://developers.google.com/workspace/guides/configure-mcp-servers/)
