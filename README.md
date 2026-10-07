# forged

自托管代码平台 · 单二进制 · Go + 内嵌 React · 无 CGO · SQLite 持久化。
GitLab/Gitee 的轻量替代,定位 30–200 人团队、私有化部署、首选中文 UI。

A self-hosted code platform shipped as a single Go binary with an embedded
React UI. SQLite, no CGO, no external services required. Aimed at 30–200
person teams that want a GitLab/Gitee alternative they can `apt install`.

---

## 功能 / Features

- **代码托管**:Git over HTTP+SSH、PR + inline review、Issue、Wiki、Release、
  Tag、Fork、Compare、Blame、文件历史、代码搜索 (FTS5)、Star/Watch、Webhook
  (带重试 + 死信)、分支保护、PR draft、commit 签名验证、Fork、Import
  (GitHub / 通用 git URL)、Org + namespace、仓库迁移、@提及通知。
- **CI/CD**:YAML workflow、Docker/exec runner、并行 worker、日志 SSE 流式、
  Job artifacts、AES-GCM 加密 secrets、Cancel/Retry、workflow_dispatch、
  定时调度、硬超时 (默认 60m,可配置 24h 上限)。
- **系统管理**:实时运行时统计、磁盘 top-N 仓库、CI 队列 + webhook + import
  状态、服务健康、日志 live tail、Backup 创建/列表/下载/Prune/计划任务/
  完整性校验、Maintenance toggle、Audit CSV、Active sessions、用户/Repo/
  Activity 分页。
- **账户安全**:Argon2id 密码、TOTP 2FA + 10 个一次性恢复码、密码重置、
  邮箱验证、SSH key、PAT、GPG key、CSRF (double-submit)、body size cap、
  HTTP timeouts、SQLite WAL+NORMAL+mmap。
- **AI(差异化)**:OpenAI-compatible 客户端 (默认 DeepSeek)、PR review、
  代码解释、commit message 生成、流水线诊断、卡住 PR 催办草稿、风险文件
  分析、JSON-RPC 2.0 MCP server。全部内置在单二进制里,无需额外 AI 服务。
- **前端**:React 18 + Vite + Tailwind、深色 / 浅色主题、中文 / English
  双语 (默认中文)、移动端响应式、Toast 通知。

---

## 快速开始 / Quick start

### Docker(推荐)

```bash
docker compose build
docker compose run --rm forged init -admin admin -email admin@example.com
docker compose up -d
open http://localhost:8080
```

### 二进制

```bash
make build              # 构建 web + backend → ./forged
./forged init           # 创建 admin
./forged serve          # 启动 (默认 :8080 HTTP, :2222 SSH)
```

### 开发

```bash
make dev                # web dev server (proxy /api → :8080)
# 另一个终端:
cd backend && go run ./cmd/forged serve --data-dir=/tmp/forged-dev
```

---

## 仓库布局 / Layout

| 目录 | 内容 |
|---|---|
| `backend/` | Go HTTP/SSH/CI server,产出 `forged` 二进制 |
| `web/` | React + Vite SPA,构建后内嵌进 `forged` |
| `deploy/` | Docker / systemd unit / Grafana dashboard |
| `docs/` | 部署 + 运维文档 |
| `e2e/` | Playwright 端到端测试 |
| `scripts/` | 构建 + 发布脚本 |

每个目录的详细说明 + 各 Go 包的职责 → [`docs/REPO_LAYOUT.md`](docs/REPO_LAYOUT.md)

## 文档 / Docs

- [DEPLOY.md](docs/DEPLOY.md) — Docker / systemd / 反向代理
- [OPERATE.md](docs/OPERATE.md) — 备份、恢复、用户管理、性能调优、灾难恢复
- `/api/docs` — OpenAPI 浏览器
- `/admin/system` — 实时系统面板
- `/metrics` — Prometheus 抓取端点

---

## 配置环境变量

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_DATA_DIR` | `.` | 数据目录 |
| `FORGED_HTTP_ADDR` | `:8080` | HTTP 监听 |
| `FORGED_SSH_ADDR`  | `:2222` | SSH 监听 |
| `FORGED_CI_DOCKER` | `true` | docker 找不到时自动 fallback exec |
| `FORGED_CI_WORKERS` | `2`  | 并发 CI worker 数 |
| `FORGED_BACKUP_SCHEDULE_HOURS` | `24` | 自动备份间隔,0=禁用 |
| `FORGED_BACKUP_RETAIN` | `7` | 保留最近 N 份,0=保留全部 |
| `FORGED_RATE_LIMIT_RPS` | `30` | 每客户端速率上限 |
| `FORGED_RATE_LIMIT_BURST` | `60` | 突发上限 |
| `FORGED_SMTP_HOST` 等 | — | SMTP 配置(支持密码重置/邮件通知) |
| `FORGED_AI_BASE_URL` 等 | — | OpenAI 兼容端点(支持 AI 功能) |

---

## 架构概览

```
forged binary
├── HTTP (chi)
│   ├── REST API (CSRF-protected, rate-limited)
│   ├── Smart-HTTP git (basic auth + token)
│   ├── SSE streams (CI logs, notifications)
│   └── Embedded SPA (React + Vite + Tailwind)
├── SSH (gliderlabs)
│   └── git-upload-pack / git-receive-pack
├── CI engine (Docker or exec)
├── Webhook dispatcher (retry + backoff)
├── Backup scheduler
└── SQLite (WAL + numbered migrations)
```

设计原则:
- **B-prime engineering**:成熟库做无差异部分(go-chi/go-git/Argon2/
  ProtonMail-go-crypto),自写差异化 (MCP/CSRF/CI engine/sysinfo)
- **单二进制**:`go:embed` 把 React dist 打进 binary,部署只有一个文件
- **无 CGO**:`modernc/sqlite` 纯 Go,可静态链接、跨平台交叉编译
- **Numbered SQL migrations**:`internal/store/migrations/NNNN_*.sql`
- **三层权限**:Owner → Org role → Collaborator,统一在 `CanRead/CanWrite`

---

## 开发

```bash
# 后端测试 (~70 个用例)
cd backend && go test ./...

# 前端类型检查 + 构建
cd web && pnpm build
```
