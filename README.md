# forged

自托管代码平台 · 单二进制 · Go + 内嵌 React · 无 CGO · 默认 SQLite(可选 PostgreSQL)。
GitLab/Gitee 的轻量替代,定位 30–200 人团队、私有化部署、首选中文 UI、开箱即用。

---

## 功能

- **代码托管**:Git over HTTP+SSH、Git LFS、PR + 行级 review(批量提交、suggestion、讨论解决)、
  分支保护(必需 approve 数 / CODEOWNERS / 讨论已解决 / 过期 approve 失效)、流水线通过后自动合并、
  Issue + 看板、Wiki、Release、Tag、Fork + 跨 fork PR、Compare、Blame、文件历史、代码搜索、
  Star/Watch、Webhook(重试 + 死信,Slack/钉钉/飞书格式)、commit 签名验证、Org + 子组、
  GitHub 组织批量导入、codeload 兼容的源码 tarball(pnpm/npm 依赖直接可用)。
- **CI/CD**:兼容 GitHub Actions YAML 子集(也支持 `.forge/workflow.yaml`)、Docker/exec 执行、
  矩阵、`needs`、service 容器、手动 job、部署审批、外部 runner、缓存、artifacts、加密 secrets、
  日志 SSE 流式、定时调度、硬超时。
- **包仓库**:Docker(OCI)、npm、Maven、PyPI。
- **系统管理**:运行时统计、磁盘 top-N、CI 队列、实时日志、备份(定时/加密/异地镜像/完整性校验)、
  回收站、配额、审计日志(CSV + file/syslog/webhook 推送)、阈值告警、维护模式、Prometheus `/metrics`、
  OpenTelemetry。
- **账户安全**:Argon2id、TOTP 2FA + 恢复码、全站强制 2FA、OIDC / SAML / LDAP、SSH key、PAT、GPG key、
  CSRF、限速。
- **AI(内置,OpenAI 兼容端点,默认 DeepSeek)**:PR review(可自动)、卡住 PR 催办、风险文件分析、
  流水线失败诊断(可自动)、代码解释、commit message 生成、仓库问答、语义搜索,以及 JSON-RPC 2.0 MCP server。
- **前端**:React 18 + Vite + Tailwind,深色/浅色主题,中文/English(默认中文),移动端适配。

---

## 快速开始

```bash
# Docker
docker compose build
docker compose run --rm forged init -admin admin -email admin@example.com
docker compose up -d                  # http://localhost:8080,SSH :2222

# 二进制
make build                            # web + backend → ./forged
./forged serve --data-dir=./_data     # 首次打开浏览器完成设置;或先 ./forged init
```

生产部署(systemd、反向代理、`FORGED_PUBLIC_URL`、全部环境变量)见 [docs/DEPLOY.md](docs/DEPLOY.md)。

## 文档

| 文档 | 内容 |
|---|---|
| [docs/DEPLOY.md](docs/DEPLOY.md) | 安装、反向代理、配置参考、PostgreSQL、Litestream 高可用、从 GitHub 迁移 |
| [docs/OPERATE.md](docs/OPERATE.md) | 用户管理、备份恢复、监控告警、性能、故障排查、安全 |
| [docs/USER_GUIDE.md](docs/USER_GUIDE.md) | 开发者上手:仓库、PR、CI、包仓库 |
| [docs/API.md](docs/API.md) | REST API 速查、Webhook、MCP 接入 |
| [CHANGELOG.md](CHANGELOG.md) | 版本变更 |

运行时:`/api/docs`(OpenAPI 浏览器)、`/metrics`、`/readyz`。

---

## 仓库布局

| 目录 | 内容 |
|---|---|
| `backend/cmd/forged/` | 服务端 CLI 入口:`serve` / `init` / `user` / `repo` / `audit` / `backup` / `restore` / `doctor` / `install` / `replicate` / `saml-keygen` / `self-test` |
| `backend/cmd/forge/` | 面向用户的 `forge` CLI(`make forge`):auth / repo / pr / ci / import-org |
| `backend/internal/` | 业务实现,按领域分包(见下) |
| `web/` | React + Vite SPA;`make web` 构建后拷到 `backend/internal/web/dist/` 由 `go:embed` 打进二进制 |
| `deploy/` | systemd unit、nginx / Caddy 样板、Grafana 大盘、Prometheus 告警规则 |
| `docs/` | 部署 / 运维 / 用户 / API 文档 |
| `e2e/` | Playwright 端到端测试 |
| `scripts/` | 安装、发布、集成 / 场景 / CLI 冒烟测试、压测、Litestream HA 演练 |

