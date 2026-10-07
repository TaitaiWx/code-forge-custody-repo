# 部署 forged / Deploying forged

forged 是单二进制(Go + 内嵌 React),不依赖外部数据库或 Redis。
**5 分钟内能装好**,任何 Linux/macOS amd64+arm64 机器都能跑。

forged is a single binary (Go + embedded React) with no external dependencies.
Installs in 5 minutes on any Linux/macOS host (amd64 or arm64).

---

## 5 分钟快速开始 / 5-min quickstart

### A. 一行装好(推荐 — Linux 服务器)

```bash
curl -fsSL https://github.com/fengwenxuan/forged/releases/latest/download/install.sh | sudo bash
sudo systemctl start forged
# 浏览器开 http://<your-host>:8080 完成首次设置(创建 admin)
```

脚本会:1) 探测 OS+arch 2) 下载对应二进制 3) `forged self-test` 验证能跑
4) `forged install` 创建系统用户、装到 /usr/local/bin、写 systemd unit、enable 开机自启。

### B. 已有二进制,手工装(适合气隙网络)

```bash
# 1. 上传二进制
scp forged-v0.1.0-linux-amd64 root@server:/tmp/forged
ssh root@server

# 2. 验证能跑
chmod +x /tmp/forged && /tmp/forged self-test    # 5 秒输出 ✓ 即可

# 3. 一键装 systemd
/tmp/forged install --yes
systemctl start forged
```

### C. Docker(本地试用 / 容器化部署)

```bash
git clone https://github.com/fengwenxuan/forged.git
cd forged/platform
docker compose build      # 多阶段构建,~3 分钟
docker compose up -d
# 浏览器开 http://localhost:8080
```

数据持久化在 `forged-data` 命名卷里。备份 tarball 自动每 24h 一个,保留 7 个。

### D. 编译源码(开发者)

```bash
git clone https://github.com/fengwenxuan/forged.git
cd forged/platform
make build               # web + backend
./forged self-test       # 验证
./forged init            # 创建第一个 admin (CLI 提示密码)
./forged serve --data-dir=./_data
```

需要:Go 1.26、Node 20、pnpm。`make` 跑完产出单个 `./forged` 二进制。

### 老的 docker compose 方式(同上 C 选项,不另列):

```bash
git clone https://example.com/forged.git && cd forged/platform

# 构建镜像并初始化(交互输入 admin 密码):
docker compose build
docker compose run --rm forged init -admin admin -email admin@example.com

# 启动:
docker compose up -d

# 查看日志:
docker compose logs -f forged
```

服务监听:
- HTTP / Web UI / Smart-HTTP git → `:8080`
- SSH (git) → `:2222`

数据全部在 `forged-data` 卷里(默认挂在 docker volume,可改成 bind mount)。
备份 tarball 在 `/data/backups/` 下,每 24h 自动生成,保留 7 个。

升级:
```bash
git pull
docker compose build
docker compose up -d
```
迁移会自动应用(numbered SQL migrations)。

---

## 选项 B:systemd(裸金属/VM)

适合已经有运维流程的团队、需要更细粒度的资源控制、不想跑 Docker。

```bash
# 1. 二进制
sudo install -m 0755 forged /usr/local/bin/forged

# 2. 用户与目录
sudo useradd -r -s /usr/sbin/nologin -d /var/lib/forged forged
sudo install -d -o forged -g forged /var/lib/forged

# 3. 初始化(以 forged 用户身份)
sudo -u forged /usr/local/bin/forged init \
  -data-dir /var/lib/forged \
  -admin admin \
  -email admin@example.com

# 4. systemd unit
sudo install -m 0644 deploy/forged.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now forged

# 5. 验证
curl http://127.0.0.1:8080/api/health
sudo systemctl status forged
```

环境变量可以通过 `/etc/default/forged` 覆盖:
```
# /etc/default/forged
FORGED_HTTP_ADDR=:8080
FORGED_SSH_ADDR=:2222
# Externally-visible base URL — set this if forged is behind a reverse proxy.
# Without it, clone URLs and email links will contain 127.0.0.1:8080.
FORGED_PUBLIC_URL=https://forge.example.com
FORGED_SSH_PUBLIC_HOST=forge.example.com:2222
FORGED_BACKUP_SCHEDULE_HOURS=24
FORGED_BACKUP_RETAIN=7
FORGED_SMTP_HOST=smtp.example.com
FORGED_SMTP_PORT=587
FORGED_SMTP_USERNAME=noreply@example.com
FORGED_SMTP_PASSWORD=...
FORGED_SMTP_FROM=forge@example.com
FORGED_SMTP_TLS=true
FORGED_AI_BASE_URL=https://api.deepseek.com/v1
FORGED_AI_API_KEY=sk-...
FORGED_AI_MODEL=deepseek-chat
```

