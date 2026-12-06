---
name: setup
description: "配置 Asana 官方组件，检查连接与授权。"
---

# 配置 Asana

在 Asana 开发者后台创建 MCP OAuth 应用，并登记回调 `http://localhost:3334/oauth/callback`。在 MCP 设置填入 Client ID 和 Client Secret，再点「OAuth 授权」。CLI `asana-cli` 使用独立的 `ASANA_ACCESS_TOKEN`。 [Asana CLI](https://developers.asana.com/docs/asana-cli)

[官方文档](https://developers.asana.com/docs/connecting-mcp-clients-to-asanas-v2-server)
