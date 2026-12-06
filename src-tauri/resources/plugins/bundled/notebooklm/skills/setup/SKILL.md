---
name: setup
description: "配置 Google Gemini Notebook MCP 的 OAuth 授权并检查连接。"
---

# 配置 Google NotebookLM

从插件市场安装时，Kivio 会注册 `gemini-notebook-api`。使用个人 Google 账号在 Gemini Notebook 登录一次，再在 Google Cloud 项目中启用 Gemini Notebook API，配置 OAuth 同意屏幕并创建「桌面应用」OAuth 客户端。[打开 Gemini Notebook](https://notebook.google.com/) · [Google 授权指南](https://developers.google.com/notebook/docs/authentication)

在「设置 → 插件 → MCP」展开 `gemini-notebook-api`。在「OAuth 应用配置」中填入客户端 ID 和客户端密钥，保留预填的 `https://www.googleapis.com/auth/notebook` 权限范围。点击「OAuth 授权」，在浏览器中完成 Google 登录和授权。

用 `list_notebooks` 验证授权是否可用。若请求被拒绝，检查个人账号、Cloud 项目中的 API 启用状态和 OAuth 权限范围。具体可用操作以官方 MCP 当次返回的工具为准。[Google MCP 文档](https://developers.google.com/notebook/docs/mcp)
