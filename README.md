# forged

自托管代码平台，默认使用嵌入 React 前端的 Rust 服务端。数据库支持 SQLite 和 PostgreSQL，SQLite 为默认安装选项。
GitLab/Gitee 的轻量替代,定位 30–200 人团队、私有化部署、首选中文 UI、开箱即用。

---

## 功能

- **代码托管**:Git over HTTP+SSH、Git LFS、PR + 行级 review(批量提交、suggestion、讨论解决)、
  分支保护(必需 approve 数 / CODEOWNERS / 讨论已解决 / 过期 approve 失效)、标签保护、自动合并、合并队列、
  Issue + 看板、Wiki、Release、Tag、Fork + 跨 fork PR、Compare、Blame、文件历史、代码搜索、
  Star/Watch、Webhook(重试 + 死信,Slack/钉钉/飞书格式)、commit 签名验证、Org + 子组、
  GitHub 组织批量导入、codeload 兼容的源码 tarball(pnpm/npm 依赖直接可用)。
- **CI/CD**:兼容 GitHub Actions YAML 子集(也支持 `.forge/workflow.yaml`)、Docker/exec 执行、
  矩阵、`needs`、service 容器、手动 job、部署审批、独立 Docker Runner、缓存、制品、加密 secrets、
  日志 SSE 流式、定时调度、硬超时、依赖和静态扫描报告与合并门槛，以及可选的 Argo CD 同步与健康状态。
- **包仓库**:Docker(OCI)、npm、Maven、PyPI。
- **平台工程**:仓库内服务描述、服务目录、空仓库服务模板，以及流水线和部署记录入口。
- **系统管理**:运行时统计、磁盘 top-N、CI 队列、实时日志、备份(定时/加密/异地镜像/完整性校验)、
  回收站、配额、审计日志(CSV + file/syslog/webhook 推送)、阈值告警、维护模式、Prometheus `/metrics`、
  OpenTelemetry。
- **安全**:仓库密钥推送保护与历史扫描、Argon2id、WebAuthn 通行密钥、TOTP 2FA + 恢复码、全站强制 2FA、OIDC / SAML 身份绑定、LDAP、
  SSH key、PAT、GPG key、CSRF、限速。
- **AI(内置,OpenAI 兼容端点,默认 DeepSeek)**:PR review(可自动)、卡住 PR 催办、风险文件分析、
  流水线失败诊断(可自动)、代码解释、commit message 生成、仓库问答、语义搜索,以及 JSON-RPC 2.0 MCP server。
- **前端**:React 18 + Vite + Tailwind,深色/浅色主题,中文/English(默认中文),移动端适配。

---

## 快速开始

SQLite 安装内置数据库，适合本机或单机部署。

```bash
# Docker Compose 构建 Rust 服务端，启动后打开 http://127.0.0.1:8080 完成管理员设置
docker compose up -d --build --wait

# 从源码构建并启动本地实例
make run
```