---

## 反向代理(强烈推荐)

forged 的 HTTP 服务自身**不做 TLS**。生产环境务必套一层反向代理来:
1. 终结 HTTPS(Let's Encrypt)
2. 限制 `/metrics` 只对内网开放
3. 提高 git push 的 body size 上限

样板配置见 `deploy/Caddyfile.example` 和 `deploy/nginx.conf.example`。

Caddy 是首选(自动 HTTPS、配置最少):
```
forge.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

### ⚠️ 反向代理后必须设置 `FORGED_PUBLIC_URL`

否则 clone URL、邮件链接、OIDC 回调地址里仍然会出现 `http://127.0.0.1:8080`,
**team member 拿到的链接没法用**(这是 99% 的「装好了但用不起来」根因)。

```
# /etc/default/forged
FORGED_PUBLIC_URL=https://forge.example.com
FORGED_SSH_PUBLIC_HOST=forge.example.com   # 可选,默认从 PUBLIC_URL host + SSH 端口推导
```

或者(不想配 env)让反向代理传 `X-Forwarded-Proto` + `X-Forwarded-Host` 给 forged
(Caddy 默认就会传;nginx 见样板)。两个都生效时 `FORGED_PUBLIC_URL` 优先。

设好之后:
- `git clone` 的 URL 显示 `https://forge.example.com/owner/repo.git`(而不是 `127.0.0.1:8080`)
- 密码重置 / 邮箱验证邮件里的链接是公开 URL
- OIDC 回调地址自动用公开 URL(不需要在 IdP 里配 `127.0.0.1`)

---

## 数据目录布局

```
<data-dir>/
├── forged.db              # SQLite (WAL 模式)
├── forged.db-wal          # WAL 日志
├── repos/<owner>/<name>.git/   # 裸 git 仓库
├── ci-cache/              # CI 临时工作目录
├── artifacts/             # CI artifacts
├── release-assets/        # Release 附件
├── backups/forged-*.tar.gz   # 自动备份
├── ssh_host_ed25519       # SSH host key (持久化,换机时务必拷过来)
└── .internal_token        # 内部 token (备份/恢复时必须保留,否则旧的 CI secrets 解密会失败)
```

---

## 备份与恢复

**自动备份**(默认开启):
- 启动后每 `FORGED_BACKUP_SCHEDULE_HOURS` 小时打一次 tarball
- 自动保留最近 `FORGED_BACKUP_RETAIN` 份,旧的删掉
- 也可以在 `/admin/system → Backups` 手动「立即创建」
- 每个 backup 都有 SHA-256 完整性校验(管理面板里勾「Verify integrity」)

**离线备份命令**(不依赖运行中的实例):
```bash
forged backup /backup/forged-$(date +%F).tar.gz
```

**恢复**:
```bash
sudo systemctl stop forged
forged restore /backup/forged-2026-04-30.tar.gz
sudo systemctl start forged
```

> 重要:`.internal_token` 必须随备份一起恢复,否则之前加密的 CI secrets 会解密失败。
> 自动备份已经包含它,手动备份请确保 `tar` 没有 exclude 它。

---

## 监控

`/metrics` 暴露 Prometheus 文本格式的指标:

```
# HELP forged_uptime_seconds Process uptime in seconds.
# TYPE forged_uptime_seconds gauge
forged_uptime_seconds 12345

forged_http_requests_total{class="2xx"} 4823
forged_http_requests_total{class="5xx"} 2

forged_http_duration_ms_bucket{le="100"} 4500
forged_http_duration_ms_bucket{le="+Inf"} 4825

forged_ci_workers 2
forged_ci_queue_depth 0

forged_users 12
forged_repos 38
forged_active_sessions 7
forged_webhook_deliveries_failed_total 1
```

**强烈建议**用反向代理把 `/metrics` 限制在内网(见 nginx 样板),
forged 自身不做 IP 过滤。

Grafana / Prometheus scrape config:
```yaml
- job_name: forged
  metrics_path: /metrics
  static_configs:
    - targets: ['127.0.0.1:8080']
```

---

## 升级

```bash
# Docker
docker compose pull && docker compose up -d

# systemd
sudo systemctl stop forged
sudo install -m 0755 forged /usr/local/bin/forged
sudo systemctl start forged
```

migrations 自动按版本号应用(`internal/store/migrations/NNNN_*.sql`)。
向后兼容:旧版迁移不会被回滚,只会前进。建议升级前先 `forged backup`。
