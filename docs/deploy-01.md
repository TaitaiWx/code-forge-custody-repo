# 部署 Forge

Forge 分别发布 Rust 二进制和 Web 静态包。单机默认使用 SQLite，可接入 PostgreSQL，多副本部署使用 PostgreSQL。二进制支持 Linux 和 macOS 的 amd64、arm64。

推送版本标签才会发布。GitHub 将 `v0.x.y` 和带预发布后缀的标签标为预发布版，安装时需显式指定标签。

## 安装

原生安装需要 Git 2.29+ 和 curl，合并队列需要 Git 2.38+。Linux 发行包使用 Debian 12 构建，需要兼容的 glibc 和 OpenSSL 3。

### 二进制与 systemd

运行 `bash deploy/install.sh --help` 查看安装选项。安装脚本验证发行包的 SHA-256，默认安装服务端 `forged`。用 `FORGED_BASE_URL` 指定内部发行镜像，用 `FORGED_VERSION` 固定版本。

```bash
export FORGED_BASE_URL=https://releases.example.com/forged
sudo env FORGED_BASE_URL="$FORGED_BASE_URL" bash ./deploy/install.sh
sudo env FORGED_BASE_URL="$FORGED_BASE_URL" FORGED_COMPONENT=web bash ./deploy/install.sh
# 首次同域安装，在 /etc/default/forged 中设置 FORGED_WEB_DIR=/usr/local/share/forged/web/current
sudo systemctl start forged
curl -fsS http://127.0.0.1:8080/readyz
```

Linux 上以 root 运行安装脚本会安装并启用 systemd 服务。
服务默认使用 `/var/lib/forged`，HTTP 监听 `127.0.0.1:8080`，Git SSH 监听 `:2222`。打开 `http://127.0.0.1:8080` 完成管理员设置，远程首装可用 SSH 端口转发。

从私有 GitHub Release 安装时，先用已登录的 `gh` 下载平台对应的二进制、Web 包和两份校验清单，再用 `FORGED_RELEASE_DIR` 指定下载目录。离线安装时可从联网机器复制该目录。以下以 Linux amd64 为例，将 `tag` 改为已发布的版本。

```bash
tag=vX.Y.Z
gh release download "$tag" --repo TaitaiWx/code-forge-custody-repo \
  --pattern SHA256SUMS-rust --pattern "forged-rust-$tag-linux-amd64" \
  --pattern SHA256SUMS-web --pattern "forged-web-$tag.tar.gz" --dir ./release
sudo env FORGED_RELEASE_DIR="$PWD/release" FORGED_VERSION="$tag" bash ./deploy/install.sh
sudo env FORGED_RELEASE_DIR="$PWD/release" FORGED_VERSION="$tag" FORGED_COMPONENT=web bash ./deploy/install.sh
# 同域部署时，在 /etc/default/forged 中设置 FORGED_WEB_DIR=/usr/local/share/forged/web/current
sudo systemctl start forged
```

手工安装 [systemd 样板](../deploy/forged.service) 时，先安装二进制并为服务账号创建有写权限的数据目录。首次启动前以该账号执行
`forged --data-dir /var/lib/forged init --admin admin --email admin@example.com`，再运行 `sudo systemctl daemon-reload` 和 `sudo systemctl enable --now forged`。
服务配置放在 `/etc/default/forged`。手工执行管理命令时，以服务账号运行，并加载该命令需要的同一套数据库与存储配置。

macOS 或无 root 环境按脚本打印的 `forged serve --migrate` 命令启动。设置 `FORGED_INSTALL_BIN_DIR` 可指定二进制目录，Linux root 也可用此选项仅安装二进制。