PostgreSQL 安装可以连接已有实例，也可以用 Compose 启动配套数据库。每个 Forge 实例使用一个数据库。
[PostgreSQL 安装](docs/DEPLOY.md#d-docker-compose) · [SQLite 迁移到 PostgreSQL](docs/DEPLOY.md#5-可选postgresql-后端)

Compose 和 systemd 安装默认用独立 Runner 执行 CI 作业。 [启动独立 Runner](docs/USER_GUIDE.md#启动独立-runner)

systemd、反向代理和其余部署参数见 [部署文档](docs/DEPLOY.md)。

## 文档

| 文档 | 内容 |
|---|---|
| [docs/DEPLOY.md](docs/DEPLOY.md) | 安装、反向代理、配置参考、PostgreSQL、SQLite 容灾、从 GitHub 迁移 |
| [docs/OPERATE.md](docs/OPERATE.md) | 用户管理、备份恢复、监控告警、性能、故障排查、安全 |
| [docs/USER_GUIDE.md](docs/USER_GUIDE.md) | 开发者上手:仓库、PR、CI、包仓库 |
| [docs/API.md](docs/API.md) | REST API 速查、Webhook、MCP 接入 |
| [CHANGELOG.md](CHANGELOG.md) | 版本变更 |

运行时:`/api/docs`(OpenAPI 浏览器)、`/metrics`、`/readyz`。

---

## 仓库布局

| 目录 | 内容 |
|---|---|
| `backend/apps/forged/` | 服务端和管理 CLI，包含 Web API、Git、CI 调度、安装和备份恢复 |
| `backend/apps/forge/` | 用户 CLI（`make forge`），用于登录、仓库、PR、CI 和批量导入 |
| `backend/apps/forged-runner/` | 独立 CI 执行器（`make runner`）及服务端复用的作业执行逻辑 |
| `backend/crates/` | 按数据库、Git、备份和对象存储拆分的共享实现 |
| `backend/tools/` | Litestream 恢复演练使用的回环 S3 和 SFTP 工具 |
| `resources/` | 两种数据库的 SQL 迁移、OpenAPI 文档和安装模板 |
| `legacy/go/` | 用于兼容对照的旧 Go 服务端、测试和 Compose 配置 |
| `web/` | React + Vite 前端。`make build` 将 `web/dist/` 嵌入 Rust 服务端 |
| `deploy/` | systemd unit、nginx / Caddy 样板、Grafana 大盘、Prometheus 告警规则 |
| `docs/` | 部署 / 运维 / 用户 / API 文档 |
| `e2e/` | Playwright 端到端测试 |
| `scripts/` | 安装、发布、集成 / 场景 / CLI 冒烟测试、压测、Litestream 恢复演练 |

`legacy/go/internal/` 的 Go 兼容实现：

| 包 | 职责 |
|---|---|
| `store/` | SQLite 和 PostgreSQL 的兼容持久化层，共用 `resources/migrations/` |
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

- `backend/apps/forged/` 是默认构建的源码。根目录的 `./forged` 是构建产物。
- `make web` 生成 `web/dist/`。`make build` 把这份前端产物嵌入 Rust 服务端。`make go-build` 将旧 Go 的构建产物输出为 `./forged-go-compat`，并准备旧服务所需的前端和共享资源副本。
- 新增数据库迁移时，在 `resources/migrations/` 和它的 `postgres/` 子目录中维护同号文件。
  Postgres 版类型映射:`INTEGER→BIGINT`、`AUTOINCREMENT→BIGSERIAL`、`BLOB→BYTEA`、`REAL→DOUBLE PRECISION`、`COLLATE NOCASE→CITEXT`。
- Rust 持久化代码在 `backend/crates/forged-store/`，通过 SQLx 在两种数据库上使用 `$N` 绑定参数。
- Go 兼容层使用 `?` 占位符，PostgreSQL 连接层改写为 `$N`。取新 id 用 `insertID`
  (`INSERT ... RETURNING id`),不要用 `LastInsertId`;用 `ON CONFLICT ... DO UPDATE/NOTHING`,不要用
  `INSERT OR IGNORE`;时间在 Go 里格式化成定宽 RFC3339 文本,不要在 SQL 里用 `datetime()` / `strftime()`;
  全文搜索按方言分支(`store/search.go`);「先读后写」的计数器用 `UPDATE ... RETURNING` 或行锁。

---

## 开发

```bash
make dev                                     # 前端 dev server(/api 代理到 :8080)
make run                                     # 另一个终端启动 Rust 服务端

make test                                    # Rust 工作区测试
make migration-test                          # SQLite 迁移和双数据库迁移版本校验
cd web && pnpm build                         # 前端类型检查 + 构建
make ci-local                                # Rust 检查、依赖审计、测试、集成、场景和 CLI 冒烟
make go-ci-local                             # 历史 Go 兼容回归
```

- `make vuln` 和 `make ci-local` 使用 `cargo-audit`，可通过 `cargo install cargo-audit --locked` 安装。
- 默认 CI 和发布门槛构建 Rust。Go 源码兼容回归可在 GitHub Actions 手动运行 **Legacy Go compatibility**。发布升级演练使用已发布的历史二进制。
- **PostgreSQL 迁移回归**由 CI 提供测试数据库。手动运行 `make migration-postgres-test` 时，用 `FORGED_TEST_POSTGRES_URL` 指向尚未安装 `citext` 的可丢弃数据库。数据库账号需要创建 schema 和 `citext` 扩展的权限。
- **E2E（Playwright）** 每个 worker 启动独立的 Rust `forged`，使用 ID 仓库布局和内置 shell Runner。默认使用临时 SQLite，CI 也在 PostgreSQL 上运行同一套用例。手动验证 PostgreSQL 时，将 `FORGED_TEST_E2E_POSTGRES_URL` 指向已在 `public` 安装 `citext` 的独立测试数据库，测试账号须能创建 schema。可用 `make build` 生成 `./forged`，或通过 `FORGED_BIN` 指定已构建的 Rust 二进制。

  ```bash
  cd e2e && npm ci && npx playwright install chromium
  npm test              # 无头;npm run test:headed / test:ui / report
  ```

  新用例放 `e2e/tests/*.spec.ts`,使用 `./_fixture` 提供的 `forge.baseURL` 与预置的 admin 认证。
- **压测**:`make benchmark` / `make stress-git`,见 docs/OPERATE.md 第 4 节。
