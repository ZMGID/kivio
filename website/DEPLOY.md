# 网站与 Kivio Link 部署说明

本目录（`website/`）是 Kivio 官网静态站（`https://kivio-desktop.xyz`），与 `Kivio Link` 零信任协同网关（`https://link.kivio-desktop.xyz`）共机部署在原生 Caddy 之下。

> 安全约定：版本库中**不写入任何真实服务器公网 IP 或私钥路径**；部署时通过本机环境变量或 `~/.ssh/config` 指定连接参数。

## 架构与站点拓扑

服务器运行原生 **Caddy**（systemd 服务 `caddy.service`），自动签发并续期 Let's Encrypt TLS 证书：

- **`kivio-desktop.xyz`**：Caddy 静态站点，根目录为 `/var/www/kivio-desktop`（`file_server` + `encode zstd gzip`）。
- **`www.kivio-desktop.xyz`**：`301` / `308` 永久重定向至 `https://kivio-desktop.xyz{uri}`。
- **`link.kivio-desktop.xyz`**：Caddy 反向代理至本机 `kivio-link.service`（`127.0.0.1:<kivio-link-port>`），承载 `Kivio Link` Web 控制台、Google / GitHub OAuth Device Flow 与多路复用反向隧道（`/api/v1/*`、`/oauth/*`、`/device`、`/t/*`）。

Caddy 配置路径：`/etc/caddy/Caddyfile`。

## 域名解析

- `@`（`kivio-desktop.xyz`）A 记录 → `<server-ip>`
- `www`（`www.kivio-desktop.xyz`）A 记录 → `<server-ip>`
- `link`（`link.kivio-desktop.xyz`）A 记录 → `<server-ip>`

## 同步生成文档

官网文档中的「插件与格式」和「工作流 Hooks」两篇由仓库规范自动生成：

- `docs/agents/kivio-plugin-format.md`
- `docs/agents/plugin-hooks.md`
- `docs/schemas/kivio-plugin.v1.schema.json`

发布前先在仓库根目录同步生成产物（不要直接手改那两篇生成段落）：

```bash
node scripts/sync-plugin-docs.mjs
```

## 部署官网静态站

`website/deploy.sh` 会打包 `website/`（自动排除 `deploy.sh`、`DEPLOY.md`、`STYLE.md`）并通过 SSH 解压到 `/var/www/kivio-desktop`，即时生效，Caddy 无需重启：

```bash
KIVIO_DEPLOY_HOST=root@<server-ip> \
KIVIO_DEPLOY_PORT=<ssh-port> \
KIVIO_DEPLOY_KEY=/path/to/ssh_private_key \
./website/deploy.sh
```

支持的可选环境变量：

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `KIVIO_DEPLOY_HOST` | `root@kivio-desktop.xyz` | SSH 目标主机（如 `root@<server-ip>`） |
| `KIVIO_DEPLOY_PORT` | `22` | SSH 端口 |
| `KIVIO_DEPLOY_KEY` | 空（走默认 SSH Agent / 配置） | 指定私钥文件路径（自动附加 `-o IdentitiesOnly=yes`） |
| `KIVIO_DEPLOY_DEST` | `/var/www/kivio-desktop` | 服务器上的 Caddy 静态站点根目录 |

> 注意：`deploy.sh` 采用 `tar` 增量覆盖上传并确保 `a+rX` 读取权限，**不会删除**服务器上已移除的历史文件；如需严格镜像清理，可使用 `rsync --delete` 并在服务器端确认 `caddy` 读取权限。
