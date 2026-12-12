#!/usr/bin/env bash
# 部署 website/ 到原生 Caddy 静态站点目录（先清理旧文件再解压，避免残留退役文件）。详见 DEPLOY.md。
set -euo pipefail

KIVIO_DEPLOY_HOST="${KIVIO_DEPLOY_HOST:-root@kivio-desktop.xyz}"
KIVIO_DEPLOY_PORT="${KIVIO_DEPLOY_PORT:-22}"
KIVIO_DEPLOY_KEY="${KIVIO_DEPLOY_KEY:-}"
DEST="${KIVIO_DEPLOY_DEST:-/var/www/kivio-desktop}"
SRC="$(cd "$(dirname "$0")" && pwd)"

SSH_OPTS=(-p "$KIVIO_DEPLOY_PORT" -o BatchMode=yes -o StrictHostKeyChecking=accept-new)
if [[ -n "$KIVIO_DEPLOY_KEY" ]]; then
  SSH_OPTS+=(-i "$KIVIO_DEPLOY_KEY" -o IdentitiesOnly=yes)
fi

# 原子清理并上传（排除部署说明、风格规范与脚本本身，不发到公开静态目录）
COPYFILE_DISABLE=1 tar czf - -C "$SRC" \
  --exclude=deploy.sh --exclude=DEPLOY.md --exclude=STYLE.md . \
  | ssh "${SSH_OPTS[@]}" "$KIVIO_DEPLOY_HOST" \
      "mkdir -p '$DEST' && find '$DEST' -mindepth 1 -delete && tar xzf - -C '$DEST' && chmod -R a+rX '$DEST' && echo '已全量更新：'$DEST"

echo "完成 → https://kivio-desktop.xyz"
