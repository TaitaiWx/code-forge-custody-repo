# forged

Forge 是面向内部团队的自托管代码平台，提供 Git 仓库、代码评审、CI 和包管理。默认使用 SQLite，也支持 PostgreSQL。React 前端与 Rust 服务端独立构建，本仓库自举发布时要求两个制品来自同一提交。

---

## 功能

- **代码托管**:Git over HTTP+SSH、Git LFS、PR + 行级 review(批量提交、suggestion、讨论解决)、
  分支保护(必需 approve 数 / CODEOWNERS / 讨论已解决 / 过期 approve 失效)、标签保护、自动合并、合并队列、
  Issue + 看板、Wiki、Release、Tag、Fork + 跨 fork PR、Compare、Blame、文件历史、代码搜索、
  Star/Watch、Webhook(重试 + 死信,Slack/钉钉/飞书格式)、commit 签名验证、Org + 子组、
  GitHub 组织批量导入、codeload 兼容的源码 tarball(pnpm/npm 依赖直接可用)。
- **CI/CD**:兼容 GitHub Actions YAML 子集(也支持 `.forge/workflow.yaml`)、Docker/exec 执行、
  矩阵、`needs`、service 容器、手动 job、部署审批、[Docker、Kubernetes、Shell、SSH 和 Cocoon 执行器](docs/user-guide-03.md#跨平台执行器)、缓存、制品、加密 secrets、
  日志 SSE 流式、定时调度、硬超时，以及依赖和静态扫描报告与合并门槛。
- **包仓库**:Docker(OCI)、npm、Maven、PyPI。
- **系统管理**:运行时统计、磁盘 top-N、CI 队列、实时日志、备份(定时/加密/异地镜像/完整性校验)、
  回收站、配额、审计日志(CSV + file/syslog/webhook 推送)、阈值告警、维护模式、Prometheus `/metrics`、
  OpenTelemetry。
- **安全**:仓库密钥推送保护与历史扫描、Argon2id、WebAuthn 通行密钥、TOTP 2FA + 恢复码、全站强制 2FA、OIDC / SAML 身份绑定、LDAP、
  SSH key、PAT、GPG key、CSRF、限速。
- **AI(内置,OpenAI 兼容端点,默认 DeepSeek)**:PR review(可自动)、卡住 PR 催办、风险文件分析、
  流水线失败诊断(可自动)、代码解释、commit message 生成、仓库问答、语义搜索,以及 JSON-RPC 2.0 MCP server。
- **前端**采用 React 19、Vite、Minerva Design 和 CSS Modules，统一使用深色主题，支持中英文及移动端布局。

---

## 快速开始

已有团队实例可直接跳到[日常使用](#日常使用)。首次安装可在项目根目录通过 Docker Compose 启动 SQLite 实例。

```bash
docker compose up -d --build --wait
```

打开 [本机工作台](http://127.0.0.1:8080) 完成管理员设置。源码开发也可用 `make run` 启动。PostgreSQL 安装可以连接已有实例，也可以用 Compose 启动配套数据库。每个 Forge 实例使用一个数据库。
[PostgreSQL 安装](docs/deploy-01.md#docker-compose) · [SQLite 迁移到 PostgreSQL](docs/deploy-01.md#sqlite-迁移到-postgresql)

Compose 和 systemd 安装默认用独立 Runner 执行 CI 作业。 [启动独立 Runner](docs/user-guide-03.md#启动独立-runner)

systemd、反向代理和其余部署参数见 [部署文档](docs/deploy-01.md)。

## 日常使用

1. 登录工作台，在「设置 → SSH keys」添加公钥。选择个人或群组空间，新建仓库并勾选初始化 README。已有本地项目请选择空仓库，用 `git remote add forge <克隆地址>` 关联。
2. 从仓库页复制 SSH 克隆地址，替换下例中的示例地址。首次连接请核对 SSH 指纹。使用 HTTPS 时以个人访问令牌作为密码。

```bash
git clone ssh://git@forge.example.com:2222/acme/game.git
cd game
git switch -c docs/getting-started
printf '\n构建步骤见流水线配置。\n' >> README.md
git add README.md
git commit -m "补充构建说明"
git push -u origin HEAD
```

3. 在「合并请求」从工作分支向默认分支创建 PR，查看文件差异、邀请评审。目标分支启用合并队列时，加入队列并等待候选提交验证通过。
4. 在「流水线」按提交找到运行记录，点选作业查看日志和制品。部署需要单独配置发布流程。推送到 GitHub 只会触发 GitHub 侧已配置的工作流。

### 接入 CI

先[注册独立 Runner](docs/user-guide-03.md#启动独立-runner)。将下列文件保存为 `.forge/workflow.yaml`，把 `linux` 换成已注册的标签，提交并推送。Runner 已检出本次提交的源码。

```yaml
name: Repository check
on: [push, pull_request, workflow_dispatch]
jobs:
  check:
    runs-on: [self-hosted, linux]
    image: docker.io/library/alpine:3.24
    steps:
      - run: test -s README.md
```

大型素材用 `git lfs track --lockable "*.uasset"` 跟踪，一起提交 `.gitattributes`。在作业中与 `steps` 同级设置 `lfs: ["Content/**"]`，只下载指定目录的素材。[文件锁和断点续传](docs/user-guide-03.md#大型素材)

### 终端与 Codex

在 Forge 源码根目录执行 `make forge` 生成用户 CLI。以下示例在提示时输入个人令牌。先从流水线列表取 ID，再从作业列表取日志所需的作业 ID。

```bash
./forge auth login --host https://forge.example.com --user alice
./forge auth whoami
./forge pr list acme/game
./forge ci status acme/game --ref main
./forge ci jobs acme/game 27
./forge ci logs acme/game 81 --follow
```

仓库内提供 [Forge Skill](.agents/skills/forge/SKILL.md)。在 Codex 中可直接输入「$forge 查看当前仓库 main 最近一次失败的流水线，定位失败作业和原因」。

## 文档

| 文档 | 内容 |
|---|---|
| [deploy-01.md](docs/deploy-01.md) | 安装、配置、升级和存储 |
| [operate-02.md](docs/operate-02.md) | 备份恢复、监控、故障排查和上线验收 |
| [user-guide-03.md](docs/user-guide-03.md) | 仓库、PR、CI、Runner 和包仓库 |
| [api-04.md](docs/api-04.md) | REST API、Webhook、审计和 MCP |

运行时:`/api/docs`(OpenAPI 浏览器)、`/metrics`、`/readyz`。

---

## 仓库布局

| 目录 | 内容 |
|---|---|
| `backend/apps/forged/` | 服务端和管理 CLI，包含 Web API、Git、CI 调度、安装和备份恢复 |
| `backend/apps/forge/` | 用户 CLI（`make forge`），用于登录、仓库、PR、CI 和批量导入 |
| `backend/apps/forged-runner/` | 独立 CI 执行器（`make runner`）及服务端复用的作业执行逻辑 |
| `backend/apps/forged-agent/` | Linux CI 主机的部署、回滚与故障恢复（`make agent`） |
| `backend/crates/` | 按数据库、Git、备份和对象存储拆分的共享实现 |
| `resources/` | OpenAPI 文档和安装模板 |
| `web/` | React + Vite 前端和 `web/e2e/` 端到端验收。`web/dist/` 可部署至静态服务器或 CDN |
| `deploy/` | 发行包安装、PostgreSQL 初始化、代理样板和监控配置 |
| `.github/` | CI 工作流和发行包自动化 |
| `backend/tests/` | 系统验收和性能测试 |
| `docs/` | 部署 / 运维 / 用户 / API 文档 |

容易混淆的几点:

- `backend/apps/forged/` 是默认构建的源码。根目录的 `./forged` 是构建产物。
- `make web` 生成 `web/dist/`，`make backend` 构建 Rust。`make build` 同时生成两份独立产物。
- SQLite 和 PostgreSQL 的首版基线均为 `0001_initial_schema.sql`。新增迁移时，在两种数据库的目录中使用相同的版本号和描述，文件名格式为 `版本号_变更用途.sql`。 [迁移目录](backend/crates/forged-store/migrations)
- Rust 持久化代码在 `backend/crates/forged-store/`，通过 SQLx 在两种数据库上使用 `$N` 绑定参数。
---

## 交付与验收

| 用途 | 入口 |
|---|---|
| 安装和发布 | [`install.sh`](deploy/install.sh) 校验并安装发行包。 [`build-assets.sh`](.github/release/build-assets.sh) 生成发行包和校验清单。 |
| 升级与回滚 | [`fetch-previous-binary.sh`](.github/release/fetch-previous-binary.sh) 为 CI 下载并校验上一稳定版。 [`test-install-and-upgrade.sh`](backend/tests/acceptance/test-install-and-upgrade.sh) 验证安装、数据升级和回滚。 |
| 功能验收 | `make cli-smoke` 检查管理 CLI，`make scenarios` 检查仓库流程。独立 Runner 使用 [`test-runner.py`](backend/tests/acceptance/test-runner.py) 验收。 |
| 存储和恢复演练 | [`test-shared-storage.py`](backend/tests/acceptance/test-shared-storage.py) 验证双实例、共享存储和故障切换。 [`test-litestream-recovery.sh`](backend/tests/acceptance/test-litestream-recovery.sh) 验证 SQLite 持续复制与恢复。 |
| 性能测试 | [`backend/tests/performance/`](backend/tests/performance) 覆盖 API、并发 Git 推送，以及 Git、PR 和 CI 的混合负载。 |

## 开发

```bash
make run-api                                 # Rust 开发服务，监听 :8080
make dev                                     # 另一个终端启动 Vite，/api 代理到 :8080

make test                                    # Rust 工作区测试
make migration-test                          # SQLite 迁移和双数据库迁移版本校验
cd web && pnpm build                         # 前端类型检查 + 构建
make ci-local                                # Rust 检查、依赖审计、测试、集成、场景和 CLI 冒烟
```

- `make vuln` 和 `make ci-local` 使用 `cargo-audit`，可通过 `cargo install cargo-audit --locked` 安装。
- CI 和发布流程构建 Rust 二进制。有已发布的稳定版时，CI 使用该版本创建测试数据，验证升级和回滚。
- **PostgreSQL 迁移回归**由 CI 提供测试数据库。手动运行 `make migration-postgres-test` 时，用 `FORGED_TEST_POSTGRES_URL` 指向尚未安装 `citext` 的可丢弃数据库。数据库账号需要创建 schema 和 `citext` 扩展的权限。
- **Web 端到端验收**使用 Node.js 24。浏览器用例通过 `puppeteer-core` 驱动已安装的 Chrome，HTTP 用例用 Supertest 请求实际运行的 Forge 服务。可用 `FORGED_TEST_CHROME_PATH` 指定 Chromium 路径，设 `FORGED_TEST_HEADED=1` 可显示浏览器窗口。

  CI 用 `forged init` 和 `forged serve` 先部署两个隔离实例，再运行同一套 SQLite 和 PostgreSQL 验收。本地可按 [CI 的部署配置](.github/workflows/ci.yml) 启动同样的环境。每次运行使用新的数据目录和数据库空间，因为测试会通过真实 API 写入数据。

  在 `web/` 安装锁定依赖后执行 `pnpm test:e2e`。用 `FORGED_TEST_BASE_URL` 指向主实例，用 `FORGED_TEST_RATE_LIMIT_URL` 指向独立的限流实例，用 `FORGED_TEST_ADMIN_PASSWORD` 传入两台实例的测试管理员 `admin` 密码。通行密钥场景需要主实例的 `FORGED_PUBLIC_URL` 与浏览器访问地址一致。
- 压测入口为 `make benchmark`、`make stress-git` 和 `backend/tests/performance/mixed.py`。 [运维手册](docs/operate-02.md)
