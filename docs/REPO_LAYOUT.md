# 仓库目录结构 / Repo Layout

每个目录的作用、为什么存在、改动时该看哪里。新人第一周通读一遍可以省掉
80% 的"这玩意在哪"提问。

## 顶层

```
.
├── backend/             Go 服务端 — 编译产出 ./forged 二进制
├── web/                 React + Vite 前端 — 构建后内嵌进 forged
├── ai-service/          独立 Python AI 服务(可选 sidecar)
├── deploy/              生产部署模板(systemd / nginx / Caddy / Grafana)
├── docs/                操作文档(部署 / 运维 / API / 故障排查)
├── e2e/                 Playwright 端到端浏览器测试
├── scripts/             构建 + 发布 + 压测脚本
├── Makefile             顶层入口:make build / test / docker
├── Dockerfile           多阶段镜像构建(web → backend → 最终镜像)
├── docker-compose.yml   单机 docker 部署示例
├── .dockerignore        镜像构建上下文排除(node_modules、dist 等)
├── .gitignore           源码版本控制排除
├── README.md            项目说明 + 快速开始
├── CHANGELOG.md         发版记录 + 已知限制
└── LICENSE              许可证(待选 Apache-2.0 / AGPL / BSL)
```

---

## backend/ — Go 服务端

```
backend/
├── go.mod, go.sum       依赖锁定;module path 是 github.com/fengwenxuan/forged
├── cmd/forged/          main 包 — CLI 入口 + 子命令
└── internal/            所有业务实现(对外不可 import,Go 强制隔离)
```

### backend/cmd/forged/ — CLI 入口

唯一的 `package main`。`make build` 编译这个目录产出 `./forged` 二进制。

| 文件 | 作用 |
|---|---|
| `main.go` | 命令分派入口(`forged init/serve/user/repo/...`) |
| `servers.go` | `forged serve` — 起 HTTP + SSH + CI worker + 后台调度 |
| `admin.go` | `forged user/repo/audit` 等管理子命令 |
| `admin_quota.go` | `forged user quota <name> <size>` |
| `backup.go` | `forged backup` / `restore` |
| `doctor.go` | `forged doctor` 健康自检 |
| `install.go` | `forged install` Linux+systemd 一键安装 |
| `install_unit.service` | 上面 install 写入的 systemd unit 模板 |
| `password.go` | 终端 `getpass` 帮助函数 |
| `saml_replicate.go` | `forged saml-keygen` |
| `replicate.go` | `forged replicate`(生成 Litestream ≥ 0.5 配置并拉起 litestream) |

### backend/internal/ — 业务实现

按领域包,每个包独立可测,跨包只通过明确接口。

#### 核心数据 + HTTP + Git
| 包 | 一句话 |
|---|---|
| `store/` | 持久化层(SQLite via modernc,无 CGO);所有 DB 表的 CRUD + 编号迁移 `migrations/NNNN_*.sql` |
| `http/` | REST API + smart-HTTP git + SSE + 嵌入式 SPA;每个 API 文件按领域命名(`api_alerts.go`、`api_pr_advanced.go` 等) |
| `git/` | go-git 封装,做仓库 IO + 读操作(列文件、读 blob、tree 比对) |
| `ssh/` | SSH 服务器,接受 `git-receive-pack` / `git-upload-pack`(基于 gliderlabs/ssh) |

#### 认证 + 授权
| 包 | 一句话 |
|---|---|
| `auth/` | 登录、session、cookie、HTTP middleware(`Secure` flag 在反代后正确判定) |
| `oidc/` | OpenID Connect 客户端 + provider 注册表(Keycloak/Casdoor/Google 等) |
| `samlauth/` | SAML 2.0 SP 实现,基于 crewjam/saml |
| `ldap/` | LDAP 认证后端(可选,环境变量启用) |

#### CI/CD + 部署
| 包 | 一句话 |
|---|---|
| `ci/` | YAML workflow 解析 + Docker/exec runner + 矩阵展开 + 调度 + 审批门 + 日志流 |
| `events/` | webhook 派发(带重试 + 死信 + Slack/钉钉/飞书 transformer) |

#### 集成 + 通知
| 包 | 一句话 |
|---|---|
| `email/` | 极简 SMTP 客户端(STARTTLS / 隐式 TLS / TLS 1.2+) |
| `notify/` | 通知 + 邮件副作用统一入口(密码重置、PR 通知、邮箱验证) |
| `auditsink/` | 审计事件分流(file / syslog / webhook 三种 sink) |
| `importer/` | 外部仓库导入(任意 HTTPS git URL,30min 超时) |
| `mcp/` | Model Context Protocol server(JSON-RPC 2.0,给 AI 客户端调用) |
| `ai/` | OpenAI 兼容 LLM 客户端(默认 DeepSeek);PR review、commit msg、流水线诊断 |

#### 运维 + 可观测性
| 包 | 一句话 |
|---|---|
| `backup/` | 数据目录快照 + AES-GCM 加密(Argon2id KDF)+ 校验 + 清理 |
| `storage/` | 后台 housekeeping:integrity scrub、orphan GC、git-fsck 队列 |
| `sysinfo/` | 运行时 + 主机统计(/admin/system 面板用);Linux 走 /proc,macOS 用 runtime |
| `otel/` | OpenTelemetry tracing 集线(stdout / OTLP exporter) |
| `config/` | 环境变量解析(`FORGED_*`)+ 默认值 + 数据目录布局 |
| `version/` | build-time 版本字符串(ldflags 注入) |