`backend/internal/` 主要包:

| 包 | 职责 |
|---|---|
| `store/` | 持久化层(SQLite via modernc / Postgres via pgx);编号迁移 `migrations/NNNN_*.sql` 与 `migrations/postgres/NNNN_*.sql` |
| `http/` | REST API、Smart-HTTP git、LFS、SSE、registry 路由、内嵌 SPA |
| `git/`、`ssh/` | 仓库读写(go-git + git CLI)、SSH git 服务 |
| `auth/`、`oidc/`、`samlauth/`、`ldap/` | 登录、session、TOTP、SSO |
| `ci/` | workflow 解析、调度、Docker/exec 执行、runner 协议、Actions 兼容层 |
| `events/`、`notify/`、`email/`、`auditsink/` | Webhook 派发、通知与邮件、审计推送 |
| `ai/`、`mcp/` | OpenAI 兼容客户端与 AI 功能、MCP server |
| `registry/` | Docker / npm / Maven / PyPI 包存储 |
| `backup/`、`storage/` | 备份与加密、后台 GC / scrub / 保留策略 / 镜像 |
| `importer/` | 外部仓库与 GitHub 组织导入 |
| `config/`、`sysinfo/`、`otel/`、`version/`、`spdx/`、`web/` | 配置、运行时统计、追踪、版本、License 识别、`go:embed` |

容易混淆的几点:

- `backend/cmd/forged/` 是源码;根目录的 `./forged` 是构建产物(`.gitignore` 中是锚定的 `/forged`)。
- `web/dist/` 与 `backend/internal/web/dist/` 都是构建产物(gitignored,保留 `.gitkeep`)。前端改动后必须重新
  `make build`,否则二进制里还是旧 UI。
- 新增数据库迁移时,`migrations/` 与 `migrations/postgres/` **必须同时**加同号文件(`TestMigrations_PostgresParity` 会检查)。
  Postgres 版类型映射:`INTEGER→BIGINT`、`AUTOINCREMENT→BIGSERIAL`、`BLOB→BYTEA`、`REAL→DOUBLE PRECISION`、`COLLATE NOCASE→CITEXT`。
- store 层 SQL 一份跑两种引擎:统一写 `?` 占位符(Postgres 连接层自动改写为 `$N`);取新 id 用 `insertID`
  (`INSERT ... RETURNING id`),不要用 `LastInsertId`;用 `ON CONFLICT ... DO UPDATE/NOTHING`,不要用
  `INSERT OR IGNORE`;时间在 Go 里格式化成定宽 RFC3339 文本,不要在 SQL 里用 `datetime()` / `strftime()`;
  全文搜索按方言分支(`store/search.go`);「先读后写」的计数器用 `UPDATE ... RETURNING` 或行锁。

---

## 开发

```bash
make dev                                     # 前端 dev server(/api 代理到 :8080)
cd backend && go run ./cmd/forged serve --data-dir=/tmp/forged-dev   # 另一个终端

make test                                    # Go 单元测试
cd web && pnpm build                         # 前端类型检查 + 构建
make ci-local                                # 本地跑完整 CI:lint、vuln、迁移、单测、集成、场景、CLI 冒烟
```

- **Postgres 上跑 store 测试**(每个测试独立 schema,无需建库权限):
  `cd backend && FORGED_TEST_POSTGRES_URL='postgres://postgres@localhost:5432/forged_test?sslmode=disable' go test -race ./internal/store/...`
- **E2E(Playwright)**:测试会为每个 worker 启动独立的 `./forged` 实例(临时数据目录),所以先 `make build`:

  ```bash
  cd e2e && npm ci && npx playwright install chromium
  npm test              # 无头;npm run test:headed / test:ui / report
  ```

  新用例放 `e2e/tests/*.spec.ts`,使用 `./_fixture` 提供的 `forge.baseURL` 与预置的 admin 认证。
- **压测**:`make benchmark` / `make stress-git`,见 docs/OPERATE.md 第 4 节。