开发者可设置 `FORGED_COMPONENT=forge` 安装终端客户端，然后执行 `forge auth login --host https://forge.example.com`，按提示输入用户名和个人访问令牌。设置 `FORGED_COMPONENT=forged-runner` 安装 CI 执行器，注册和启动见 [独立 Runner](user-guide-03.md#启动独立-runner)。

源码构建需 Rust 1.94.1+、OpenSSL 开发库、libclang、Node 24 和 pnpm 11。执行 `make build` 构建 `./forged`，执行 `make run` 在 `./_data` 启动。
执行 `make forge`、`make runner` 可构建 CLI 和 Runner，`make release` 生成当前平台的发行包及校验清单。

### 独立更新 Web

- `make web` 只生成 `web/dist/`。`make package-web VERSION=v0.9.0` 将已构建的目录打包到 `dist/`，生成 `SHA256SUMS-web`。`make backend` 无需 Node。
- 单机可把 `FORGED_WEB_DIR` 指向专用的静态目录。首次设置后启动服务。此后使用 `FORGED_COMPONENT=web FORGED_VERSION=版本号 bash deploy/install.sh` 安装或回滚指定版本。安装器校验后原子替换 `current` 链接。自定义发布父目录用 `FORGED_INSTALL_WEB_DIR`。
- 使用独立静态服务器时留空 `FORGED_WEB_DIR`。同域网关将 API、Git、LFS、归档、发布下载、包仓库和健康检查转发到 Rust。静态源站提供页面、`/assets/` 和 `/api-docs/`，缺失的资源返回 404。页面导航回退到 `index.html`，入口页每次重新验证，`/reset` 和 `/verify-email` 禁止缓存和发送引用来源。仅带内容哈希的资源长期缓存，先上传资源再切换入口，回滚窗口保留旧资源。
- Docker 的 `rust-api` 目标仅包含后端，`docker build --target web-assets --output type=local,dest=./dist/web .` 导出前端。默认 `rust-runtime` 在独立镜像层附带静态目录，供 Compose 单机使用。

### Docker Compose

```bash
docker compose up -d --build --wait
```

基础配置使用 SQLite 和 `forged-data` 卷，默认将 HTTP 和 SSH 端口发布到宿主机回环地址。要修改发布地址或端口，设置 `FORGED_HTTP_PUBLISH` 和 `FORGED_SSH_PUBLISH`。并行部署时，用 `-p` 区分项目与数据卷。

全新部署可启用配套的 PostgreSQL 16。首次生成两组密码，后续启动和升级复用同一份环境文件。

```bash
(set -C; umask 077; printf 'FORGED_POSTGRES_PASSWORD=%s\nFORGED_POSTGRES_ADMIN_PASSWORD=%s\n' \
  "$(openssl rand -hex 24)" "$(openssl rand -hex 24)" > .env.postgres.local)
docker compose --env-file .env.postgres.local \
  -f docker-compose.yml -f docker-compose.postgres.yml up -d --build --wait
```

初始化脚本在空 `postgres-data` 卷中创建应用角色并启用 `citext`。Forge 通过 Compose 内部网络访问 `postgres:5432`，数据库端口默认无宿主机映射。Forge 使用普通数据库角色，超级用户密码仅交给 PostgreSQL。更换密码时同步修改数据库角色及环境文件。
连接已有 PostgreSQL 时只使用基础 Compose 文件，在环境文件设置 `FORGED_DB_DRIVER=postgres` 和 `FORGED_DATABASE_URL`。连接地址必须从 Forge 容器可达。

启动后打开 `http://127.0.0.1:8080` 创建管理员，也可先用对应项目参数执行 `docker compose run --rm forged init --admin admin --email admin@example.com`。升级保留项目名、数据卷、数据库连接和已有容器 UID/GID。查看日志用 `docker compose logs -f forged`。

## 对外访问与 CI

生产环境由反向代理终结 HTTPS。[Nginx 样板](../deploy/nginx.conf.example) 提供 Git 推送大小、流式日志和内网指标配置，也可用 [Caddy 样板](../deploy/Caddyfile.example)。代理需原样传递子组路径中的 `%2F`。

```dotenv
FORGED_PUBLIC_URL=https://forge.example.com
FORGED_SSH_PUBLIC_HOST=forge.example.com:2222
FORGED_TRUSTED_PROXY_CIDRS=127.0.0.1/32,::1/128
```

`FORGED_PUBLIC_URL` 用于外部链接、CI、LFS 和登录回调。所有副本使用同一公开地址。通行密钥绑定该地址的主机名，更换主机名后需要重新注册。
仅在本机使用时可设为 `http://localhost:8080` 并通过同一地址访问。局域网共享时使用客户端信任的 HTTPS 站点和稳定主机名。通行密钥不接受 IP 地址。
`FORGED_TRUSTED_PROXY_CIDRS` 填 Forge 实际看到的受信任代理地址。上例适用于直接通过回环地址连接的代理，Compose 网桥环境使用实际地址。

systemd 和 Compose 默认由独立 Runner 执行作业。注册作用域和标签匹配的 Runner，并确保 Runner 和 Docker 作业容器能访问 Forge。沿用发行镜像环境变量，执行 `FORGED_COMPONENT=forged-runner bash ./deploy/install.sh` 安装。 [启动独立 Runner](user-guide-03.md#启动独立-runner)

仅可信自托管环境可用 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=false` 和 `FORGED_CI_LOCAL_RUNNER_DIR` 启用本机执行。目录由服务账号持有且每节点独立。
`FORGED_CI_DOCKER=false` 以服务账号在宿主环境执行 shell 作业，基础 Compose 使用该模式。使用 Docker 时，守护进程须能以同一路径访问工作目录。作业可达地址可通过 `FORGED_CI_LOCAL_JOB_API_URL` 指定。

### 邮件与静态站点

在可信 HTTPS 或本机连接中进入「管理后台 → 系统 → 邮件投递」。填写 SMTP 地址、加密方式、端口、发件地址及用户可访问的 Forge 链接地址。需要认证时填写用户名和授权码。启用并保存后可给当前管理员发送测试邮件。更换服务器、端口、加密方式或账号需重新输入密码，清空用户名可移除密码。

后台保存的配置优先于环境变量，停用也会生效，无需重启。邮件链接地址不改变通行密钥绑定。备份时妥善保存数据库和数据目录中的 `.internal_token`，所有副本共用密钥。

Pages 站内预览禁用脚本。需要脚本时，给公开站点分配独立域名，在各副本设置 `FORGED_PUBLIC_URL` 和 `FORGED_PAGES_DOMAINS=docs.example.net=42`，其中 42 为仓库 ID，多组用逗号分隔。配置 DNS、HTTPS 和保留 Host 的反向代理，重启后在仓库设置允许匿名访问。站点域名仅服务该仓库的静态文件，与 Forge 主机名不能相同或互为父子域。建议使用独立的注册域，避免共享 Cookie。

### 常用配置

| 变量 | 用途 |
| --- | --- |
| `FORGED_DATA_DIR`、`FORGED_HTTP_ADDR`、`FORGED_SSH_ADDR` | 数据目录和监听地址。命令的 `--data-dir` 优先于环境变量。 |
| `FORGED_CI_PROTECT_SECRETS`、`FORGED_CI_WORKERS` | 仓库 CI 密钥保护与本机并发。启用保护前应设置发布分支的审批、禁止强推及删除。 |
| `FORGED_LOG_RETAIN_DAYS`、`FORGED_ARTIFACT_RETAIN_DAYS`、`FORGED_CACHE_RETAIN_DAYS` | CI 日志、制品与扫描报告、缓存的保留期，默认分别为 30、30、7 天。 |
| `FORGED_SMTP_HOST`、`FORGED_SMTP_PORT`、`FORGED_SMTP_USERNAME`、`FORGED_SMTP_PASSWORD`、`FORGED_SMTP_FROM` | 密码重置、邮箱验证及通知。端口默认 587，使用 STARTTLS。设置 `FORGED_SMTP_TLS=true` 使用隐式 TLS。 |
| `FORGED_AI_API_KEY`、`FORGED_AI_BASE_URL`、`FORGED_AI_MODEL` | OpenAI 兼容 AI 服务。配置密钥后启用。 |
| `FORGED_OTEL_EXPORTER`、`FORGED_OTEL_ENDPOINT`、`FORGED_OTEL_HEADERS`、`FORGED_OTEL_SAMPLE` | 可选追踪。OTLP 使用 HTTP/protobuf，采样比例为 0 到 1。 |
| `FORGED_PUSH_MIRROR_ORIGINS`、`FORGED_WEBHOOK_PUBLIC_ONLY` | 推送镜像允许来源列表，以及 Webhook 公网限制。多个副本使用同一配置。 |

OIDC 使用 `FORGED_OIDC_PROVIDERS` 和对应的 `FORGED_OIDC_<NAME>_ISSUER`、`_CLIENT_ID`、`_CLIENT_SECRET`，回调路径是 `/api/auth/oidc/<name>/callback`。
SAML 使用 `FORGED_SAML_PROVIDERS` 及每个提供方的 `_METADATA_URL` 或 `_METADATA_XML`、`_CERT_PATH`、`_KEY_PATH`，可用 `forged saml-keygen --out=/etc/forged` 生成 SP 证书。元数据及 ACS 路径分别为 `/api/auth/saml/<name>/metadata` 和 `/api/auth/saml/<name>/acs`。
环境变量中的提供方名称大写，连字符换为下划线。已有同邮箱账号在「账户 → 外部身份」主动绑定。
LDAP 使用 `FORGED_LDAP_URL`、`FORGED_LDAP_BIND_DN`、`FORGED_LDAP_BIND_PASSWORD`、`FORGED_LDAP_USER_SEARCH_BASE`，用 LDAPS 或设置 `FORGED_LDAP_STARTTLS=true`。私有 CA 通过 `FORGED_LDAP_CA_FILE` 指定。

## PostgreSQL

PostgreSQL 要求 13+，Compose 和发布验收使用 16。由 DBA 在目标数据库创建普通应用角色、指定数据库所有者并启用 `citext`。以下示例在数据库主机执行，也可用托管服务的等效操作。

```bash
sudo -u postgres createuser --pwprompt --no-superuser --no-createdb --no-createrole forged
sudo -u postgres createdb --owner=forged forged
sudo -u postgres psql -v ON_ERROR_STOP=1 --dbname=forged -c 'CREATE EXTENSION IF NOT EXISTS citext'
```

让数据库监听 Forge 实际可达的地址。在防火墙和 `pg_hba.conf` 允许 Forge 节点的来源地址，并验证 TLS 证书与连接主机名。原生服务在 `/etc/default/forged` 设置以下变量，初装按上文启动。采用手工 unit 时，启动前可用同一配置运行 `forged schema migrate`。

```dotenv
FORGED_DB_DRIVER=postgres
FORGED_DATABASE_URL=postgres://forged:REPLACE_WITH_URL_ENCODED_PASSWORD@db.example.com:5432/forged?sslmode=verify-full
```

备份和恢复需要对应版本的 `pg_dump` 与 `pg_restore`，官方镜像内置 PostgreSQL 16 客户端。 [备份与恢复](operate-02.md#备份与恢复)

### PostgreSQL 主备切换

将连接指向可写主库入口，或列出同一集群的多个主机。

```bash
export FORGED_DATABASE_URL='postgres://forged@pg-a.example.com:5432,pg-b.example.com:5432/forged?sslmode=verify-full&connect_timeout=2'
```

按实际环境提供密码与受信任的 CA。Forge、转储和恢复默认选择可写连接，连接串中的 `target_session_attrs` 优先于 `PGTARGETSESSIONATTRS`。数据库集群负责隔离旧主、提升备库并控制复制延迟。Forge 验证新主库可写且数据库版本匹配后切换连接池。负载均衡使用 `/readyz` 摘除未就绪节点。重试失败的写请求前先确认上一次是否已提交。

### SQLite 迁移到 PostgreSQL

1. 在 SQLite 模式下用目标 Forge 版本完成数据库升级。停止 Forge、Runner 和其他写入者，备份完整数据目录。
2. 按上文准备空 PostgreSQL 库、应用角色和 `citext`。迁移前保持目标库空置并暂停应用启动。
3. 以服务账号加载目标连接地址并执行以下命令。迁移只读 SQLite，在 PostgreSQL 事务中导入并调整 ID 序列。

```bash
FORGED_DATABASE_URL="$TARGET_DATABASE_URL" forged --data-dir /var/lib/forged migrate-db
```

4. 更改服务的数据库配置，使用原数据目录启动。在开放写入前验证登录、私有 Git、PR 和历史制品读取。
5. 开放写入前可停机切回原 SQLite 配置和数据目录。开放写入后，先核对并处理 PostgreSQL 的新增写入和相关文件。

## 多副本与共享存储

- 所有 Forge 节点共享 PostgreSQL、公开 URL、SSH 地址、`.internal_token` 和 `ssh_host_ed25519`。现有安装沿用原密钥，以保留 CI 密钥解密能力和 SSH 指纹。
- 将同一可写 POSIX 卷挂载到各节点的 `<data-dir>/repos`，将共享包仓库卷挂载到 `<data-dir>/registry`。挂载在服务启动前就绪，服务账号的 UID/GID 一致，卷支持跨节点文件锁和原子重命名。迁移时停写并复制整个目录，保留 `repos/.forged-push-outbox` 及仓库布局记录。
- 为 LFS、CI 制品、CI 缓存和发布附件配置共同的 `FORGED_S3_BUCKET`、`FORGED_S3_PREFIX`，启用 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=true`。S3 兼容服务设置 `FORGED_S3_ENDPOINT`，使用 AWS S3 时设置 `AWS_REGION`。通过 AWS 凭证链提供对应前缀的读写、删除和中止分片上传权限。Git 和包仓库继续使用 POSIX 卷。
- 所有节点就绪后，通过负载均衡逐节点验收私有仓库、受保护分支、包上传续传与对象读写。 [生产拓扑验收](operate-02.md#生产拓扑验收)

迁移已有 LFS、CI 制品和发布附件时，停止全部 Forge、Runner 和其他写入者，备份数据库、目录和对象桶。以服务账号加载数据库及 S3 配置。

```bash
forged --data-dir /var/lib/forged migrate-objects --to=s3
```

命令校验对象后更新元数据，保留源副本，可重跑。验收历史对象和新上传。回切时再次停写，保留 S3 配置执行 `--to=local`，验证后移除 S3 配置。CI 缓存可按原位置读取至过期。

## 升级与回退

首次安装使用独立数据目录和空的 SQLite 数据库或 PostgreSQL schema。`forged schema status` 显示数据库迁移记录。已有 `0001_initial_schema.sql` 基线的实例按下列步骤依次应用待执行的迁移，包括 `0002_lfs_locks.sql` 和 `0003_artifact_delivery.sql`。遇到未知迁移时先停止升级，在隔离环境核对备份和结构，禁止直接改写迁移记录。

1. 记录原版本、镜像摘要、服务配置、卷路径和容器 UID/GID。排空或取消在途 CI，在维护窗口停止所有 Forge 副本、Runner、镜像同步及外部写入。
2. 保留原二进制或镜像，备份数据库、完整数据目录和对象桶。PostgreSQL 使用目标一致的数据库转储或 PITR 恢复点。将快照保存到独立存储。 [备份与恢复](operate-02.md#备份与恢复)
3. 替换二进制或镜像，用目标版本和现有数据库配置执行 `forged --data-dir /var/lib/forged schema migrate`。自动安装的 systemd 服务和 Compose 可在启动时应用迁移。升级所有写入节点和 Runner 后再恢复业务。
4. 检查 `/readyz`、登录、私有 Git、PR、CI 和升级前的对象读取。

Compose 保留原 `-p`、`-f`、`--env-file` 参数，先 `stop forged`，用原镜像执行备份，再用目标镜像 `run --rm forged schema migrate`。启用 PostgreSQL 的项目保留数据库进程供转储及迁移连接。旧容器的 UID/GID 可由 `docker compose exec -T forged id` 获得，在新环境以 `FORGED_CONTAINER_USER=UID:GID` 沿用原非 root 身份。

**回退会丢失升级快照之后的写入。** 先停写并隔离升级后的数据库、文件和对象数据，再恢复同一快照的数据库、Git 卷、对象和密钥，用原配置与原版本启动。使用绝对路径保存的附件需恢复到原目录。

有上一稳定发行版后，用其二进制和候选版本做隔离升级演练。

```bash
FORGED_TEST_PREVIOUS_BINARY=/path/to/previous/forged \
  BINARY=./forged ./backend/tests/acceptance/test-install-and-upgrade.sh
```

PostgreSQL 演练设置 `FORGED_DB_DRIVER=postgres`，为 `FORGED_DATABASE_URL` 和 `FORGED_TEST_RESTORE_DATABASE_URL` 准备两个独立空库。

### 内网 CI 机更新

前后端共用受保护 `main` 的触发路径，分别构建。Agent 每 5 秒检查两条推送流水线，只有两个制品的提交哈希一致且构建输入仍与 `main` 一致时才允许切换。

在 Linux 主机上用 [forged-agent.service](../resources/systemd/forged-agent.service) 托管现有 Forge。默认容器 `forged` 使用 PostgreSQL、`--restart=no`、网络 `forged-net`、卷 `forged-data:/data`、端口 `18080:8080` 和 `12222:2222`。将 `/var/lib/forged-ci-update/web` 只读挂载到 `/srv/forged-web`，让 `current` 软链接指向同目录下以提交哈希命名的站点，设置 `FORGED_WEB_DIR=/srv/forged-web/current`。

Web 发布校验提交和文件哈希后原子切换目录，首页探测失败自动回滚。保留上一版的哈希资源，供已打开的页面继续按需加载。两个制品都通过校验才切换。就绪检查或首页探测失败时恢复上一个容器和页面。

首次启用前，在维护窗口装好支持 `forged ci-drain` 的服务端。将容器的 `org.opencontainers.image.revision` 标签设为编译时使用的完整提交哈希，确保与 `/api/health` 返回的 `version` 一致，并保留该提交的 Git 历史。

Agent 比较运行版本与候选版本的 `backend/crates/forged-store/migrations/postgres` 目录哈希，能识别同一编号的 SQL 改写。制品验签后，Agent 用构建生成的镜像 ID 执行自检、查询数据库和创建容器。新旧版本的 `schema status` 必须一致，迁移记录从 1 开始严格递增，且没有待执行或未知迁移。迁移目录或记录不兼容时阻止本次发布，按上文维护窗口流程备份和升级。此检查无法识别绕过迁移记录直接执行的 DDL。

部署复用现有 PostgreSQL、Git 数据卷和 Runner，切换前通过当前容器的 `forged ci-drain` 持有 PostgreSQL 排他事务锁，暂停新领单。有运行中作业或残留作业容器时退出并等待下次检查，进程结束后自动释放锁。新容器以 `serve` 启动，不执行迁移。连续三次就绪后核对镜像 ID、服务版本和首页，失败时恢复旧容器，并等待新流水线通过后再部署。

在发布机用 `docker build --target rust-runtime-base -t forged-runtime:24.04 .` 准备运行镜像。将仅读取源码仓库的服务账号令牌保存在 `/etc/forged-ci-update/forge-token`，由 systemd 的 `LoadCredential` 提供给更新服务。GitHub Actions 独立运行其 CI。

在 Agent 上设置 `FORGED_ENCRYPT_BACKUPS=true`，下次服务端切换自动挂载 `/etc/forged/backup.passphrase` 到 `/run/secrets/forged-backup`。仅允许运行账号读取，口令在独立位置托管。后续自动更新会保留此只读挂载。

构建机用 `ssh-keygen -t ed25519` 生成独立签名密钥。只为受信的 Rust 和 Web 构建 Runner 配置 `LoadCredential=artifact-key:/etc/forged/artifact-key` 和 `Environment=FORGED_RUNNER_SIGN_REPOSITORY=admin/code-forge-custody-repo`。将公钥独立分发到部署机 `/etc/forged/allowed_signers`，每行以 `forge-build ` 开头再接 OpenSSH 公钥。Runner 仅对指定仓库 main 推送中声明 `sign: 'true'` 的制品签署 SHA256SUMS。签名绑定制品名、作业号和提交，Agent 拒绝未签名、篡改或重放的归档。

在每个 Forge 服务端的 `$FORGED_DATA_DIR/artifact-signers/<仓库数字ID>.pub` 放置该仓库的 OpenSSH 公钥，文件仅含一行公钥，不加 `forge-build` 前缀。让服务账号只读。私钥仅留在受信 Runner 的凭据目录。未设公钥时仍可下载，验签、关联制品发布及制品部署会被拒绝。轮换前确认历史制品的回滚计划，服务器每次按当前公钥验签。

首次安装从可信源码构建 Agent 和 Runner，放入 `/usr/local/lib/forged-host/<提交>/`，建立同目录 `current` 相对软链接。Agent 和各 Runner 单元使用 `current/` 下的程序，保留原参数。服务端和 Web 自动切换。宿主组件由维护者执行下列命令，检查新服务端版本、签名并排空 CI，逐一重启运行中的 Runner 和 Agent，失败回退。更新前保留上一版。

```bash
sudo ln -s /usr/local/lib/forged-host/current/forged-agent /usr/local/bin/
sudo install -m 0644 resources/systemd/forged-agent.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemd-run --wait --pipe --collect -p User=fwx \
  -p LoadCredential=forge-token:/etc/forged-ci-update/forge-token \
  -p LoadCredential=allowed-signers:/etc/forged/allowed_signers \
  -E STATE_DIRECTORY=/var/lib/forged-ci-update /usr/local/bin/forged-agent --check
sudo systemctl enable --now forged-agent.service
sudo systemd-run --wait --pipe --collect \
  -p LoadCredential=allowed-signers:/etc/forged/allowed_signers \
  -p LoadCredential=forge-token:/etc/forged-ci-update/forge-token \
  -E STATE_DIRECTORY=/var/lib/forged-ci-update /usr/local/bin/forged-agent --sync-host "$COMMIT"
```

`--check` 只读验证运行中的服务版本、当前迁移记录、迁移目录哈希、前端首页、main 对应流水线和制品。候选镜像的数据库检查在实际更新时执行。用 `journalctl -u forged-agent` 查看日志。`systemctl stop forged-agent` 同时停止 Forge，维护前先排空 CI。启动时若有未完成的切换，Agent 会恢复原容器和 Web 目录并检查就绪状态。systemd 监控 Agent 的 45 秒 Watchdog 心跳。

监督服务每 5 秒检查容器。进程退出会启动容器，HTTP 在启动宽限期结束后连续三次无法通过 `/livez` 会触发重启。两种恢复共用一分钟的频率限制，发布切换期间暂停恢复。`/readyz` 用于部署验收和依赖告警。

## SQLite 持续复制

单机 SQLite 可用 Litestream 0.5+ 持续复制数据库。仍需为 `repos/`、`registry/`、对象与密钥保留同恢复点的备份。

```bash
forged replicate --data-dir=/var/lib/forged --config-only \
  's3://forge-backup/sqlite?region=us-east-1' | sudo tee /etc/litestream.yml
sudo systemctl enable --now litestream
litestream status -config /etc/litestream.yml
backend/tests/acceptance/test-litestream-recovery.sh s3
```

S3 兼容服务在副本 URL 加 `endpoint` 和 `forcePathStyle=true`。SFTP 用 `--sftp-key` 和 `--sftp-host-key-file` 指定私钥和已核对的主机公钥。独立运行可用 `forged replicate --metrics-addr=:9090` 加副本 URL 启用指标。

恢复演练的 `s3` 和 `sftp` 模式通过 Docker 启动真实的存储服务。仅验证本地文件恢复时，运行 `backend/tests/acceptance/test-litestream-recovery.sh file`。

恢复端没有 Litestream 配置时，可提供存储凭据和副本 URL，输出到尚未存在的文件。 [恢复步骤](operate-02.md#litestream-恢复)

```bash
litestream restore -o /var/lib/forged/forged.db.restored \
  's3://forge-backup/sqlite?endpoint=https://minio.example.com&forcePathStyle=true'
```

## 从 GitHub 导入仓库

用网页 `/import` 导入单仓库。批量导入先预览，再去掉 `--dry-run` 执行。目标组织需已创建，且当前账号有创建仓库权限。

```bash
forge import-org acme --token "$GH_TOKEN" --target-namespace acme --include-private --dry-run
```

在网页导入记录或 `GET /api/import/<id>` 查看进度，用 `forge repo verify-migration origin forge` 核对两端默认分支、分支名和标签对象。源端引用缺失或不同会返回非零，额外的目标引用只列出。
Git 引用核对完成后，可用目标仓库管理员身份导入 GitHub 讨论和发布。先运行 `gh auth login` 和 `forge auth login`，私有源只能导入私有仓库。

```bash
forge repo import-history acme/app --github acme/app --dry-run
forge repo import-history acme/app --github acme/app
```

预览只统计源数据。正式导入按批提交，重复执行跳过已导入记录，不覆盖后续编辑。同号 Issue 或 PR 自动分配本地编号，详情页保留原链接。行内评论按文件和行号归入讨论。关闭和合并的 PR 按原始提交比较，目标库缺少对象时仍可阅读讨论。审批结论、标签和正文中的外链附件不随讨论迁移。

默认导入全部发布和发布附件。`--release-tag v1.0` 仅限制发布范围。附件逐个落盘中转，预留最大单个附件的临时空间。Forge 流式回读计算 SHA-256，校验不增加下载次数。同名内容冲突会停止导入。切换前另行核验 LFS 对象、迁移工作流和依赖 URL、重录 CI 密钥，验证 Runner 后用 `git remote set-url origin https://forge.example.com/acme/app.git` 切换。 [API 认证](api-04.md#认证)

## 用 Forge 构建 Forge

将源码导入 Forge 私有仓库，保留分支和标签。保护 `main`，要求经合并请求评审，并禁止强推和删除。日常构建使用三套无网卡 Cocoon 快照。每次作业克隆独立磁盘，结束即销毁。构建机须支持 KVM，将 `/var/lib/forge-cocoon` 挂载为支持 reflink 的独立 XFS 或 Btrfs 卷。快照和克隆应在同一文件系统。

| 快照 | 仓库专属标签 | vCPU | 内存 MiB | 磁盘 MiB | 内容 |
| --- | --- | ---: | ---: | ---: | --- |
| forge-rust | forge-rust | 3 | 6144 | 35840 | Rust 工具链和锁定依赖，UID 1001、GID 1002 |
| forge-web | forge-web | 2 | 3072 | 15360 | Node、pnpm 及预热的离线依赖，UID 1000 |
| forge-osv | forge-osv | 2 | 3072 | 15360 | Semgrep 规则和 OSV 离线库，UID 1000 |

从受信工具链镜像导出根文件系统。Rust 使用 `make rust-ci-cache RUNNER_UID=1001 RUNNER_GID=1002`。Web 构建 `web-ci` 时通过 `PNPM_STORE_BASE` 提供已预热的 store。每次变更依赖、扫描规则或漏洞库后重新制备快照。以 web 为例，准备阶段在镜像构建机执行下列命令。

```bash
id=$(docker create --network none forged-ci-web:node24-pnpm11.23.0 /bin/sh)
docker export "$id" | gzip -1 > web.tgz
docker rm "$id"
```

以 `forge-vm` 在具备 CPU 委派的服务中运行 `make -C deps/cocoon linux-snapshot PROFILE=web ROOTFS=/path/to/web.tgz SNAPSHOT=forge-web`。使用已安装 Agent 的 `forge-debian:13`、兼容客户机的 socat 和与 Runner 相同的 Cocoon 目录。另两套使用 `PROFILE=rust`、`PROFILE=osv`。轮换时先用新名称制备和验证，随后切换模板。运行期无需 Docker 守护进程参与作业。

每个角色单独注册仓库 Runner，标签为 `self-hosted,cocoon,linux,amd64` 加表中的专属标签。将 [服务单元](../resources/systemd/forged-runner@cocoon.service) 安装为 `forged-runner@cocoon-web.service` 等实例，按 [Runner 配置](user-guide-03.md#启动独立-runner) 提供凭据和环境。Linux 构建实例设置 `FORGED_RUNNER_GUEST_EXEC=/usr/local/bin/forge-exec`、`FORGED_RUNNER_VSOCK_API=1`，将客户机回环端口经 vsock 转发到宿主 Forge。只为 Rust 和 Web 加载签名凭据。作业以普通用户运行，签名在宿主机完成。

合并队列可指定 `.forge/workflows/security.yaml`，将 `sast` 和 `dependencies` 设为必需报告。Rust 按候选变更测试受影响的包及其工作区反向依赖，公共构建配置变化时测试整个工作区。前端变更执行生产构建、类型检查和单元测试。推送 `main` 会触发构建，也可在仓库的「流水线」手动运行。各作业由 Runner 从 Forge 获取指定提交。`.forge/workflows/web.yaml` 构建 `forge-web`，忽略 `web/e2e/`。`.forge/workflow.yaml` 构建 `forge-linux-amd64`，下载二进制核验版本、提交和 SHA-256，执行 `forged self-test`。部署由独立的更新服务负责。 [启动独立 Runner](user-guide-03.md#启动独立-runner)
