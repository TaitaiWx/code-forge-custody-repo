# 部署 forged

Forge 提供内嵌 React 前端的 Rust 单二进制，默认使用 SQLite，也可接入 PostgreSQL。原生发行包覆盖 Linux 和 macOS 的 amd64、arm64。本文覆盖安装、反向代理、配置参考、数据库、SQLite 容灾和 GitHub 迁移。日常运维见 [OPERATE.md](OPERATE.md)。

- [1. 安装](#1-安装)
- [2. 反向代理与 FORGED_PUBLIC_URL](#2-反向代理与-forged_public_url)
- [3. 配置参考(环境变量)](#3-配置参考环境变量)
- [4. 数据目录布局](#4-数据目录布局)
- [5. 可选:PostgreSQL 后端](#5-可选postgresql-后端)
- [6. SQLite 容灾与 Litestream 持续复制](#6-sqlite-容灾与-litestream-持续复制)
- [7. 从 GitHub 迁移](#7-从-github-迁移)

---

## 1. 安装

服务监听:HTTP / Web UI / Smart-HTTP git → `:8080`;SSH git → `:2222`。
首次直接运行 Rust 二进制时用 `forged serve --migrate` 建库，随后在浏览器完成管理员设置。也可用 `forged init` 从 CLI 建立管理员。

原生安装需要 Git 2.29 或更高版本及 curl。Compose 镜像已包含两项依赖。

### A. 安装已发布的二进制

```bash
# 从当前工作目录运行安装脚本；内部镜像可设 FORGED_BASE_URL，固定版本可设 FORGED_VERSION。
sudo bash ./scripts/install.sh
sudo systemctl start forged
```

`scripts/install.sh` 默认使用最新标签的 `SHA256SUMS-rust`，校验二进制的 SHA-256 后检查版本。固定 `FORGED_VERSION` 安装早期标签时，如果该标签只有 Go 制品，或只提供 Linux Rust 制品而当前系统是 macOS，脚本会使用旧标签的 `SHA256SUMS`。可以用 `FORGED_RUNTIME=rust`、`go` 或 `auto` 指定选择方式。

Linux 上以 root 运行时会安装 systemd 服务，默认 HTTP 只监听 `127.0.0.1:8080`。远程首次设置可用 SSH 端口转发。普通用户在 Linux 和 macOS 可直接运行 `bash ./scripts/install.sh`，再按脚本输出的本地启动命令启动。可用 `FORGED_INSTALL_BIN_DIR` 指定二进制目录，用 `FORGED_COMPONENT=forge` 或 `FORGED_COMPONENT=forged-runner` 安装相应组件。

Linux Rust 二进制在 Debian 12 构建，需要兼容的 glibc 和 OpenSSL 3。macOS 二进制在 macOS 15 上构建并自检，OpenSSL 静态链接进发行包。升级既有安装前先停服务并备份，数据库使用当前安装的 SQLite 或 PostgreSQL 配置。

### B. 手工装二进制(气隙网络)

```bash
# 先在下载目录校验 SHA256SUMS-rust。
scp forged-rust-<ver>-linux-amd64 root@server:/tmp/forged
ssh root@server
chmod +x /tmp/forged && /tmp/forged self-test   # 启动并检查临时 SQLite 实例
/tmp/forged install --yes                        # 可选 --data-dir / --user / --binary
systemctl start forged
```

### C. 手工 systemd(已有运维流程 / 需要细粒度控制)

```bash
sudo install -m 0755 forged /usr/local/bin/forged
sudo useradd -r -s /usr/sbin/nologin -d /var/lib/forged forged
sudo install -d -o forged -g forged /var/lib/forged
sudo -u forged /usr/local/bin/forged --data-dir /var/lib/forged init --admin admin --email admin@example.com
sudo install -m 0644 deploy/forged.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now forged
curl http://127.0.0.1:8080/api/health
```

`deploy/forged.service` 已带 `ProtectSystem=strict` 等加固项,环境变量放 `/etc/default/forged`
(unit 里 `EnvironmentFile=-/etc/default/forged`)。若 `/readyz` 报 `git_cli: fail`,
在 unit 里补 `Environment=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`。

### D. Docker Compose

基础 Compose 文件默认构建 Rust 镜像 `forged:rust-local`。SQLite 是默认安装方式，数据保存在项目的 `forged-data` 卷。

```bash
docker compose up -d --build --wait
# 打开 http://127.0.0.1:8080 完成管理员设置
```

在全新部署中也可以启动打包好的 PostgreSQL：

```bash
# 首次生成配置时使用权限为 0600 的独立文件，重启和升级复用这份配置。
(set -C; umask 077; printf 'FORGED_POSTGRES_PASSWORD=%s\nFORGED_POSTGRES_ADMIN_PASSWORD=%s\n' \
  "$(openssl rand -hex 24)" "$(openssl rand -hex 24)" > .env.postgres.local)
docker compose --env-file .env.postgres.local -f docker-compose.yml -f docker-compose.postgres.yml up -d --build --wait
```

PostgreSQL 使用独立的 `postgres-data` 卷和 Compose 内部网络。Forge 使用普通数据库角色，超级用户密码仅提供给数据库容器。
使用已有数据库时，只需基本 Compose 文件，
在本地环境文件中设置 `FORGED_DB_DRIVER=postgres` 和 `FORGED_DATABASE_URL`。两种模式都可以在首次启动前
用对应 Compose 命令的 `run --rm forged init --admin admin --email admin@example.com` 创建管理员。
同一台机器并行试用两种模式时，用 `-p` 区分数据卷，并通过 `FORGED_HTTP_PUBLISH`、`FORGED_SSH_PUBLISH`
设为不同的宿主端口。两种 Compose 安装和 systemd 样板默认把 CI 作业交给独立 Runner。首次注册前，流水线会等待匹配的 Runner。可信的自托管实例可同时设置 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=false` 和 `FORGED_CI_LOCAL_RUNNER_DIR=/data/ci-runner`，在容器内使用 shell 执行作业。 [启动独立 Runner](USER_GUIDE.md#启动独立-runner)

已有容器切换到 Rust 前，使用原来的 Compose 项目参数读取当前 Forge 进程的 UID/GID，并记录原镜像标签或摘要。

```bash
docker compose exec -T forged sh -c 'printf "FORGED_CONTAINER_USER=%s:%s\n" "$(id -u)" "$(id -g)"'
```

将输出保存到该项目的 Compose 环境文件。切换时沿用原项目名、卷和数据库配置，并按[升级](#升级)章节停写备份。Rust 镜像默认用户为 `10001:10001`，设置 `FORGED_CONTAINER_USER` 后会沿用已有数据卷的非 root 身份。启动迁移前会检查数据目录，以及当前已存在的 Git 仓库和推送日志目录是否可写。

使用 Go 版做兼容演练时，将 `FORGED_IMAGE` 设为已发布的原镜像，再执行 `docker compose -f docker-compose.yml -f legacy/go/docker-compose.yml up --no-build`。PostgreSQL 部署继续附加对应的数据库配置。

### E. 源码构建

需要 Git 2.29 或更高版本、curl、Rust 1.94.1 或更高版本、OpenSSL 开发库、libclang、Node 24 和 pnpm 11。合并队列需要 Git 2.38 或更高版本。

```bash
make build                 # React 前端 + Rust 服务端 → ./forged
./forged self-test          # 使用临时 SQLite 数据库启动并检查应用
make run                   # 数据在 ./_data，首次启动打开浏览器完成设置
```

`make forge` 和 `make runner` 分别构建 Rust 用户 CLI 和 Runner。`make run` 启动时应用数据库迁移，数据库类型使用当前安装配置。自托管开发实例可用 `FORGED_CI_LOCAL_RUNNER_DIR=./_data/runner make run` 启用本机执行。Go 兼容源码在 `legacy/go/`，可用 `make go-build` 生成 `./forged-go-compat`。直接在旧 Go 模块中使用 Go 工具前，从仓库根目录运行 `make go-assets`，准备嵌入所需的共享资源。

`make release` 在当前平台生成三个 Rust 发行包和 `SHA256SUMS-rust`，输出到 `dist/`。macOS 打包需要包含静态库的 OpenSSL 3，可通过 `OPENSSL_DIR` 指定。新标签只发布 Rust 制品，涵盖 Linux 和 macOS 各两个架构。已有 Go 发行包按原标签保留，兼容演练可从源码构建现有 Go 入口。

### Rust 工作区

`backend/` 是独立 Cargo 工作区。使用 Rust 1.94.1 或更新版本、OpenSSL 开发库及 libclang，执行
`make rust-build`，在 `backend/target/release/` 获取三个 Rust 二进制。该命令先构建现有 React 前端，再将静态资源嵌入 `forged`。自定义 OpenSSL 安装路径可通过 `OPENSSL_DIR` 指定。 [OpenSSL 构建依赖](https://docs.rs/openssl/latest/openssl/#building)

| 目录 | 职责 |
| --- | --- |
| `backend/apps/forge` | 连接现有 HTTP API 的用户 CLI |
| `backend/apps/forged-runner` | 独立 Runner 命令，及 Docker 与宿主 shell 共用的工作流执行器 |
| `backend/apps/forged` | 管理 CLI、账户接口、Git HTTP 与 SSH、LFS、CI 调度及合并队列、扫描报告与依赖复扫、外部 Runner 协议、Webhook 和 React 静态资源 |
| `backend/crates/forged-store` | SQLite、PostgreSQL、数据库版本、账户凭据、流水线和任务租约、合并队列及扫描报告、离线导入 |
| `resources/` | SQLite 和 PostgreSQL 迁移、OpenAPI 文档、安装时嵌入的 systemd 模板 |
| `backend/crates/forged-git` | Git 子进程与推送钩子、合并候选与引用日志、仓库路径和离线副本验证 |
| `backend/crates/forged-backup` | 数据归档、加密和 PostgreSQL 转储 |
| `backend/crates/forged-objectstore` | AWS 凭证链、S3 对象读取与分片上传 |

#### Rust 应用与容器验收

`forged serve` 启动包含网页、Git HTTP、Git SSH、CI 和 Runner 协议的 Rust 服务。HTTP 和 SSH 分别读取 `FORGED_HTTP_ADDR`、`FORGED_SSH_ADDR`，可用 `--no-ssh` 关闭 SSH。首次初始化可运行 `forged --data-dir /var/lib/forged serve --migrate`。升级时可先备份，再在维护窗口运行 `forged --data-dir /var/lib/forged schema migrate`，之后用 `serve` 启动。

无人值守安装可通过 `forged init --password-stdin` 从部署密钥或受限文件读取首个管理员的密码。SQLite 和 PostgreSQL 都沿用该安装入口。建号完成后，重复初始化会报错，已有管理员和内部密钥会保留。发现格式无效的 `.internal_token` 时会中止初始化并保留文件。

```sh
forged --data-dir /var/lib/forged init --admin admin --email admin@example.com \
  --password-stdin < /run/secrets/forged_admin_password
```

SQLite 验收使用独立 Compose 项目和新数据卷。默认 HTTP 为 8080，SSH 为 2222。如果同机已有 Forge，使用其他 `FORGED_HTTP_PUBLISH`、`FORGED_SSH_PUBLISH`，并设置 `FORGED_PUBLIC_URL` 和 `FORGED_SSH_PUBLIC_HOST` 为浏览器和 Git 客户端可访问的地址。

```sh
FORGED_DB_DRIVER=sqlite docker compose -p forged-rust up -d --build --wait
```

验收内置 PostgreSQL 时，先配置下面两项口令，再启动独立项目。Git、Wiki、备份和本地制品仍在 Forge 数据卷中。

```sh
export FORGED_POSTGRES_PASSWORD=$(openssl rand -hex 32)
export FORGED_POSTGRES_ADMIN_PASSWORD=$(openssl rand -hex 32)
docker compose -p forged-rust-pg -f docker-compose.yml -f docker-compose.postgres.yml up -d --build --wait
```

Rust 镜像默认执行 `serve --migrate`，数据库可写后进入原有首装页面。固定使用早期 Rust 镜像时，可附加 `-f docker-compose.rust.yml` 为旧镜像传入相同的启动参数。

新标签的容器发布使用签名的 `ghcr.io/<owner>/forged-rust:<tag>`，覆盖 `linux/amd64` 和 `linux/arm64`。两个平台镜像分别通过 `forged self-test` 后才进入发布。使用已发布镜像时，把 `FORGED_IMAGE` 设置为该镜像标签，并将 Compose 命令中的 `--build` 换成 `--no-build --pull always`。旧 `forged` 容器仓库的标签保留给既有部署和回滚。

`serve` 的 `/readyz` 检查数据库写入能力、Git 与 curl、数据目录及 Git 推送日志目录。仍需在目标环境验收业务流程再替换生产实例。 [生产拓扑验收](OPERATE.md#生产拓扑验收)

仓库协作按 Issue、标签与里程碑、看板、表情回应拆分。HTTP 接口位于 `backend/apps/forged/src/http/issues/`，数据库操作位于 `backend/crates/forged-store/src/issues/`。通知和仓库关注有各自的模块。

Rust 版 `forged` 的 `schema status` 只查询现有版本，`schema migrate` 显式应用项目内的同一套 SQL。
已有安装升级前先备份。离线 `migrate-db` 读取已更新的 SQLite，导入空的 PostgreSQL schema。
迁移 `0073` 根据现有仓库和账号重建全站搜索索引。升级共享数据库前先停止旧版 Go 服务，确保新旧索引写入逻辑不会同时运行。`migrate-db` 在导入 PostgreSQL 时也会根据目标库中已导入的数据重建该索引。
迁移 `0074` 约束新建和改名时的账号及组织名称，大小写不同的同名操作也会冲突。已有名称随升级和离线数据库导入保留。
Rust 的 `backup` 和 `restore` 在维护窗口运行，先停止 Forge、镜像同步与其他写入进程。备份保留 Git 推送日志和待发布仓库，排除临时克隆与接收目录。
PostgreSQL 连接串配置多个直连地址时，Rust 服务会在当前节点不再满足读写要求后寻找新节点。单个地址可指向集群的可写主库入口。

空库可先运行 `forged schema migrate`，再运行 `forged serve`，通过原有 React 首装页面创建第一个管理员。两种数据库沿用同一套 SQL 版本、会话和个人访问令牌格式。

这两个服务入口支持本地密码、LDAP、OIDC、SAML、通行密钥和 TOTP 登录、个人资料与密码管理、会话撤销、个人访问令牌、二次验证设置和恢复码。Rust 支持密码重置邮件、注册验证邮件、主动发送邮箱验证和签发链接的兑换。OIDC 和 SAML 身份可在原账户设置页绑定和解绑，可在管理后台配置提供方。用户可在原账户设置页登记与删除通行密钥，站点管理员可吊销指定用户的全部通行密钥和会话。部署在 HTTPS 代理后时，将 `FORGED_PUBLIC_URL` 设为浏览器访问的地址，并按需配置 `FORGED_TRUSTED_PROXY_CIDRS`。

站点管理员可在原管理页修改站点名称、公开注册、仓库默认私有、维护模式和全站双因素认证。Rust 将站点设置和审计事件一起提交到数据库。维护期间，管理员仍可通过本地密码和已设置的 TOTP 登录，退出维护模式。

Rust 的管理后台可按操作、操作者、目标和时间段查询审计事件，支持游标分页和按当前筛选导出 CSV。旧的 `/api/admin/audit.csv` 仍导出活动日志，Rust 以流式响应交付文件。

外部审计转发沿用 `/api/admin/audit-sinks` 和原有文件、UDP Syslog、HTTP(S) Webhook 配置。完整 Rust `serve` 在开放请求前接管审计投递。升级时先停掉旧 Forge 实例及审计投递进程，再启动 Rust。可用 `forged audit delivery` 查询当前归属，也可在停机窗口先执行以下命令切换归属。

```sh
backend/target/release/forged --data-dir /var/lib/forged audit delivery --engine rust --offline
```

切换后，新提交的审计事件与待投递记录一起写入数据库。Rust 对临时失败最多尝试五次，Webhooks 沿用 `X-Forged-Audit-Signature` 并附带 `X-Forged-Audit-Event-ID`，接收端可按事件 ID 去重。切换前的历史记录留在审计日志中。修改目的地或签名配置会清除该目的地尚未投递的记录，历史记录可从站点审计 API 查询。回切时在停机窗口执行 `audit delivery --engine go --offline`，已排队的 Rust 记录会保留，重新启用 Rust 后继续处理。

#### 仓库按 ID 存储

完整的 Rust `serve` 默认将新建、导入和派生仓库按 ID 分片存储。转移命名空间时，仓库 ID 和实际 Git 路径保持稳定。Git 和 Wiki 分别存放在 `<data-dir>/repos/.forged-repositories/<两位十六进制分片>/<ID>.git` 和同分片的 `<ID>.wiki.git`。路径设计参考了 [CodeYard 的存储布局](https://github.com/blurskye/CodeYard#storage)。

已有仓库沿用当前布局。与 Go 共用同一验收库和仓库卷时，Rust 使用迁移入口 `serve-git` 或 `serve-ci`，并在所有写入实例上沿用命名空间布局。这两个入口默认使用 `namespace`。在 Rust 专用数据卷上可设置 `FORGED_REPOSITORY_LAYOUT=id`。`repo stage-layout` 在停写窗口为按命名空间存储的仓库生成可校验的候选副本，默认写到 `<data-dir>/repositories/<分片>/<ID>.git`。每套独立数据库使用自己的仓库卷和候选目录。

```sh
backend/target/release/forged --data-dir /var/lib/forged repo layout --id 42
# 停止对仓库的写入后，复制并校验引用、HEAD 和 Git 对象。
backend/target/release/forged --data-dir /var/lib/forged repo stage-layout --id 42 --offline
```

在 Rust 专用数据卷上切换时，先做完整备份并停止所有 Forge 实例、镜像同步与外部 Git 写入。`repo activate-layout` 校验当前 Git 和 Wiki 的对象，再在同一文件系统内移动活动目录。`repo layout --verify-objects` 输出活动路径和候选目录的校验结果。

```sh
backend/target/release/forged --data-dir /var/lib/forged repo activate-layout --id 42 --offline
backend/target/release/forged --data-dir /var/lib/forged repo layout --id 42 --verify-objects
# 在停写窗口返回当前的命名空间路径，保留切换后的 Git 与 Wiki 写入。
backend/target/release/forged --data-dir /var/lib/forged repo deactivate-layout --id 42 --offline
```

`.forged-layouts/<ID>.json` 记录活动位置和迁移状态，须与数据库、Git 及 Wiki 一起备份。中途退出时，保持停写并重跑同一条命令，或运行反向命令恢复到上一种布局。任一路径已被占用或 ID 标记异常时，命令会报错并保留文件供核对。新版 Go 服务检测到这些记录时会拒绝使用该数据卷。切回 Go 之前，须在 Rust 停写窗口把所有按 ID 存储的仓库恢复到命名空间路径，包括回收站中的仓库，并处理残留的迁移、创建或删除记录。

创建 ID 布局仓库时，先在数据库持久预留 ID，再发布 Git 目录和活动布局。后台在仓库锁内等待数据库确认中断请求的提交结果。元数据已经提交时完成记录清理，元数据未提交时把已写入的 Git 目录移入该分片的 `.orphaned`，保留对象供核对。配对恢复数据库和仓库卷时须一起恢复布局及发布记录。

Rust 备份在读取数据库快照和归档仓库目录期间暂停发布、转移和物理删除。创建、派生和转移遇到备份时可重试。导入保留已完成的克隆，最多等待 30 分钟再发布。备份跳过仍在准备的临时 Git 目录，并保留带有持久发布记录的暂存目录。备份开始时遇到正在提交的仓库操作，计划任务会稍后重试。

#### 只读服务

`serve-read` 可接到现有 SQLite 或 PostgreSQL，并使用现有会话、PAT 和 Git Basic 认证。
它提供 Git HTTP 克隆与拉取、仓库与文件浏览、PR 列表和详情、仓库比较及 PR 差异、源码归档、LFS 下载、CI 制品列表与按 ID 下载，以及发布附件下载。对象可来自本地卷或配置的 S3 桶。执行 `make web` 后再执行 `make rust-build`，可将原 React 构建产物内嵌到 Rust 二进制。

```sh
backend/target/release/forged --data-dir /var/lib/forged serve-read --http 127.0.0.1:8081
```

`serve-storage` 在上述读取能力之外启用 LFS 上传。它要求数据库版本与当前构建一致，并在发布对象前校验 SHA-256、仓库写权限、维护状态与组织配额。S3 使用现有的 `FORGED_S3_BUCKET`、`FORGED_S3_PREFIX`、`FORGED_S3_ENDPOINT` 及 AWS 凭证链。使用 HTTPS 反向代理时，将 `FORGED_PUBLIC_URL` 设为客户端访问的 HTTPS 地址，以生成正确的 LFS URL。

```sh
backend/target/release/forged --data-dir /var/lib/forged serve-storage --http 127.0.0.1:8081
backend/target/release/forged --data-dir /var/lib/forged migrate-objects --to=s3
```

对象迁移沿用下文的停写窗口。Rust 命令保留源文件，校验目标内容后再条件更新元数据。S3 已配置时，`--to=local` 可反向复制 LFS、CI 制品和发布附件。

`serve-git` 在 `serve-storage` 基础上启用认证后的 Git HTTP 推送，需要 Git 2.29 或更新版本。Rust 在发布引用前检查分支、标签、合并队列、组织审批、存储配额和秘密保护。检测到未知的自定义推送钩子、钩子配置或符号引用时会拒绝推送。

`serve-git` 和 `serve-ci` 支持创建、派生、转移和列出仓库，也可修改仓库设置、归档、删除和从回收站恢复。协作者、分支与标签保护、仓库秘密保护及 Wiki 页面沿用现有 React API。Wiki 继续以 Git 提交记录变更，新仓库名称为 Wiki 保留 `.wiki` 后缀。派生保留父仓库 ID、默认分支和私有状态，LFS 关联仍留在源仓库。

网页文件创建、编辑和删除会从当前分支提交生成候选，只改动指定路径，保留其余 Git 树条目和文件模式。写入会重新检查分支规则、组织审批、密钥保护和配额，随后以引用事务发布提交。Rust 支持标签列表、创建和删除。删除要求仓库管理员权限，按客户端看到的标签对象 ID 进行条件更新。网页文件和标签写入复用 Git 推送的按引用日志，后续流水线和 Webhook 使用原有处理入口。

Rust 已支持 Release 列表、详情、新建、修改和删除。附件原始内容可上传到本地卷或 S3，发布前校验标签权限和组织配额。存储进程会消费数据库中的附件删除记录，清理删除 Release 或中断上传留下的对象。

Rust 支持现有 React 的 Issue 列表、详情、创建、评论、关闭和重开。标签与里程碑、标签分配、看板及 Issue、PR 和评论表情回应沿用现有接口和数据库表。Issue 编号与新增记录一并提交，打开和关闭事件与对应数据变更一起进入 Webhook 队列。Issue 和 PR 模板读取自默认分支的固定提交。单个模板最多 1 MiB，Issue 列表最多 100 个模板或 8 MiB 正文。

Rust 支持仓库关注、通知列表、未读计数、标记已读和通知偏好。关注者可收到新建 PR 的站内通知。Issue 与 PR 评论中的提及会通知具备仓库读取权限的账户，配置 SMTP 后还会发送提及邮件。通知列表按当前仓库权限过滤。撤销私有仓库访问后，收件箱隐藏相关通知，未读计数随之更新。

Rust 支持仓库收藏和主题，也提供热门主题、按主题浏览和活动流。主题变更沿用仓库写权限，并与审计记录一起提交。公开活动流只显示当前可公开访问的仓库，按仓库查看活动时会检查当前读取权限。

Rust 的服务目录读取默认分支已提交的 `catalog-info.yaml`，显示注册状态、最近流水线和部署记录。仓库管理员可登记和注销服务，也可在空仓库初始化服务模板。初始化提交遵守分支保护、组织审批、秘密保护及存储配额，并使用已有引用日志触发后续处理。

空仓库的「创建 README 并初始化」也由 Rust 处理。API 可指定首个分支、文件名、内容和提交信息，通常使用仓库默认分支和 `README.md`。指定其他首分支时，Forge 会同步 Git HEAD 与数据库默认分支。若首个引用已发布且请求中断，Rust 通过引用日志恢复默认分支和后续索引，并遵循恢复时的组织审批规则。共用引用日志的 Go 和 Rust 服务均须升级到识别初始化记录的版本。SHA-256 仓库的引用日志由 Rust 消费。

Rust 支持新建 PR、关闭、重开、草稿、普通及行内评论、评审和讨论解决。同仓库及跨 fork PR 支持快进、压缩和变基合并。压缩和变基先在临时 Git 工作区生成候选，再按实际结果检查 CODEOWNERS、密钥保护和配额。跨 fork 合并会校验目标仓库内的审阅快照，并锁定 fork 原始分支至发布结束。变更目标提交的合并将合并元数据写入按引用日志，后续处理使用同一个事件 ID。目标提交已经等于合入结果时，继续使用 Git 回执记录合并。

Rust 默认禁止自定义合并驱动。自托管部署可在执行合并的服务及队列进程设置 `FORGED_GIT_MERGE_DRIVERS`，例如 `{"json":["/usr/local/bin/forge-json-merge","%O","%A","%B","%P"]}`，并由部署管理员在裸仓库配置 `merge.json.driver = /usr/local/bin/forge-json-merge %O %A %B %P`。驱动配置必须逐项匹配。程序使用绝对路径，`%O`、`%A`、`%B`、`%L` 和 `%P` 可作为独立参数。使用 Compose 时，程序须安装或以只读方式挂载到对应的容器路径。驱动在临时工作区以 Forge 服务账户执行，会接触仓库提交者提供的内容。部署者应只加入其信任的本机程序。超限候选、未批准的驱动和自定义 checkout filter 仍超出 Rust 合并支持范围。

同仓库及跨 fork PR 可启用和取消自动合并。Rust 后台会检查发起人权限、已固定的源提交，以及该提交已有的最新 CI 结果。源提交变化会取消旧请求。未固定源提交的历史请求会等待仓库写入者确认，流水线可以独立完成。混跑时，须一同升级 Go 服务，使两个执行器都按已确认的源提交处理。导入或刷新 fork 快照不会自动触发目标仓库的 CI。要求 fork 候选通过 CI 后才能合入时，为目标分支配置合并队列。

Rust 按字面分支名读取旧 Go PR。例如历史字段 `refs/heads/topic` 对应实际引用 `refs/heads/refs/heads/topic`。手动合并、自动合并、合并队列和 PR CI 都按实际分支核对提交与规则。

Rust 支持跨仓库 PR 创建和刷新。目标仓库存储独立的审阅快照。私有来源要求调用者有权写入来源及私有目标。旧快照会保留。

创建同仓库 PR、创建或刷新跨 fork PR 时，Rust 从目标分支的固定提交读取 CODEOWNERS，按 PR 的源变更为当前有目标仓库写权限的负责人发起评审请求。评审请求和站内通知随 PR 数据一起提交。刷新时保留已有评审决定，也会复用已有的自动评审请求。

同仓库 PR 的源分支行内建议可通过现有 API 应用。Rust 用建议块替换指定行，保留文件的 Git 模式，并在提交前检查分支规则、密钥保护和存储配额。SQLite 与 PostgreSQL 的 `0063` 迁移保存独立行内评论的审阅提交。应用带审阅提交的建议时，Rust 要求当前文件内容与该提交一致。旧评论没有提交信息时沿用按当前源分支行号应用的方式。跨 fork 建议由源仓库的写入者直接提交至 fork 分支。

`serve` 和 `serve-ci` 按目标分支顺序处理合并队列。同仓库和跨仓库候选都先固定 Git 提交，再从目标分支的固定基线读取工作流。CODEOWNERS 预览与队列候选使用同一套临时 Git 工作区生成逻辑。发布前重新检查提交、权限、审批、CODEOWNERS、秘密保护、存储配额及配置的扫描门禁。跨仓库发布同时锁定并核验 fork 的原始分支。队列沿用上述引用日志恢复合并结果。候选合并需要 Git 2.38 或更新版本。无法规划的验证工作流标记为失败并记录原因。

Rust 将同仓库 PR 的打开和重开操作与 CI 结果一起提交，工作流取自源分支的固定提交。工作流规划失败时，PR 仍可提交，流水线的验证日志记录失败原因。PR 与 CI 的迁移验收使用单一 Git 写入入口。

Rust 支持通用 HTTP(S) Smart Git URL 导入，也支持从 GitHub 组织或用户批量导入。源访问令牌只在当前进程中使用，经 HTTPS 发送。导入创建私有仓库，拒绝重定向。每个服务进程同时克隆最多 4 个仓库，单次克隆限时 30 分钟。SQLite 与 PostgreSQL 的 `0072` 迁移为导入队列保存目标名称预留和租约。进程异常退出后，租约到期的未完成任务标记为失败，可以重新提交。中断时可能保留 Git 暂存目录。

Rust 硬删除与 Rust、Go 的回收站清理共用仓库文件锁和同级的 `.forged-delete-<id>` 暂存目录。Git 和 Wiki 目录先移入暂存目录，数据库提交后才清理暂存文件。如果重启后仍有该目录，先按 `repository.json` 核对仓库 ID、路径和数据库状态，再在停写窗口恢复或清理。回收站恢复会检查活动 Git 路径，路径缺失或存在未处理的删除目录时返回错误。Rust 新建的裸仓库写入 `.forged-repo-id` 绑定仓库 ID。旧仓库仍可沿用原路径和原元数据。

Rust 转移保留仓库 ID。按命名空间存储的裸仓库和 Wiki 会移动到新命名空间，按 ID 存储只需更新数据库。跨工作区转移会检查目标配额、活动流水线和进行中的上传。旧仓库级 Runner 须重新注册，推送镜像转移时会暂停并清除凭据。转移会清除原 Webhook 地址与签名密钥，并结束队列中的投递。接收方可在新命名空间重新配置 Webhook。命名空间路径的移动中断时，先停用相关服务及后台写入，再按数据库当前的命名空间恢复目录。若路径存在冲突或标记不匹配，恢复会保留目录和记录供人工核对。

`serve-git` 和 `serve-ci` 提供推送镜像设置页所需的接口和后台同步。用 `FORGED_PUSH_MIRROR_ORIGINS` 指定允许的 Smart HTTP(S) 目标来源。Rust 读取已有镜像记录、加密凭据、共享文件锁和排队状态。两种数据库的 `0064` 迁移为镜像调度记录独立回执，避免同一引用日志反复触发镜像同步。同步复制分支、标签以及可达的 Git 对象。每次同步先核对目标端的原引用，写入后重新读取目标端验证结果。启用清理时，只删除镜像已记录且目标端尚未修改的引用。

```sh
backend/target/release/forged --data-dir /var/lib/forged repo recover-transfer --id 42 --offline
```

```sh
backend/target/release/forged --data-dir /var/lib/forged serve-git --http 127.0.0.1:8081
```

`serve-git` 和 `serve-ci` 加 `--ssh <ADDR>` 可同时提供 Git SSH。SSH 复用数据库中现有的用户公钥与 `<data-dir>/ssh_host_ed25519`。现有主机密钥须是仅所有者可访问的未加密私钥。缺少时会生成 OpenSSH 格式的 Ed25519 密钥。`/api/setup/ssh-fingerprint` 返回 Rust 正在使用的主机公钥和指纹。

Git SSH 支持克隆、拉取和推送，推送沿用 Git HTTP 的权限、保护规则及引用日志。账户设置沿用原有 SSH 公钥接口。旧客户端使用 RSA 公钥时需支持 RSA-SHA2 签名。

Rust 可使用 Go 版已登记的 OpenSSH 用户证书，也可在 SSH 密钥设置中登记证书公钥。Forge 以整张证书的指纹绑定账户。证书可指定 `git` 或 Forge 用户名为 principal，也可留空。支持 `source-address` 和匹配 Git 请求的 `force-command`，遇到其他关键选项时拒绝认证。FIDO 安全密钥证书须显式带有 `no-touch-required` 扩展。每次 Git 操作及推送策略检查都会重新确认登记状态和有效期。

```sh
backend/target/release/forged --data-dir /var/lib/forged serve-git --http 127.0.0.1:8081 --ssh 127.0.0.1:2223
```

与 Go 同机验收时使用不同的监听端口。SSH 每个进程最多接受 256 个连接和 64 个并发 Git 命令。单个命令运行上限为一小时，写入管道或 SSH 通道连续阻塞 60 秒时终止传输。

使用命名空间路径做迁移验收时，仓库管理使用独立数据副本，并由单一服务入口处理创建、导入、派生、转移、删除和初始化。Rust 能读取已有引用日志，恢复已提交的引用更新，写入活动记录，更新默认分支索引和仓库元数据，并为推送及同仓库 PR 更新排入流水线。启用新的 PR 写入入口前，先升级共享此日志的 Rust 后台进程，使其能读取带合并元数据的按引用记录。需要调度 CI 作业时使用 `serve-ci` 或完整的 `serve`。

`serve-ci` 在 `serve-git` 基础上启用外部 Runner 调度与 `/api/runners` 协议。Rust 处理支持的流水线依赖、矩阵作业、手动触发和环境审批，并用双凭据保护作业源码、固定版本工作流、变量、日志和状态更新。Runner 与 Go 共用工作区容量及 60 秒作业租约。仓库 CI 密钥沿用数据目录内现有 `.internal_token` 派生，按 `FORGED_CI_PROTECT_SECRETS` 检查保护分支和提交。

`serve-ci` 提供 Runner 的注册、列表和撤销，并支持在本地卷或 S3 上交付 CI 制品和工作流缓存。两种数据库使用 `0062` 记录正在发布的制品，以便回收中断上传留下的对象。使用旧数据库时先执行前文的 schema 迁移。将未声明 `self-hosted` 的作业也交给外部 Runner 时，Rust 和 Go 两端都配置 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=true`。

Rust `serve-ci` 支持用会话或个人访问令牌查找、上传和下载仓库级 CI 缓存。它沿用已有 SQLite 和 PostgreSQL 缓存记录与版本键，支持本地数据卷和 S3。仓库缓存单件上限为 5 GiB，工作流缓存单件上限为 512 MiB。启用 S3 时，上传会先写入系统临时目录再上传对象。迁移期间将仓库缓存写入与对象回收切到 Rust，以便在发布时校验当前权限，并使用相同的本地文件锁。

自托管安装可为 Rust 的 `serve-ci` 设置 `FORGED_CI_LOCAL_RUNNER_DIR`，并将 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER` 设为 `false`，启用本机执行。两种数据库均需应用 `0066`，已有 `0065` 的本机 Docker Runner 记录会随迁移保留。升级时，同一数据库的 Go 和 Rust 服务都需要使用支持 `0066` 的版本。服务进程通过仅监听回环地址的接口向内置执行器交付作业，沿用现有租约、工作区容量、密钥保护、日志、制品和缓存。普通作业按 `FORGED_CI_DOCKER` 进入本机 Docker 或宿主 shell 队列。有 `self-hosted` 标签的作业进入独立 Runner 队列。启用本机执行的实例采用 Rust 调度入口，各调度副本使用相同的执行方式。切换执行方式前先处理或取消原队列的作业。

每个节点使用自己的持久化工作目录，目录由 Forge 服务用户持有。`FORGED_CI_WORKERS` 控制本机并发。Docker 模式需要 Docker CLI 和可访问的 Docker 守护进程。作业容器通过 `FORGED_PUBLIC_URL` 访问 Forge，未设置时使用宿主网关和服务的 HTTP 端口。也可设置 `FORGED_CI_LOCAL_JOB_API_URL`，指定作业可达的地址。独立 Runner 的镜像和网络策略同样适用于本机 Docker 作业。

Rust Docker Runner 支持服务的健康检查参数。需要发布宿主端口的可信作业可使用 `FORGED_RUNNER_SERVICE_PORT_BIND`，独立 Runner 也可设置 `--service-port-bind`。此配置要求 `bridge` 模式、Docker Engine 28 和 Docker CLI 25 或更新版本、API 1.44 或更新版本及一个具体 IP，例如 `127.0.0.1`。外部 Runner 须注册到该仓库，内置 Docker Runner 可在可信自托管实例上启用。默认关闭，合并队列作业禁止发布端口。作业容器仍可通过服务名访问专用网络内的服务。 [Docker 端口发布](https://docs.docker.com/engine/network/port-publishing/) · [Docker 版本与 API 协商](https://docs.docker.com/reference/cli/docker/version/)

SQLite 和 PostgreSQL 都使用 `0077` 记录作业所需的服务能力。升级时先清空或取消旧 Docker 队列中的在途作业，再升级使用同一数据库的 Forge 服务及 Runner。使用健康检查或端口发布的工作流交给 Rust 的本机 Docker 或独立 Runner。Go Docker 兼容执行器保留基本服务容器，并在遇到 `options` 或 `ports` 时返回迁移提示。依赖其他 Docker 参数的旧工作流需要调整。

设置 `FORGED_CI_DOCKER=false` 时，宿主 shell 以 Forge 服务用户运行工作流，仅用于提交者可信的自托管实例。进程从宿主继承 `PATH`，使用作业自己的 `HOME` 和临时目录。所需的其他环境变量可在工作流或 CI 配置中声明。宿主 shell 作业跳过服务容器，合并队列作业交给独立 Runner。宿主 shell 使用单独的工作流缓存，新模式首次运行时重新填充缓存。

独立 Runner 的验收入口是 `scripts/runner-integration-test.py`。GitHub Actions 用同一批 Rust `forged` 和 `forged-runner` 构建产物分别验收 SQLite 和 PostgreSQL，覆盖私有源码、租约、服务重启、跨 fork 合并队列、依赖报告以及 Docker 和内置 shell 的缓存。演练要求 Linux 本地 Docker 网桥。指定 `FORGED_TEST_RUNNER_POSTGRES_URL` 时使用独立空库，省略时使用临时 SQLite。

顶层组织管理员可查看 CI 容量、存储用量和用量历史，并将用量历史导出为 CSV。站点管理员可更新组织的 CI 和存储限额。Rust 从当前配置的数据库读取统计，`serve-git` 和 `serve-ci` 在启动时及之后每小时尝试写入当日存储采样。SQLite 和 PostgreSQL 都按组织和 UTC 日期去重。

Rust 的网页可创建组织和子组、管理成员、更新组织策略及组级密钥保护和合并审批。成员及策略变更沿用共享 Git 卷按根组织 ID 建立的 `.forged-org-approvals` 文件锁。组织写入在事务中重新检查账号、凭据与角色，并记录审计。

扫描作业可用当前作业尝试的令牌上传 OSV-Scanner、Semgrep 或 SARIF 报告。仓库读者可查看依赖报告，SAST 报告需要仓库写权限。合并队列只接受候选流水线最新执行尝试的报告。设置 `FORGED_OSV_RESCAN_URL` 后，Rust 通过共享租约定期刷新依赖公告。URL 使用已经百分号编码的 HTTPS 批量查询地址，混用 Go 和 Rust 时两端填入相同地址与间隔。跨仓库合并队列的工作流须使用外部 Runner，合并候选作业不注入仓库密钥。

Rust 提供流水线列表、详情和作业日志，日志流支持用 `Last-Event-ID` 续接。仓库写入者可从流水线页面在默认分支创建初始工作流，也可触发、取消和重试流水线，并启动等待手动确认的作业。仓库管理员可管理 CI 密钥和环境、审批或拒绝部署。部署记录可由外部部署系统创建并回写状态。密钥接口仅返回名称、ID 和更新时间，密钥写入需要数据目录中的有效 `.internal_token`。

定时器从默认分支的固定提交读取工作流，经配置可在 24 小时内补跑最近一次错过的触发。定时触发与 Go 共用去重记录和检查点。S3 制品回收处理已生成的对象键，未完成的分片仍由上传中止和存储桶生命周期规则回收。

```sh
backend/target/release/forged --data-dir /var/lib/forged serve-ci --http 127.0.0.1:8081
```

Rust 服务通过现有流水线详情显示配置错误。手动触发会返回最后一条可运行的流水线 ID，只有失败记录时返回最后一条失败流水线的 ID。重试无法规划或无法读取的历史工作流时返回 HTTP 422，修正后可从新提交触发。定时工作流可识别触发时间但无法规划作业时，会为到期时刻记录一次失败。尚未启动的历史流水线无法验证工作流时，Rust 会结束该流水线并写入验证日志。作业引用的环境缺失、禁止当前分支或缺少必要审批时，调度器将原因写入作业日志。切换时由 Rust 处理推送日志和工作流调度。

Rust 服务端和 Runner 共用工作流定义、依赖校验和内置 Action 清单。支持旧工作流中的显式空值和布尔写法、YAML 锚点与别名、`<<` 合并，以及以列表或映射作为矩阵值。解析时限制 YAML 展开的深度和大小。已有步骤级 `if` 表达式可经 Rust 排队，Runner 在执行各步骤时根据上下文求值。Rust 会先读取合法 YAML 的触发条件，再规划符合事件的工作流。合并映射时保留环境变量和 Action 参数等字符串字段的标量原文。`runs-on` 列表保留带引号的数字标签，也兼容旧列表混入非字符串值的写法。矩阵展开兼容 Go 的进制整数、数字分组和日期写法，支持重新校验已有 Go 和 Rust 作业的矩阵键。显式数字时区使用固定格式，读取已有作业时校验日期、时刻和偏移后保留历史时区名称。混用 Go Runner 时，使用支持该格式的版本领取新作业。

PR 的 `paths` 和 `paths-ignore` 按 Git 路径原始字节匹配，支持中文和其他非 ASCII 文件名。只有事件类型和目标分支都满足条件且工作流声明了路径过滤时，Rust 才会计算固定提交之间的差异。同一个 PR 事件中的工作流共用这次差异读取。存在多个合并基点时，Rust 使用 Git 对这两个固定提交选出的基点。作业允许声明 `name`，依赖仍引用 YAML 中的作业 ID。Runner 选取和注册使用相同的 Unicode 标签归一化。Rust 服务与 Runner 支持 SHA-1 与 SHA-256 仓库的固定提交检出。SHA-256 作业只交给声明该能力的 Runner，领取和源码下载均走 Rust 服务。尚未升级的 Go 调度器使用独立数据库，避免领取 SHA-256 作业。

分支推送也支持 `paths` 和 `paths-ignore`。已有分支比较引用更新前后的提交，新建分支按新提交树中的路径筛选。标签只检查引用过滤。Rust 为可规划的工作流排队，为配置无效的工作流记录失败，两类结果都按引用日志和工作流去重。分支提交或 Git 数据暂时无法读取时保留引用日志，供后台重试。

Rust 的 Webhook 投递与 Go 共用数据库租约、重试状态和签名格式。Rust 只跟随同源重定向。仓库管理员可通过原有 React 控制台配置和删除 HTTP(S) Webhook，并兼容 `/hooks` 路径。有仓库写权限的用户可查看投递历史。配置变更与审计一并提交，审计只记录 Webhook ID、事件和转换器。后台发送前会检查投递租约及仓库归属。

对外多租户部署启用 `FORGED_WEBHOOK_PUBLIC_ONLY=true` 时，由 Rust 调度器负责投递。每次投递会校验并固定解析到的公网地址，使用直连。自托管的默认模式仍支持内部地址和代理配置。

秘密扫描审计写入共享数据库，并可由 Rust 外部审计投递服务消费。`serve-infrastructure`、`serve-read`、`serve-storage`、`serve-git` 和 `serve-ci` 是迁移入口，`/readyz` 返回 HTTP 503。完整 Rust 应用的验收入口为 `serve`。

### 升级

```bash
# systemd，默认 SQLite 数据目录
sudo systemctl stop forged
sudo -u forged forged backup --data-dir=/var/lib/forged /backup/pre-upgrade-$(date +%F).tar.gz
sudo install -m 0755 forged /usr/local/bin/forged
sudo -u forged /usr/local/bin/forged --data-dir /var/lib/forged schema migrate
sudo systemctl start forged
curl -fsS http://127.0.0.1:8080/readyz
```

PostgreSQL 安装运行这些管理命令时要载入与 Forge 服务相同的数据库连接配置。systemd 的 `EnvironmentFile` 只会给服务加载变量。

Compose 按相同顺序执行。停止 `forged` 服务后，用原有镜像执行 `docker compose run --rm forged backup /data/backups/pre-upgrade.tar.gz` 备份数据卷。准备好目标镜像后，用对应的 Compose 配置执行 `docker compose run --rm forged schema migrate`。从 Go 备份时，使用原 Go 镜像或兼容覆盖文件。
多实例升级时，在恢复 Git 写入前先升级全部接收推送的实例，使它们都能确认同一个共享卷上的待处理引用。
配置受保护标签前，同样需要确保所有接收 SSH 和 HTTP 推送的实例都运行支持此规则的版本。
旧 systemd 实例仅更换二进制时，`serve` 默认将作业交给匹配的独立 Runner。继续使用本机执行的实例需要设置 `FORGED_CI_LOCAL_RUNNER_DIR` 和 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=false`。
PostgreSQL 安装应在同一停写窗口内生成数据库备份，备份命令加 `--pg-dump`。需要加密时，为命令提供
`FORGED_BACKUP_PASSPHRASE` 或挂载口令文件并使用 `--encrypt --passphrase-file=FILE`。将备份复制到独立存储。
仓库名按命名空间忽略大小写判重。旧库存在重名时，升级会报告冲突的命名空间和仓库名并保留原数据。
先在备份副本上核对这些记录和对应 Git 目录，再处理冲突并重新启动升级。
保留原应用版本及对应快照，检查 `/readyz`、登录、仓库拉取、PR 和制品读取。配置 `serve --migrate` 时数据库迁移也可在启动时应用。
回退时先隔离升级后的数据，再用快照恢复数据库和原数据目录，最后用原版本启动。旧版本记录的附件路径可能依赖原数据目录位置。
回退会丢弃快照之后的写入。

升级演练使用 `FORGED_TEST_PREVIOUS_BINARY=/path/to/old/forged BINARY=/path/to/rust/forged ./scripts/integration-test.sh`。旧版本为 Go 时设置 `FORGED_TEST_PREVIOUS_RUNTIME=go`。发布验收会下载当前标签可达的上一已发布稳定版并核对 SHA-256，再由 Rust 候选版本升级旧数据。回滚时用 Rust 恢复升级前的数据库和文件快照，再启动原版本并核对原数据和升级后写入的隔离状态。
PostgreSQL 演练需要两个独立空库，分别通过 `FORGED_DATABASE_URL` 和 `FORGED_TEST_RESTORE_DATABASE_URL` 指定。
提供第三个空库 `FORGED_TEST_ENCRYPTED_RESTORE_DATABASE_URL` 可同时验证加密备份和恢复。

---

## 2. 反向代理与 FORGED_PUBLIC_URL

forged 自身**不做 TLS**。生产环境套一层反向代理来终结 HTTPS、限制 `/metrics` 只对内网开放、
放大 git push 的 body 上限。样板:`deploy/Caddyfile.example`、`deploy/nginx.conf.example`
(nginx 样板已含 `client_max_body_size 1024m`、`proxy_read_timeout 600s`、`/metrics` 内网 allow)。
nginx 样板的访问日志记录方法、路径、状态码和耗时，并省略可能携带 OIDC 授权码的查询参数和 Referer。

最简 Caddy:

```
forge.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

**反向代理后必须设置 `FORGED_PUBLIC_URL`**,否则 clone URL、邮件链接、OIDC/SAML 回调里会是
`http://127.0.0.1:8080`(这是「装好了但用不起来」的头号原因):

```
# /etc/default/forged
FORGED_PUBLIC_URL=https://forge.example.com
FORGED_SSH_PUBLIC_HOST=forge.example.com:2222   # 可选,默认取 PUBLIC_URL 的 host + SSH 端口
FORGED_TRUSTED_PROXY_CIDRS=127.0.0.1/32,::1/128  # 示例适用于代理与 Forge 同宿主机且直接连接
```

`FORGED_TRUSTED_PROXY_CIDRS` 填写 Forge 在连接上实际看到的反向代理地址，并包括转发链上受信任的代理。
Compose 中宿主机或其他容器经网桥访问时，使用对应代理的实际地址。只对这些地址接受 `X-Forwarded-*`，
代理也应按样板设置转发头。旧部署升级后，使用 HTTPS 终止代理的实例应新增此配置。
`FORGED_PUBLIC_URL` 优先用于构造外部链接。账户邮件和评论提及邮件缺省使用 `localhost` 和本机 HTTP 监听端口，其他链接缺省使用可信代理的协议与主机，再用请求自身的地址。

---

## 3. 配置参考(环境变量)

全部来自 `backend/apps/forged/src/config.rs` 等处的实际读取。`forged serve` 启动时会校验
(监听地址、端口、URL 格式、备份目标格式、LDAP CA 文件),所有错误一次列出。

### 基础

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_DATA_DIR` | `.` | 数据目录(所有子命令也可用 `--data-dir`,flag 优先) |
| `FORGED_HTTP_ADDR` | `:8080` | HTTP 监听 |
| `FORGED_SSH_ADDR` | `:2222` | SSH 监听 |
| `FORGED_PUBLIC_URL` | — | 对外 URL,见第 2 节 |
| `FORGED_TRUSTED_PROXY_CIDRS` | — | 逗号分隔的受信任代理 CIDR，见第 2 节 |
| `FORGED_PUSH_MIRROR_ORIGINS` | — | 逗号分隔的 Git 推送目标来源，例如 `https://forge-backup.example.com,https://git.example.net:8443`。留空关闭仓库推送镜像。 |
| `FORGED_SSH_PUBLIC_HOST` | 由 PUBLIC_URL 推导 | SSH clone URL 里的 host[:port] |
| `FORGED_RATE_LIMIT_RPS` / `_BURST` | `30` / `60` | 每个服务进程的应用 API 限速，突发额度至少为 1。匿名请求按客户端 IP 分桶，已登录用户按账号分桶并使用 4 倍额度，站点管理员豁免。 |
| `FORGED_DISABLE_RATE_LIMIT` | — | `1` 可在验收环境关闭应用 API 限速，登录保护保留。 |

通行密钥使用 `FORGED_PUBLIC_URL` 的 HTTPS 来源和主机名。例如 `https://forge.example.com`。反向代理需向 Forge 正确转发 HTTPS 协议，并按本节上方配置受信任代理。所有应用副本使用相同的访问地址和应用数据库。本机测试可设 `FORGED_PUBLIC_URL=http://localhost:8080`，并用同一个地址打开网页。更换主机名后需在新地址重新注册通行密钥。

Go 和 Rust 沿用同一套通行密钥数据表和凭据格式。一次 WebAuthn 登记或登录的开始与完成请求须送到同一种后端。补输 TOTP 的阶段沿用原数据库状态和浏览器绑定。Rust 下的部分兼容公钥算法在登记时要求浏览器返回 `none` 证明格式。迁移前应手动验收已有凭据、常用浏览器与硬件安全密钥。

### 数据库

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_DB_DRIVER` | `sqlite` | `sqlite` 或 `postgres` |
| `FORGED_DATABASE_URL` | — | `postgres://...`;只设此项且以 `postgres://` 开头即自动选 Postgres |

### CI

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_CI_DOCKER` | `true` | 本机作业默认使用 Docker。设为 `false` 使用宿主 shell |
| `FORGED_CI_REQUIRE_EXTERNAL_RUNNER` | Compose 和 systemd 为 `true`，直接运行 `serve` 且没有配置本机 Runner 目录时为 `true` | 启用后所有工作流作业交给注册的独立 Runner，服务进程只调度 |
| `FORGED_CI_LOCAL_RUNNER_DIR` | — | 启用 Rust 本机执行的节点专属持久目录。需要 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=false` |
| `FORGED_CI_LOCAL_JOB_API_URL` | 对外 URL 或本机可达地址 | 本机作业访问 Forge 制品、扫描报告等 API 的地址 |
| `FORGED_CI_PROTECT_SECRETS` | 沿用 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER` | 启用后只向符合分支保护要求的作业发放仓库级 CI 密钥。已有生产仓库需在升级前为发布分支启用 PR 审批、禁止强推和删除。 |
| `FORGED_CI_WORKERS` | `2` | 并发 CI worker 数(≥1) |
| `FORGED_OSV_RESCAN_URL` | — | 可信 OSV 服务的批量查询地址，例如 `https://osv.internal.example/v1/querybatch`。设置后开启依赖自动复扫 |
| `FORGED_OSV_RESCAN_INTERVAL` | `6h` | 同一依赖清单两次成功复扫的间隔，也作为合并门槛的结果有效期 |
| `FORGED_LOG_RETAIN_DAYS` | `30` | CI 日志保留天数 |
| `FORGED_ARTIFACT_RETAIN_DAYS` | `30` | CI 制品、依赖报告和静态扫描报告的保留天数，活动合并队列仍引用的报告继续保留 |
| `FORGED_CACHE_RETAIN_DAYS` | `7` | CI 缓存自上次读取或写入后保留的天数 |

依赖报告和复扫清单跟随 CI 制品保留期限清理，活动合并队列引用的报告会保留到队列处理完成。CI 扫描器仍在 Runner 作业环境中由工作流调用，可将预置漏洞库的镜像部署到离线 Runner。

自动复扫由 Forge 服务进程查询管理员配置的 OSV 服务。请求包含依赖的生态、包名和版本，Git 依赖使用提交哈希。仓库路径、锁文件内容、仓库凭证和原始报告留在 Forge。使用公共服务时，依赖坐标会发送给该服务。私有依赖可使用受信任的内部服务，多个 Forge 副本应使用同一查询地址和间隔。

已完成或失败的流水线所提供的报告，会在保留期内持续复扫。活动合并候选有短暂的调度优先权。漏洞库新增公告后，会在该清单下一次成功复扫时显示。已有依赖扫描门槛的分支在启用复扫后会等待候选清单的有效结果。升级前只有统计和匹配的旧报告需要通过新的 CI 作业补齐清单。

使用 `actions/cache` 前升级 Forge 和独立 Runner。缓存计入组织存储配额，使用实例本地磁盘或配置的共享对象存储，并按 `FORGED_CACHE_RETAIN_DAYS` 清理。单份缓存压缩后上限为 512 MiB，解压后上限为 1 GiB。缓存服务不可用时，作业会继续执行，日志会记录恢复或保存失败。

启用合并队列前升级所有 Forge 副本和负责队列验证的 Runner，Forge 宿主机的 Git 需支持 `git merge-tree --write-tree`。旧 Runner 仍可领取普通任务。多副本共用 Git 数据目录和 PostgreSQL，队列使用 Git 卷文件锁协调目标写入。每次验证的等待上限为两小时。

迁移 0060 会停用升级前仍处于启用状态的仓库级 Runner 凭据。升级前先让这些 Runner 完成当前作业，再停止旧服务端副本。升级后由仓库管理员重新注册，并把新凭据交给对应的 Runner。旧记录会保留，组织级和实例级凭据继续使用。

启用定时补跑前，先升级所有调度副本。升级期间让旧调度进程退出后再启用新版本。补跑状态由 SQLite 或 PostgreSQL 保存。 [定时作业停机补跑](USER_GUIDE.md#定时作业停机补跑)

启用组织合并审批前也需升级所有 Forge 副本。多副本部署的 Git 数据卷需要支持跨主机文件锁，以便协调组织规则变更、仓库迁移和分支发布。

启用密钥推送保护前升级所有提供 Git HTTP、SSH 和网页写入的 Forge 副本，并等待旧进程中在途的 Git 推送结束。保护使用 Forge 管理的 pre-receive hook。两个数据库选项均支持仓库、组织和子组设置。升级保留现有仓库配置，新加入的组策略默认停用，可在试点组织先启用仅记录模式。配置变更写入 `org.secret_protection.configure` 站点审计。

如通过反向代理访问子组仓库，Git HTTP 和仓库 API 使用编码后的命名空间，例如 `/acme%2Fplatform/demo.git`。代理应将原始请求路径传给 Forge，保留 `%2F`。SSH 使用目录形式 `/acme/platform/demo.git`。

Rust 的同步 Git 对象扫描通过 Git 数据卷上的槽位协调进程，最多同时执行 4 次，另可有 8 个请求等候，等候上限为 2 秒。单次同步检查连同等候限时 12 秒，最多 20,000 个对象、128 MiB 总解压体积、单对象 16 MiB，最多返回 20 条发现。阻止模式下，扫描未完成时拒绝写入。

后台历史扫描固定任务开始时的分支和标签对象，按批持久化进度。每个 Rust 副本最多处理两个仓库，同一仓库由共享 Git 数据卷上的文件锁串行处理。Go 和 Rust 共用命名空间布局时，进程切换后可按已保存的进度续跑。多副本须访问同一 Git 数据卷和 PostgreSQL 数据库。每份报告只包含命中规则、Git 对象 ID、对象类型及行号。

后台历史扫描按仓库串行，通过共享 Git 卷上的文件锁协调副本。工作列表和临时引用保存在仓库目录，进度和脱敏发现保存在所选数据库。生成工作列表的限时为 5 分钟，每批至多处理 1,024 个对象和 32 MiB 内容，单对象超过 16 MiB 时记录为跳过。扫描结束后会自动移除工作列表和临时引用。恢复进行中的扫描时，应一并恢复数据库和 Git 卷。Git LFS 文件正文、压缩归档内容和发布附件需另行检查。脱敏审计写入 `repo.secret_scan`，完整的匹配对象列表由仓库管理员分页读取。

### 备份与存储

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_REPOSITORY_LAYOUT` | `serve` 为 `id`，迁移入口为 `namespace` | 新建、导入和派生仓库的位置。`id` 按仓库 ID 分片，`namespace` 按命名空间和仓库名存储。 |
| `FORGED_BACKUP_SCHEDULE_HOURS` | `24` | 自动备份间隔,`0` 禁用 |
| `FORGED_BACKUP_RETAIN` | `7` | 保留最近 N 份,`0` 全保留 |
| `FORGED_BACKUP_PASSPHRASE` | — | 设置后自动/后台备份加密为 `.tar.gz.enc`;`forged restore` 和后台校验用它解密(见 OPERATE.md 第 2 节) |
| `FORGED_BACKUP_POSTGRES_DUMP` | `true` | PostgreSQL 的定时和后台备份归档内包含数据库转储。有独立数据库备份体系时可设为 `false` |
| `FORGED_BACKUP_TARGETS` | — | 逗号分隔,`rsync:user@host:/path` 或 `s3:bucket/prefix`;每小时把最新备份推送过去(s3 需宿主有 `aws` CLI) |
| `FORGED_TRASH_RETAIN_DAYS` | `30` | 软删除仓库/用户的回收站保留期 |
| `FORGED_S3_BUCKET` | — | 将新上传的 Git LFS 对象、CI 制品、CI 缓存和发布附件写入共享桶，要求开启独立 Runner 模式 |
| `FORGED_S3_PREFIX` | — | 同一桶上部署不同 Forge 实例组时，为每组使用不同前缀 |
| `FORGED_S3_ENDPOINT` | — | S3 兼容服务的 HTTP(S) 地址，自定义端点采用路径式寻址 |

### 邮件(SMTP)

`FORGED_SMTP_HOST`、`FORGED_SMTP_PORT`(默认 587)、`FORGED_SMTP_USERNAME`、`FORGED_SMTP_PASSWORD`、
`FORGED_SMTP_FROM`、`FORGED_SMTP_TLS`(`true` = 隐式 TLS)。用于密码重置、邮箱验证、通知。
后台 `/api/admin/test-smtp` 可发测试邮件。

Rust 通过系统信任的证书验证 SMTP 服务器。未开启隐式 TLS 时要求 STARTTLS。账户邮件和评论提及邮件的链接使用 `FORGED_PUBLIC_URL`，未配置时使用本机 HTTP 监听端口的 `localhost` 地址。Rust 对同一账户的密码重置请求设置 30 秒发信间隔。账户更换邮箱后，以前发出的重置和验证链接会失效。注册、重置请求和评论提及邮件由服务进程异步发送，进程异常退出时可能需要重新发起。

### AI(OpenAI 兼容,内置于二进制)

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_AI_API_KEY` | — | 不设则 AI 功能全部关闭(接口返回 503) |
| `FORGED_AI_BASE_URL` | `https://api.deepseek.com/v1` | 任意 OpenAI 兼容端点 |
| `FORGED_AI_MODEL` | `deepseek-chat` | 模型名 |
| `FORGED_AI_EMBEDDING_MODEL` | `text-embedding-3-small` | Rust 语义搜索和重新索引使用的向量模型 |
| `FORGED_AI_AUTO_REVIEW_PRS` | 关 | `true` 开启新 PR 自动审阅，跳过草稿 |
| `FORGED_AI_AUTO_DIAGNOSE_FAILURES` | 关 | `true` 开启 CI 作业失败自动诊断 |

Rust 的 `serve-git` 和 `serve-ci` 支持 AI 连通性检查、代码解释、提交信息、仓库问答、语义搜索和手动 CI 诊断。仓库接口在授权后向配置的模型提供方发送所需代码片段、差异或日志尾部。现有页面可继续使用增量流和最终响应。语义搜索需要提供方支持 `/embeddings`。SQLite 和 PostgreSQL 的 `0071` 迁移保存向量模型标识，每次重新索引最多处理 200 个新增或变更的文本文件。历史向量在维度匹配时仍可读取，模型切换后可重新索引。

Rust 的 PR 页面可手动发起 AI 审阅并生成催审草稿。审阅只给模型看到的新增行添加评论，保存前会检查 PR 两端的提交及当前访问权限。仓库洞察页显示默认分支的提交、语言、贡献者和许可证信息。风险文件分析最多读取默认分支上 2,000 个非合并提交，给模型发送最多 20 个文件的路径、变更次数、作者人数和测试文件匹配情况。

自动审阅和诊断按实例配置启用。`serve-ci` 在 Runner 首次提交失败结果后异步分析该作业最近 8 KiB 的日志，Runner 重试报送同一结果时沿用原响应。自动任务按进程限制并发，请求超时时保留原 PR 和 CI 结果，仍可在页面手动发起分析。

### 单点登录

站点管理员可在 Rust 的 `/admin/sso` 查看、创建、更新和删除 OIDC 和 SAML 提供方。保存前会验证 OIDC 发现文档或 SAML 元数据与证书，配置用现有 `.internal_token` 派生的密钥加密后入库。验证期间若配置已被其他管理员修改或删除，本次保存返回冲突。
SAML 登录请求和断言的消费记录保存在实例数据库中。多个副本使用同一 PostgreSQL、相同的 `FORGED_PUBLIC_URL` 和同一份 `.internal_token`，可以由不同副本完成一次登录。管理后台新增、修改或删除的提供方由数据库同步，各副本会在请求到达时读取当前配置版本。删除提供方会停止为它签发新会话，已签发的会话沿用现有的到期和手动撤销规则。应用此行为前，先把所有副本升级到支持该版本检查的 Forge。环境变量定义的提供方由部署配置管理，同名时优先使用环境配置。

已有账号通过「账户 → 外部身份」主动绑定 OIDC 或 SAML。启用本次升级前先确认各提供方仍指向原发行方，既有绑定在首次验证登录时记录发行方。更换发行方时为新配置使用新的提供方名称。SAML 需要提供稳定的非 transient NameID。此前使用 transient NameID 加邮箱登录的用户，需要保留另一种可用登录方式，再绑定稳定的 SAML 身份。

配置了 OIDC 客户端密钥时，Forge 根据提供方的发现文档选择 token 接口认证方式。提供方支持 `client_secret_basic` 或省略认证方式字段时，使用 HTTP Basic。仅声明 `client_secret_post` 的提供方继续使用请求体。 [OIDC Discovery](https://openid.net/specs/openid-connect-discovery-1_0.html#ProviderMetadata)

Rust 的 OIDC 登录沿用 React 登录页、环境变量和已有数据库配置。登录挑战在共享数据库中保存五分钟。同一次登录的发起和回调都走 Rust，可由不同 Rust 副本处理。数据库提供方的版本在签发会话前再次核对。配置使用 HTTPS 的发行方时，授权、令牌、密钥和 UserInfo 端点均需使用 HTTPS。

现有 OIDC 绑定继续使用原账户。首次登录可在首装完成后创建普通账户，占用中的邮箱须先通过「账户 → 外部身份」主动绑定。OIDC 创建的账户通过身份提供方管理密码。Rust 校验 ID token 的签名、发行方、受众、时效和 nonce，支持 RSA 与 P-256、P-384、P-521 签名，RSA 密钥要求 2048 位及以上。

Rust 的 OIDC 和 SAML 绑定须用发起时的浏览器会话完成最终确认。SAML 提供方跨站提交断言时可以省略 Forge 会话 Cookie。发起与确认挑战各保存五分钟。距本次登录超过十分钟时，须重新登录或验证本地密码及已启用的 TOTP。解绑前需要有已验证的本地登录方式或其他可用的 OIDC、SAML、LDAP 登录方式。成功解绑会撤销该账户的全部浏览器会话和待验证挑战。绑定流程各步骤均使用同一种后端。

Rust 的 SAML 登录支持 Forge 或 IdP 发起的流程，沿用现有元数据和回调地址。远程 IdP 元数据使用可直接访问的 HTTPS 地址，隔离环境可配置内联 XML。服务提供方证书使用匹配的 2048 位或更高位数的 RSA 密钥。断言必须声明 Forge 为受众。若 IdP 用 CBC 加密断言，需同时签名外层响应。切换前在目标环境手动验收已有身份、签名及加密断言、跨副本登录和断言重放拒绝。

```bash
# OIDC(Keycloak / Casdoor / Google 等);名称中的 - 转为 _ 并大写
FORGED_OIDC_PROVIDERS=keycloak
FORGED_OIDC_KEYCLOAK_ISSUER=https://sso.example.com/realms/main
FORGED_OIDC_KEYCLOAK_CLIENT_ID=forged
FORGED_OIDC_KEYCLOAK_CLIENT_SECRET=...
FORGED_OIDC_KEYCLOAK_DISPLAY="公司 SSO"
# IdP 回调地址:https://forge.example.com/api/auth/oidc/keycloak/callback
# 已有账号在「账户 → 外部身份」完成绑定后即可使用 OIDC 登录

# SAML(先用 `forged saml-keygen --out=/etc/forged` 生成 SP 证书)
FORGED_SAML_PROVIDERS=okta
FORGED_SAML_OKTA_METADATA_URL=https://your-org.okta.com/.../sso/saml/metadata   # 或 _METADATA_XML
FORGED_SAML_OKTA_ENTITY_ID=...
FORGED_SAML_OKTA_DISPLAY="Okta SSO"
FORGED_SAML_OKTA_CERT_PATH=/etc/forged/saml.crt
FORGED_SAML_OKTA_KEY_PATH=/etc/forged/saml.key
# SP metadata:/api/auth/saml/okta/metadata   ACS:/api/auth/saml/okta/acs

# LDAP(本地密码失败后回退)
FORGED_LDAP_URL=ldaps://ldap.example.com:636
FORGED_LDAP_BIND_DN=cn=svc-forged,ou=svc,dc=example,dc=com
FORGED_LDAP_BIND_PASSWORD=...
FORGED_LDAP_USER_SEARCH_BASE=ou=people,dc=example,dc=com
FORGED_LDAP_USER_FILTER=(uid=%s)
FORGED_LDAP_USERNAME_ATTR / _EMAIL_ATTR / _NAME_ATTR      # 属性映射,可选
FORGED_LDAP_STARTTLS=true                                  # ldap:// + StartTLS
FORGED_LDAP_CA_FILE=/etc/forged/ldap-ca.pem                # 私有 CA;文件不可读或非 PEM 时启动失败
FORGED_LDAP_INSECURE_TLS=true                              # 跳过证书校验,仅调试
```

Rust 沿用现有 LDAP 配置，支持 LDAPS、StartTLS 和私有 CA。LDAP 登录先验证目录密码，再用已绑定的 DN 找到账户。旧绑定在验证登录时记录目录地址。多个 Rust 副本及过渡期间的 Go 副本应使用相同的 LDAP 地址和共享数据库。

启用 LDAP 后，首次从目录登录可创建普通账户，前提是已完成 Forge 首装、目录返回有效邮箱且邮箱未被占用。已存在的目录绑定继续使用原账户。LDAP 创建的账户通过目录重置密码。站点或组织的双因素认证策略同样适用于 LDAP。由 Rust 签发的 LDAP 二次验证挑战须在 Rust 入口完成。

### 可观测性（OpenTelemetry）

Rust 接受已有的 `FORGED_OTEL_EXPORTER`、`FORGED_OTEL_ENDPOINT`、`FORGED_OTEL_HEADERS` 和 `FORGED_OTEL_SAMPLE`，Rust Compose 配置也会传入这四项。追踪默认关闭。`otlp` 使用 HTTP/protobuf 发送到收集器，`stdout` 将跟踪写到标准输出。裸地址 `collector:4318` 使用 HTTP 并自动加上 `/v1/traces`。需要 TLS 或自定义接收路径时，填写完整的 HTTPS URL。认证请求头以 `k=v,k2=v2` 格式配置。

`FORGED_OTEL_SAMPLE` 设置新请求链路的采样比例，范围为 0 到 1，默认 1。Rust 接续入站 W3C 跟踪上下文，导出路由模板、请求方法和状态码。已采样请求的运维日志带有 `trace_id`。健康检查、指标抓取和静态资源请求跳过追踪。初始化失败时，Forge 记录错误并继续启动。发送失败和恢复时会记录状态变化。

### `/etc/default/forged` 示例

```
FORGED_PUBLIC_URL=https://forge.example.com
FORGED_SSH_PUBLIC_HOST=forge.example.com:2222
FORGED_BACKUP_SCHEDULE_HOURS=24
FORGED_BACKUP_RETAIN=7
FORGED_BACKUP_TARGETS=rsync:backup@nas.lan:/srv/backup/forged
FORGED_SMTP_HOST=smtp.example.com
FORGED_SMTP_USERNAME=noreply@example.com
FORGED_SMTP_PASSWORD=...
FORGED_SMTP_FROM=forge@example.com
FORGED_AI_API_KEY=sk-...
```

---

## 4. 数据目录布局

```
<data-dir>/
├── forged.db / forged.db-wal   # SQLite(WAL);Postgres 模式下不存在
├── repos/<owner>/<name>.git/   # 裸 git 仓库
├── lfs/                        # Git LFS 对象
├── ci-cache/                   # 本地 CI 缓存
├── artifacts/                  # CI artifacts
├── release-assets/             # Release 附件
├── backups/forged-*.tar.gz     # 自动备份
├── ssh_host_ed25519            # SSH host key —— 换机必须带走
└── .internal_token             # 内部密钥,CI secrets 加密依赖它 —— 必须随备份恢复
```

---

## 5. 可选:PostgreSQL 后端

SQLite 是默认的单机部署方案。已有托管 PostgreSQL、希望用 DBA 工具做 PITR，或筹备多副本部署时可以选 PostgreSQL。
一个 Forge 实例启动时选择其中一个数据库作为元数据来源。SQLite 与 PostgreSQL 16 都进入应用集成、备份恢复和发布验收。

```bash
export FORGED_DB_DRIVER=postgres
export FORGED_DATABASE_URL='postgres://forged:secret@db.internal:5432/forged?sslmode=require'
forged init --data-dir /var/lib/forged    # init 也读这两个变量
forged serve --data-dir /var/lib/forged
```

- `FORGED_DB_DRIVER=postgres` 但 URL 无效 → 启动报错,不会静默回退 SQLite。
- 要求 Postgres 13+;首次迁移需要 `CREATE EXTENSION citext`(库 owner 可执行,或由 DBA 预建)。
- Rust 服务通过 SQLx 连接 PostgreSQL。默认从数据目录读写 Git 仓库和对象文件，可以为 LFS 和 CI 制品另行配置共享存储。

已知限制:

- 定时与后台备份默认把数据目录和 PostgreSQL 转储写入一份归档，需安装与服务端主版本对应的 `pg_dump`。
  配套镜像内置 PostgreSQL 16 客户端。已有数据库快照或 PITR 时，可设置 `FORGED_BACKUP_POSTGRES_DUMP=false`，
  并在恢复时使用匹配的数据目录和数据库恢复点。停写升级的手动备份使用 `forged backup --pg-dump --encrypt`。
  见 [运维手册](OPERATE.md#2-备份与恢复)。
- `forged replicate`(Litestream)只适用于 SQLite。
- 管理后台的数据库大小只统计 SQLite 文件。
- 部分「先读后写」事务在高并发下可能表现为唯一约束错误而非静默串行。

### PostgreSQL 主备切换

生产环境可把 Forge 指向数据库集群的主库地址，也可在同一个连接串中列出同一集群的多个地址。

```bash
export FORGED_DATABASE_URL='postgres://forged@pg-a.example.com:5432,pg-b.example.com:5432/forged?sslmode=verify-full&connect_timeout=2'
```

Forge 默认选择可写连接，服务端、`pg_dump` 和 `pg_restore` 使用同一个选择规则。URL 中显式设置的 `target_session_attrs` 优先于 `PGTARGETSESSIONATTRS`。两个数据库地址都需要通过 TLS 证书校验。数据库集群负责隔离旧主库、提升备库和管理复制延迟。Rust 服务确认新节点可写且迁移版本与当前构建匹配后，启用独立的连接池并关闭原连接池。旧节点上已发出的请求可能返回错误，重试写请求前应确认前一次操作是否已提交。

`/healthz` 仅表示 Forge 进程存活。`/readyz` 检查应用数据库连接能否写入。切换窗口应由负载均衡根据 `/readyz` 停止转发，主库可写后再恢复。Rust CI 的 PostgreSQL 16 主备演练覆盖 WAL 重放、旧主库停止、备库提升，以及同一 Forge 进程恢复私有 Git、写入、Runner 领单和备份。演练在单台主机上执行，生产恢复时间和数据丢失窗口取决于目标环境的复制与切换策略。

### SQLite 迁移到 PostgreSQL

先用要迁移到的 Forge 版本，在 SQLite 模式下完成数据库升级。暂停写入、停止 Forge 和 Runner，并备份整个数据目录。
创建一个新的空 PostgreSQL 库，给 Forge 分配数据库 owner。数据库角色需要建表权限和可用的 `citext`。
目标库先保持空库状态，避免在迁移前启动应用。

```bash
export FORGED_DATABASE_URL='postgres://forged:secret@db.internal:5432/forged?sslmode=require'
forged migrate-db --data-dir /var/lib/forged
FORGED_DB_DRIVER=postgres forged serve --data-dir /var/lib/forged
```

迁移命令只读 SQLite，并在 PostgreSQL 中以一个事务导入记录、检查关联并推进 ID 序列。
继续使用同一个数据目录，包括 Git 仓库、制品、LFS、SSH 主机密钥和用于解密的内部密钥。
在开放写入前验收登录、仓库拉取、PR 审阅和制品下载，然后将 `FORGED_DB_DRIVER=postgres` 和连接地址写入服务配置。
此时要回退，停止 PostgreSQL 模式后切回原来的 SQLite 配置和数据目录即可。开放写入之后回退时，需要单独处理 PostgreSQL 中的新数据。

### 多实例共用 Git 和包仓库

将同一可读写的 POSIX 卷挂载到每个实例的 `<data-dir>/repos`。存储需要支持跨节点的原子重命名和 Git 的文件锁，且服务进程使用相同的 UID/GID。已有部署先停写、备份，并把完整的 `repos/` 复制到目标卷。每个节点可使用自己的数据目录和 CI 工作目录。

同一实例组使用相同的 PostgreSQL、公开 URL、SSH 公开主机名，并在启动前为每个节点提供同一份 `.internal_token` 和 `ssh_host_ed25519`。保留已有部署中的密钥，可以继续解密 CI secrets 并保持用户信任的 SSH 指纹。将密钥与数据备份一同纳入恢复演练。共享卷挂载就绪后再启动服务，分别通过不同节点验收私有仓库拉取、推送和受保护分支。

启用 Webhook 数据库租约时，先停止旧版实例并完成数据库迁移，再启动升级后的所有节点。旧版分发器会直接读取待发送记录。
集成测试在同一主机运行两台 Forge，强制终止其中一台后检查私有 Git、CI 领单、共享对象读取和 Webhook 重投。上线验收应在实际负载均衡、共享卷和数据库拓扑上执行故障切换。

HTTP 和 SSH 推送通过 Git 的引用事务钩子，把待更新的引用先写入共享 `repos/.forged-push-outbox`。如果日志不可写，Git 会拒绝更新。每个副本都需要对该目录有写权限，共享卷须支持跨节点的文件锁和原子重命名。Git 更新引用后即使进程中断，其他副本也可依据共享卷上的引用补发流水线、Webhook 和活动记录。CI 会强制终止已经写入引用的 `receive-pack` 并重启 Forge，验证恢复后的副作用没有重复。

网页文件编辑、服务模板初始化、手动和自动 PR 合并会先写入待处理记录，再检查目标分支旧值，通过 Git 事务更新分支并写入内部收据引用。另一副本可凭收据补齐 PR 状态、流水线和 Webhook，并在完成后清理收据。若共享卷无法记录操作，网页写入会被拒绝。CI 演练在 Git 事务返回后、PR 状态写入之前强制终止合并节点，并由另一节点补齐记录。同一仓库的外部 Git 服务端如果绕开 Forge 直接提供访问，也需要隐藏 `refs/forged/outbox/`。

包仓库使用挂载在每个实例 `<data-dir>/registry` 下的第二个共享 POSIX 卷。停写后复制原有 `registry/`，并把这个卷纳入备份。OCI 分块续传、发布和存储维护依赖跨节点文件锁。上线前应跨节点验证上传续传、镜像拉取以及发布与回收互斥。升级到带有这些锁的版本时，先停止使用此卷的旧实例，再启动升级后的实例。

Rust 迁移入口可在同一 SQLite 或 PostgreSQL 数据库和同一 `registry/` 卷上读取现有 OCI 镜像、npm 包、Maven 文件和 PyPI 下载索引。现有包列表和注册表令牌使用原 API，`serve-git` 与 `serve-ci` 还支持 Maven 文件发布。Maven 发布检查组织权限与共享存储配额，并用 `.blob-gc.lock` 与 Go 回收流程协调。OCI 读取先检查包内摘要引用，并兼容旧镜像清单。镜像清单响应包含正确的媒体类型，镜像层和制品下载支持单段范围。 [OCI Distribution 规范](https://github.com/opencontainers/distribution-spec/blob/main/spec.md#pull)

注册表访问继续使用已签发的 `fpr_` 令牌。需要双因素认证的账户使用令牌或已认证会话。`serve-git` 和 `serve-ci` 支持 OCI 镜像推送、分片续传、上传取消和标签删除。推送复用原有会话表及 `registry/uploads/session-<id>`，完成时验证 SHA-256，发布清单时重新确认镜像层和子清单属于目标仓库。客户端请求跨仓库挂载镜像层时会收到新的上传会话，可继续上传。 [OCI Distribution 推送规范](https://github.com/opencontainers/distribution-spec/blob/main/spec.md#push)

`serve-git` 和 `serve-ci` 也支持 npm 发布、撤回单个版本或全部版本，以及 Twine 上传到个人或组织的 PyPI 仓库。SQLite 和 PostgreSQL 的 `0068` 迁移保存 npm 分发标签。npm 批量发布逐一校验版本和压缩包，并在同一事务提交。撤回用包修订号检查并发修改。Twine 上传按分发文件暂存并核对提供的 SHA-256。npm 版本与 PyPI 文件名可以重试提交同一内容，替换成不同内容会返回冲突。切换时将 npm 和 PyPI 的读写入口一起交给同一个版本的服务，以便客户端使用同一套分发标签与修订号。 [npm 客户端撤回流程](https://github.com/npm/cli/blob/latest/workspaces/libnpmpublish/lib/unpublish.js) · [PyPI 上传协议](https://docs.pypi.org/api/upload/)

`serve-git` 和 `serve-ci` 自带包仓库维护。Rust 与 Go 共用 `.maintenance.lock`、`.blob-gc.lock` 和 `storage_jobs`。过期上传清理会跳过正在使用的暂存文件。制品回收按数据库引用和旧 OCI 清单判断可达性，回收站内的包同样保留引用。遇到无法验证的本地清单时，本轮回收停止。SQLite 和 PostgreSQL 的 `0069` 迁移保存校验进度，巡检会从上次位置继续核对文件大小和 SHA-256，并把异常记录到存储任务日志。

Rust 服务支持现有存储管理页，显示维护任务、备份镜像记录、仓库健康告警和回收站。Rust 每六小时按仓库当前布局分批核算 Git 目录大小，结果记入存储任务。并发写入更新过的额度统计会保留。站点管理员可以清除告警、设置用户存储额度，并恢复回收站中的仓库、账户和包。恢复账户时会核对随该账户删除的 Git 仓库目录，恢复动作与审计记录一起提交。

`serve-git` 和 `serve-ci` 每天执行回收站到期清理，共用 `FORGED_TRASH_RETAIN_DAYS` 配置，默认 30 天。仓库和包的到期记录会删除。到期账户会被永久关闭并清理凭据，同时保留历史提交和审计所需的账户标识。清理前重新核对删除时间，已恢复的资源会跳过。包文件在无引用后由制品回收任务处理。清理结果记录在存储管理页的 `trash_purge` 项。

Rust 也按 `FORGED_LOG_RETAIN_DAYS` 每天分批清理已完成 CI 作业的过期日志，默认 30 天。运行中作业的日志会保留，以维持 Runner 的日志序号。存储管理页的 `log_prune` 项显示处理结果。

`FORGED_ARTIFACT_RETAIN_DAYS` 控制 CI 制品、依赖扫描和 SAST 报告的保留天数，默认 30 天。活跃流水线和仍在合并队列中使用的制品与报告会保留。SQLite 和 PostgreSQL 的 `0070` 迁移新增制品删除队列。过期制品的下载记录与删除队列在同一事务更新，本地或 S3 文件由后台任务核对剩余引用后清理。存储不可用时，删除队列会保留待处理记录供重试。存储管理页的 `artifact_prune` 项显示到期记录的处理结果。

启用多副本定时备份时，将同一个可读写备份卷设置在各节点的 `<data-dir>/backups`。各节点使用相同的备份周期、保留份数和加密口令。升级时先停止仍使用旧版备份流程的节点。新版本使用备份卷上的文件锁，依赖存储支持跨节点锁和原子重命名。上线前强制终止正在备份的节点，并验收另一节点接手和归档恢复。备份卷之外再保留一份独立副本。[备份与恢复](OPERATE.md#2-备份与恢复)

Rust 的 `serve-git` 和 `serve-ci` 支持定时归档和保留清理。SQLite 用 `VACUUM INTO` 创建包含已提交 WAL 事务的一致性副本。PostgreSQL 默认把 `pg_dump` 嵌入同一份归档。配置 `FORGED_BACKUP_PASSPHRASE` 会加密归档。在线归档的数据库和文件分别采集，需要完全一致的恢复点时依旧应停写备份。 [备份与恢复](OPERATE.md#2-备份与恢复)

站点管理员可在现有系统后台查看、即时创建、校验、下载和清理备份。即时创建沿用定时归档的数据库和加密设置，创建与清理共用备份卷的目录锁。完整性校验会读取整份归档并校验压缩和加密数据。下载支持单段字节范围，可用于续传大文件。创建、删除和批量清理会记录审计事件。

Rust 的系统后台显示当前进程的线程数和常驻内存、主机负载和磁盘占用，以及数据库、仓库、CI 制品和发布附件的存储统计。仓库与制品大小取自数据库记录，汇总结果缓存 30 秒。CI 队列显示排队和运行中的作业、在线 Runner，以及 Webhook 和导入状态。后台日志保留最近 500 条本实例的 HTTP 请求和后台任务事件，HTTP 日志记录请求方法、路由模板、状态码和处理时间。多副本的完整日志仍由部署环境集中收集。

`FORGED_BACKUP_TARGETS` 配置后，Rust 每小时检查备份卷中最新的 `forged-*.tar.gz` 或加密归档。rsync 目标需要 Forge 运行环境中的 `rsync`，S3 目标需要同一环境中的 `aws` CLI 及其凭据配置。独立 PostgreSQL 转储与归档配对时，先同步转储。已成功同步到同一目标的同名文件会跳过，失败至少间隔一小时再试。归档文件名应唯一，发布后保持内容不变。存储管理页沿用原有的备份镜像记录。

### 共享对象存储（Git LFS、CI 制品、CI 缓存和发布附件）

配置 `FORGED_S3_BUCKET` 和 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=1`，并用 AWS SDK 的凭证链给 Forge 服务授予对应桶或前缀的读取、写入、删除和终止分片上传权限。使用 AWS S3 时请设置 `AWS_REGION`。同一实例组配置相同的桶和前缀，共享 PostgreSQL 元数据。Git 和包仓库可分别挂载共享卷。新上传的 CI 缓存由共享桶提供，原有本地缓存按原位置读取直至过期。Forge 的备份归档和数据库导出排除可重建的 CI 缓存。

迁移现有 LFS 对象、CI 制品和发布附件时，先停止所有 Forge 实例和 Runner，备份数据库、数据目录与当前桶数据。为迁移命令提供数据库与 S3 配置，然后执行：

```bash
forged migrate-objects --data-dir /var/lib/forged --to=s3
```

命令在完成每个对象的复制后更新对应的元数据，可以重复执行，也会保留原始副本。迁移命令成功后，使用共享存储配置启动服务，验收历史对象下载和新对象上传。要切回本地，先再次停写，保留 S3 配置，指定目标数据目录并执行 `forged migrate-objects --data-dir /var/lib/forged --to=local`。迁移完成后移除 S3 配置，并使用迁移目标目录启动服务。归档与 S3 对象的恢复点需要一起管理，见[备份与恢复](OPERATE.md#2-备份与恢复)。

---

## 6. SQLite 容灾与 Litestream 持续复制

SQLite 安装以单实例提供服务。定时备份的恢复点取决于最近一次成功备份。Litestream 可缩短 SQLite 最近一次复制距故障的时间。
整站恢复还需要恢复仓库、数据目录和 SSH 主机密钥，恢复时间和允许的数据丢失窗口以本环境演练为准。

[Litestream](https://litestream.io) 把 SQLite WAL 变更约每秒增量推到 S3(及 MinIO/R2/B2 等兼容存储)/
SFTP / GCS / Azure / 本地目录。它是外挂 sidecar;`forged replicate` 只负责生成配置并拉起 litestream。
**Litestream 只复制 SQLite,git 仓库需要另外同步**(见下方备份矩阵)。

### 验证状态

| 后端 | 历史 Go 演练 | Rust 演练命令 |
|---|---|---|
| `file://` | 已验证 | `scripts/litestream-ha-test.sh file` |
| S3 / S3 兼容(自定义 endpoint + path-style) | 已验证 | `scripts/litestream-ha-test.sh s3` |
| SFTP(私钥认证 + 固定 host key) | 已验证 | `scripts/litestream-ha-test.sh sftp` |

Rust CI 配置了三种副本的端到端恢复演练。演练在线写入后检查 SQLite 副本能否恢复最新记录。停主库后恢复数据库与同一恢复点的仓库卷，再检查 SQLite 完整性和逐表行数、管理员登录、Issue 列表和 Git `main` 提交。

历史 Go 验证使用 Litestream **0.5.11**。Rust 演练可通过 `LS_TEST_MODE=fake` 使用 `backend/tools/litestream-fixtures/` 的回环 S3 和 SFTP 服务，或通过 `LS_TEST_MODE=docker` 使用 MinIO 和 atmoz/sftp。上线前请对实际存储运行演练。

### 安装 Litestream(需要 ≥ 0.5)

`forged replicate` 生成 0.5 格式配置(每库一个 `replica:`,快照策略在顶层 `snapshot:`)。
0.3.x 配置格式不兼容,0.3 的副本数据 0.5 也读不了。

```bash
# Debian/Ubuntu(版本以 https://github.com/benbjohnson/litestream/releases 为准)
wget https://github.com/benbjohnson/litestream/releases/download/v0.5.11/litestream-0.5.11-linux-x86_64.deb
sudo dpkg -i litestream-0.5.11-linux-x86_64.deb
# macOS
brew install benbjohnson/litestream/litestream
litestream version
```

### 生成配置

```bash
# S3(AWS)
forged replicate --data-dir=/var/lib/forged --config-only \
  's3://my-forge-backup/forged?region=us-east-1' | sudo tee /etc/litestream.yml

# S3 兼容(MinIO / R2 / B2):endpoint + path-style 放在 URL query
forged replicate --data-dir=/var/lib/forged --config-only \
  's3://forged-backup/forged?endpoint=https://minio.lan:9000&region=us-east-1&forcePathStyle=true' \
  | sudo tee /etc/litestream.yml

# SFTP:私钥认证 + 固定 host key(防中间人)
ssh-keyscan -t ed25519 -p 22 nas.lan > /etc/forged/nas.hostkey
forged replicate --data-dir=/var/lib/forged --config-only \
  --sftp-key=/etc/forged/backup_ed25519 --sftp-host-key-file=/etc/forged/nas.hostkey \
  sftp://backup@nas.lan:22/srv/backup/forged | sudo tee /etc/litestream.yml
```

实测通过的配置(S3 兼容 / SFTP):

```yaml
snapshot:
  interval: 24h
  retention: 720h  # 30 days
dbs:
  - path: "/var/lib/forged/forged.db"
    replica:
      type: s3
      bucket: "forged-backup"
      path: "forged"
      region: "us-east-1"
      endpoint: "https://minio.lan:9000"
      force-path-style: true
```

```yaml
snapshot:
  interval: 24h
  retention: 720h  # 30 days
dbs:
  - path: "/var/lib/forged/forged.db"
    replica:
      type: sftp
      host: "nas.lan:22"
      user: "backup"
      path: "/srv/backup/forged"
      key-path: "/etc/forged/backup_ed25519"
      host-key: "ssh-ed25519 AAAA..."
```

要点:

- **S3 凭证不写进配置**:用 `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`(或 `LITESTREAM_ACCESS_KEY_ID` /
  `LITESTREAM_SECRET_ACCESS_KEY`)或 IAM role;systemd 下放 `EnvironmentFile=`。
- URL query 支持 `endpoint`、`region`、`forcePathStyle`、`skipVerify`。
- SFTP 必须二选一:`--sftp-key=<私钥>`(推荐)或 URL 带密码 `sftp://user:pass@host/path`;litestream 不支持
  ssh-agent,两者都没有时 `forged replicate` 直接报错。`--sftp-host-key-file` 接受 `ssh-keyscan` 输出或
  authorized_keys 格式,不给则不校验 host key(litestream 会打 warning)。
- SFTP `path` 是服务器上的绝对路径(chroot 服务则为 chroot 内路径),不存在会自动创建。
- **一个库只能有一个副本**(0.5 起)。需要异地多份时在存储侧做(S3 跨区复制 / NAS 再 rsync)。
- `--metrics-addr=:9090` 会在配置里加 `addr:`,暴露 Prometheus 指标(告警规则见 OPERATE.md)。

### 运行

```bash
# A. litestream 自带的 systemd unit(读 /etc/litestream.yml)
sudo systemctl enable --now litestream
journalctl -u litestream -f      # 应看到 "ltx file uploaded" / "snapshot complete"

# B. 由 forged 前台拉起(适合放进自己的 systemd unit / 容器)
AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=... \
  forged replicate --data-dir=/var/lib/forged --metrics-addr=:9090 \
  's3://forged-backup/forged?endpoint=https://minio.lan:9000&forcePathStyle=true'
```

`forged replicate` 会把 SIGINT/SIGTERM 转发给 litestream,停止时会做完最后一次同步。

检查复制状态:

```bash
litestream status -config /etc/litestream.yml
litestream ltx -config /etc/litestream.yml /var/lib/forged/forged.db
aws s3 ls s3://my-forge-backup/forged/ltx/0/ | tail -5    # 0.5 对象布局:<path>/ltx/<level>/<minTXID>-<maxTXID>.ltx
```

### 上线前演练

```bash
scripts/litestream-ha-test.sh                         # file + s3 + sftp 全跑
scripts/litestream-ha-test.sh s3                      # 只跑 S3(sftp / file 同理)
LS_TEST_MODE=docker scripts/litestream-ha-test.sh s3  # 强制用 MinIO / atmoz/sftp 容器
FORGED_BIN=./forged scripts/litestream-ha-test.sh     # 复用已编好的 Rust forged
```

基础依赖包括 Git、Litestream 0.5 或更新版本、SQLite、curl、jq 和 Python 3。编译 Forge 需要 Rust 和前端工具链。回环 S3 和 SFTP 服务用 Cargo 构建。SFTP 需要 `ssh-keygen`，Docker SFTP 额外需要 `ssh-keyscan`。
默认 `LS_TEST_MODE=auto`:`docker ps` 可用就起容器,否则在本机编译假服务。成功打印
`✓ Litestream round-trip verified`,失败保留工作目录供排查。脚本跑不通,生产配置八成也跑不通。

### 灾难恢复(RPO 秒级,RTO ~15 分钟)

```bash
# 1. 新机/备机:停 forged
sudo systemctl stop forged

# 2. 恢复 forged.db(-o 目标文件必须不存在)
sudo -E litestream restore -config /etc/litestream.yml \
  -o /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
#    没有配置文件时直接用副本 URL(S3 凭证走环境变量):
#    litestream restore -o /var/lib/forged/forged.db.restored \
#      's3://my-forge-backup/forged?endpoint=https://minio.lan:9000&forcePathStyle=true'
sudo sqlite3 /var/lib/forged/forged.db.restored 'PRAGMA integrity_check'   # 应输出 ok
# 旧的 -wal/-shm 必须删掉,否则 SQLite 会把旧 WAL 叠加到恢复出的库上
sudo rm -f /var/lib/forged/forged.db-wal /var/lib/forged/forged.db-shm
sudo mv /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
sudo chown forged:forged /var/lib/forged/forged.db

# 3. 仓库、.internal_token、ssh_host_ed25519:
#    同一块盘则无需处理;新机器从你的仓库同步副本拉回(见下方备份矩阵),
#    或从最近的备份 tarball 中取出 repos/、.internal_token、ssh_host_ed25519。

# 4. 启动并确认
sudo systemctl start forged
curl http://localhost:8080/readyz     # 应返回 200
```

### 热备机(<2 分钟切换)

主机跑 forged + litestream → S3;备机平时停着 forged,仓库目录通过共享存储或定时
`rsync`/`aws s3 sync` 保持同步。切换脚本(在备机执行):

```bash
#!/usr/bin/env bash
set -euo pipefail
systemctl stop forged 2>/dev/null || true
rm -f /var/lib/forged/forged.db.restored
litestream restore -config /etc/litestream.yml \
  -o /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
[[ "$(sqlite3 /var/lib/forged/forged.db.restored 'PRAGMA integrity_check')" == ok ]]
rm -f /var/lib/forged/forged.db-wal /var/lib/forged/forged.db-shm
mv /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
chown forged:forged /var/lib/forged/forged.db
aws s3 sync s3://my-forge-backup/repos /var/lib/forged/repos --delete   # 你自己维护的仓库副本
systemctl start forged
# 最后把 DNS 指向备机
```

### 备份矩阵

| 数据 | 工具 | 频率 | 说明 |
|---|---|---|---|
| `forged.db` | Litestream | 持续(~1s) | 抗机器宕机 |
| `forged.db` 长期归档 | Litestream snapshot | 24h | 保留 30 天 |
| 整个数据目录(含 repos、token、host key) | forged 自动备份 tarball | 默认 24h,保留 7 份 | 抗误删/误改,可回滚到任意快照 |
| tarball 异地 | `FORGED_BACKUP_TARGETS`(rsync / s3) | 每小时推送最新一份 | |
| `repos/` 更高频同步 | 自建 cron `rsync` / `aws s3 sync` | 1–6h | forged 不内置,热备方案需要 |
| `.internal_token`、`ssh_host_ed25519` | 随 tarball | — | 换机必须带走,另存一份到密钥库 |

Litestream 和 tarball 两者都要:前者丢失窗口秒级,后者可回滚到历史快照。Litestream 本身挂了不会自动
通知 —— 务必开启 `--metrics-addr` 并配好 OPERATE.md 中的 Litestream 告警。实测 litestream 占用
< 5% CPU、小变更下 < 1 MB/s 网络。

---

## 7. 从 GitHub 迁移

迁移对 GitHub 侧无破坏,可以长期并行后再切换。下文以组织 `acme` 为例。
API 调用一律用 forged PAT(`forged_pat_...`,在「设置 → 密钥」创建)走 `Authorization: Bearer`。

### 第 1 步:批量导入整个组织

```bash
FORGED="https://forge.example.com"
PAT="forged_pat_xxx"     # forged 管理员 PAT
GH_TOKEN="ghp_xxx"       # GitHub PAT(有私有仓库时需要 repo scope;不给则匿名限速 60 次/小时)

curl -fsS -X POST "$FORGED/api/import-from-github" \
  -H "Authorization: Bearer $PAT" -H "Content-Type: application/json" \
  -d "{\"org\":\"acme\",\"token\":\"$GH_TOKEN\",\"target_namespace\":\"acme\",
       \"include_private\":true,\"include_forks\":false,\"include_archived\":false,
       \"dry_run\":true}"
```

- 首次建议 `"dry_run": true` 预览,确认后去掉再执行;另有 `"name_prefix"` 过滤。
- 可分页枚举最多 1 万个仓库。接口在克隆开始前返回各仓库的 `queued`、`skipped` 或 `exists`，Rust 跳过已导入或正在导入的同名仓库。
- Rust 默认导入到当前用户。使用目标组织时，调用者需要具备该组织的仓库创建权限。站点管理员可指定其他有效用户的个人命名空间。发布时复核目标权限及存储配额。
- 批量响应包含每个已排队仓库的 `import_id`，通过 `GET /api/import/<id>` 查进度。`GET /api/imports` 返回调用者最近 30 条导入记录。每个 Rust 服务进程最多并发克隆 4 个仓库，单仓库克隆限时 30 分钟。
- 等价 CLI:`forge import-org acme --token $GH_TOKEN --target-namespace acme --include-private --dry-run`。
- 单个仓库导入(任意 git URL):`POST /api/import`,body `{"url":"...","name":"可选","token":"可选"}`,或 Web 的 `/import` 页面。

### 第 2 步:验证 tarball 下载

```bash
curl -fsS -u "admin:$PAT" "$FORGED/acme/engine/tar.gz/<sha>" | tar -tz | head
# 应看到 engine-<短sha>/package.json 这样的条目
```

支持的路由:`/<owner>/<name>/tar.gz/<ref>`、`/tarball/<ref>`、`/zipball/<ref>`(codeload 风格),
以及 `/<owner>/<name>/archive/<ref>.tar.gz|.zip`(GitHub 风格)。`<ref>` 可为分支、tag、完整或 ≥4 位短 SHA、
`HEAD`;**不要写 `refs/heads/...` 前缀**(与 codeload 行为一致,会 404)。
顶层目录 `<repo>-<短sha>/` 与 GitHub 一致,输出按字典序确定性生成,可作缓存键。

### 第 3 步:替换依赖 URL

```bash
find . -name package.json -not -path '*/node_modules/*' -print0 \
  | xargs -0 sed -i.bak 's|https://codeload.github.com/acme/|https://forge.example.com/acme/|g'
git diff --stat
rm pnpm-lock.yaml && pnpm install
```

私有仓库在 URL 中带凭证:`https://user:pat@forge.example.com/...`。若 pnpm 改走 `git+https` 解析导致
tarball 内 ENOENT,确保 URL 是 `/tar.gz/<sha>` 形式。

### 第 4 步(可选):npm 包迁到 forged registry

`package.json` 里设置组织范围的包名（如 `@acme/library`）和 `"publishConfig": { "registry": "https://forge.example.com/api/registry/npm/" }`，
然后 `pnpm publish`。只用 tarball URL 的内部 monorepo 可跳过。registry 认证见 USER_GUIDE.md 第 7 节。

### 第 5 步:CI

`.github/workflows/*.yml` 可直接放在仓库里由 forged 执行(也可用 `.forge/workflow.yaml`),支持范围见
USER_GUIDE.md 第 6 节。`runs-on: [self-hosted, ...]` 的 job 会派发给已注册的外部 runner。
Secrets 在仓库「设置 → CI secrets」重新录入。

### 第 6 步:切换 push 地址

```bash
# 直接切换
git remote set-url origin https://forge.example.com/acme/app.git

# 或过渡期双推一两周
git remote set-url --add --push origin git@github.com:acme/app.git
git remote set-url --add --push origin ssh://git@forge.example.com:2222/acme/app.git
```
