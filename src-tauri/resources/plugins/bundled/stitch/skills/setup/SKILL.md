---
name: setup
description: "在 Kivio 配置 Google Stitch MCP，检查工具发现和只读项目访问；用于首次接入、换账号或连接排障。"
---

# 配置 Google Stitch

1. 查看当前工具列表是否已有 Google Stitch MCP。内置 Kivio Agent 可以通过 `kivio_inspect` 的 `mcp` 主题核对已启用的连接和 ID。已有连接时复用它。
2. 缺少连接时，请用户打开 [Stitch 设置](https://stitch.google.com/settings)，在 **API Keys** 下创建密钥。在 Kivio 的**设置 → 插件 → MCP → 添加 → 手动添加**中填写下列字段，然后启用服务器。使用外部 CLI 时，如果该 CLI 的工具列表里没有 Stitch，请用其原生 MCP 配置接入同一端点。

   | 字段 | 值 |
   | --- | --- |
   | 名称 | `Stitch` |
   | 传输方式 | `streamable_http`（远程） |
   | URL | `https://stitch.googleapis.com/mcp` |
   | 请求头 | `X-Goog-Api-Key=<Stitch API Key>` |

   密钥由用户直接填写在本机 MCP 配置界面。聊天回复、命令参数和项目文件中使用占位符。
3. 在 MCP 面板点击「测试连接」，或用 `kivio_configure` 的 `mcp_test` 动作检查当前配置的服务器 ID。连接测试只验证握手和工具发现。配置后在下一轮调用 `list_projects`，确认能读取当前账号的项目。成功返回空列表也表示读取成功。
4. `list_projects` 返回 401 或 403 时，请用户核对 Stitch 密钥和其账号权限。握手通过但项目查询被拒绝时，报告具体失败的步骤。

按用户任务从技能目录选用 Google 官方 Skill。Kivio 显示技能名时会加上 `stitch:` 插件前缀，例如官方的 `stitch::generate-design` 在目录中显示为 `stitch:stitch::generate-design`。当官方说明引用另一个 Skill 时，使用目录中的名称或 ID 加载，并保留原有相对资源路径。需要密钥的上游脚本应通过用户本机的安全输入运行。

[Google Stitch MCP 接入文档](https://stitch.google.com/docs/mcp/setup)