#### 其他
| 包 | 一句话 |
|---|---|
| `registry/` | 包注册表 blob store(npm / docker-style) |
| `spdx/` | SPDX license 识别器(扫仓库 LICENSE 文件) |
| `web/` | `go:embed` 把 `dist/` 包进二进制;构建未跑时 fallback 到提示页 |

#### 数据库迁移
`store/migrations/NNNN_*.sql` — 编号顺序执行,跨版本不可逆改动按 round 命名。
最新到 `0019_alerts.sql`(threshold 告警表)。每加一张表 = 加一个 migration 文件,不修改老文件。

---

## web/ — React 前端

```
web/
├── package.json         pnpm 依赖
├── vite.config.ts       Vite 构建配置
├── tsconfig.json        TypeScript 严格模式
├── tailwind.config.js   Tailwind 配置(深色主题为主)
├── postcss.config.js
├── index.html           Vite 入口模板
├── src/
│   ├── main.tsx         React 渲染入口
│   ├── App.tsx          顶层路由(react-router)+ 登录守卫 + AdminGuard
│   ├── api.ts           所有后端 API 类型 + 调用封装(单文件,按命名空间分)
│   ├── i18n.tsx         双语 i18n(默认中文)
│   ├── theme.tsx        主题切换
│   ├── hooks.ts/        React hooks(全局状态 + 键盘快捷键)
│   ├── components/      可复用 UI(Diff、Markdown、Layout、Toast、CloneURLBox 等)
│   └── pages/           路由级页面(Repos、PullRequest、Pipelines、Admin、SSOAdmin、AlertsAdmin 等)
└── dist/                Vite 构建产物(gitignored,由 make web 生成)
```

构建产物路径:`web/dist/` → 被 `make web` 拷到 `backend/internal/web/dist/`,
然后 `go:embed` 把它编进二进制。**所以前端改了不重新 `make build`,后端跑的还是旧 UI**。

---

## ai-service/ — 独立 Python AI 服务

```
ai-service/
├── main.py              FastAPI 服务,3 个 POST 端点
├── requirements.txt     依赖锁定
└── README.md            部署说明
```

**为什么独立**:license 隔离(LLM SDK 可能 GPL/商业)+ 可独立迭代 + 资源隔离
(Go 主进程不应被 Python GIL / 大模型 OOM 拖死)。当前是一个早期版本,生产部署时
通常用 vLLM / Ollama 替代。

---

## deploy/ — 生产部署模板

```
deploy/
├── forged.service           systemd unit(forged install 自动落盘的版本)
├── nginx.conf.example       nginx 反代配置(TLS 终结 + WebSocket + git LFS)
├── Caddyfile.example        Caddy 配置(自动 ACME)
├── grafana-dashboard.json   Grafana 大盘(消费 /metrics)
└── prometheus-alerts.yml    Prometheus alert 规则示例
```

操作员拿这些直接改 hostname/path 就能用。

---

## docs/ — 操作文档

| 文件 | 受众 |
|---|---|
| `DEPLOY.md` | 第一次部署(Docker / systemd / 反代) |
| `OPERATE.md` | 日常运维(备份恢复、用户管理、性能调优、灾难恢复) |
| `API.md` | REST API 参考(也可以看 `/api/docs` OpenAPI 浏览器) |
| `MCP.md` | Model Context Protocol 集成指南 |
| `HA.md` | Litestream 高可用部署 |
| `PERFORMANCE.md` | 压测结果 + 调优建议 |
| `TROUBLESHOOTING.md` | 常见报错 + 诊断 |
| `USER_GUIDE.md` | 终端用户教程(创建仓库、PR 流程等) |
| `REPO_LAYOUT.md` | 本文件 |

---

## e2e/ — 端到端测试

```
e2e/
├── package.json         Playwright 依赖
├── playwright.config.ts 浏览器矩阵 + baseURL
├── tests/               .spec.ts 测试文件(每个用户旅程一个)
└── README.md            CI 集成示例
```

跑法:`cd e2e && npm ci && npm test`(需要本地 forged 跑在 :8080)。

---

## scripts/ — 构建/发布/压测

| 文件 | 用途 |
|---|---|
| `release.sh` | 跨平台交叉编译(linux/darwin × amd64/arm64),产出到 `dist/` |
| `install.sh` | curl 一行安装(下载 release 二进制 + systemd 启用) |
| `loadtest/api.js` | k6 API 压测脚本 |
| `loadtest/git_push.sh` | git push 并发压测 |
| `litestream-ha-test.sh` | Litestream file/S3/SFTP 复制→恢复端到端验证(见 docs/HA.md) |
| `litestream-fakes/` | 上面脚本在无 Docker 时用的本机 S3/SFTP 假服务(独立 go module) |

---

## 三件容易混淆的东西

1. **`backend/cmd/forged/`(源码)** vs **`./forged`(根目录二进制)**
   前者是 Go 主包源码,**必须** git 跟踪;后者是构建产物,gitignored。
   `.gitignore` 里写的是 `/forged`(锚定根),不是 `forged`(全局 glob)。

2. **`web/dist/`** vs **`backend/internal/web/dist/`**
   前者是 Vite 直接产出;`make web` 把它拷到后者,然后 Go 的 `go:embed`
   把后者打进二进制。**两个都 gitignored**,只保留 `.gitkeep`。

3. **`store/migrations/0001_init.sql`** 不是 round 命名
   早期 round 编号(round3、round5...)是开发节奏标签,**新加迁移直接用
   `00NN_<topic>.sql`**(参考 `0018_sso_providers.sql`、`0019_alerts.sql`)。
