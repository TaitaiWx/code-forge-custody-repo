# 部署 forged

forged 是单二进制(Go + 内嵌 React,无 CGO),默认用 SQLite,不依赖外部数据库或 Redis,
任何 Linux/macOS amd64/arm64 机器都能跑。本文覆盖:安装、反向代理、配置参考、Postgres、
高可用(Litestream)、从 GitHub 迁移。日常运维见 [OPERATE.md](OPERATE.md)。

- [1. 安装](#1-安装)
- [2. 反向代理与 FORGED_PUBLIC_URL](#2-反向代理与-forged_public_url)
- [3. 配置参考(环境变量)](#3-配置参考环境变量)
- [4. 数据目录布局](#4-数据目录布局)
- [5. 可选:PostgreSQL 后端](#5-可选postgresql-后端)
- [6. 高可用:Litestream 持续复制](#6-高可用litestream-持续复制)
- [7. 从 GitHub 迁移](#7-从-github-迁移)

---

## 1. 安装

服务监听:HTTP / Web UI / Smart-HTTP git → `:8080`;SSH git → `:2222`。
首次启动 `forged serve` 会自动建库,浏览器打开后走首次设置(创建 admin);
也可以先用 `forged init` 在 CLI 里建 admin。

### A. 安装脚本(Linux 服务器)

```bash
# 内部制品库地址通过 FORGED_BASE_URL 指定(默认指向 GitHub releases),FORGED_VERSION 固定版本
curl -fsSL <内部地址>/install.sh | sudo FORGED_BASE_URL=<内部 releases 地址> bash
sudo systemctl start forged
```

`scripts/install.sh` 会:探测 OS/arch → 下载二进制 → `forged self-test` → `forged install`
(建 `forged` 系统用户、装到 `/usr/local/bin`、写 systemd unit、开机自启)。

### B. 手工装二进制(气隙网络)

```bash
scp forged-<ver>-linux-amd64 root@server:/tmp/forged
ssh root@server
chmod +x /tmp/forged && /tmp/forged self-test   # 启动→ping /api/health→退出
/tmp/forged install --yes                        # 可选 --data-dir / --user / --binary
systemctl start forged
```

### C. 手工 systemd(已有运维流程 / 需要细粒度控制)

```bash
sudo install -m 0755 forged /usr/local/bin/forged
sudo useradd -r -s /usr/sbin/nologin -d /var/lib/forged forged
sudo install -d -o forged -g forged /var/lib/forged
sudo -u forged /usr/local/bin/forged init -data-dir /var/lib/forged -admin admin -email admin@example.com
sudo install -m 0644 deploy/forged.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now forged
curl http://127.0.0.1:8080/api/health
```

`deploy/forged.service` 已带 `ProtectSystem=strict` 等加固项,环境变量放 `/etc/default/forged`
(unit 里 `EnvironmentFile=-/etc/default/forged`)。若 `/readyz` 报 `git_cli: fail`,
在 unit 里补 `Environment=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`。

### D. Docker Compose

```bash
docker compose build                       # 多阶段构建,约 3 分钟
docker compose run --rm forged init -admin admin -email admin@example.com
docker compose up -d
docker compose logs -f forged
```

数据在 `forged-data` 命名卷(挂到 `/data`)。compose 默认 `FORGED_CI_DOCKER=false`
(不挂宿主 docker socket,CI 走 exec)。

### E. 源码构建

需要 Go 1.26、Node 20、pnpm。

```bash
make build                 # web + backend → ./forged
./forged self-test
make run                   # 等价于 init + serve,数据在 ./_data
```

### 升级

```bash
# systemd
sudo -u forged forged backup --data-dir=/var/lib/forged /backup/pre-upgrade-$(date +%F).tar.gz   # 先备份
sudo systemctl stop forged
sudo install -m 0755 forged /usr/local/bin/forged
sudo systemctl start forged

# Docker
git pull && docker compose build && docker compose up -d
```

数据库迁移(`internal/store/migrations/NNNN_*.sql`)启动时自动按序应用,只前进不回滚。

---

## 2. 反向代理与 FORGED_PUBLIC_URL

forged 自身**不做 TLS**。生产环境套一层反向代理来终结 HTTPS、限制 `/metrics` 只对内网开放、
放大 git push 的 body 上限。样板:`deploy/Caddyfile.example`、`deploy/nginx.conf.example`
(nginx 样板已含 `client_max_body_size 1024m`、`proxy_read_timeout 600s`、`/metrics` 内网 allow)。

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
```

未设置时 forged 回退读取 `X-Forwarded-Proto` + `X-Forwarded-Host`(Caddy 默认会传),
再回退到请求 Host。两者都有时 `FORGED_PUBLIC_URL` 优先。

---

## 3. 配置参考(环境变量)

全部来自 `backend/internal/config/config.go` 等处的实际读取。`forged serve` 启动时会校验
(监听地址、端口、URL 格式、备份目标格式、LDAP CA 文件),所有错误一次列出。

### 基础

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_DATA_DIR` | `.` | 数据目录(所有子命令也可用 `--data-dir`,flag 优先) |
| `FORGED_HTTP_ADDR` | `:8080` | HTTP 监听 |
| `FORGED_SSH_ADDR` | `:2222` | SSH 监听 |
| `FORGED_PUBLIC_URL` | — | 对外 URL,见第 2 节 |
| `FORGED_SSH_PUBLIC_HOST` | 由 PUBLIC_URL 推导 | SSH clone URL 里的 host[:port] |
| `FORGED_RATE_LIMIT_RPS` / `_BURST` | `30` / `60` | 每客户端 API 限速(须为正数) |
| `FORGED_DISABLE_RATE_LIMIT` | — | **仅测试用**,生产禁止设置(启动会打警告) |

### 数据库

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_DB_DRIVER` | `sqlite` | `sqlite` 或 `postgres` |
| `FORGED_DATABASE_URL` | — | `postgres://...`;只设此项且以 `postgres://` 开头即自动选 Postgres |

### CI

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_CI_DOCKER` | `true` | `false` 时用宿主 shell 执行;docker 不可达时也会自动回退 exec |
| `FORGED_CI_WORKERS` | `2` | 并发 CI worker 数(≥1) |
| `FORGED_LOG_RETAIN_DAYS` | `30` | CI 日志保留天数 |
| `FORGED_ARTIFACT_RETAIN_DAYS` | `30` | CI artifact 保留天数 |

### 备份与存储

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_BACKUP_SCHEDULE_HOURS` | `24` | 自动备份间隔,`0` 禁用 |
| `FORGED_BACKUP_RETAIN` | `7` | 保留最近 N 份,`0` 全保留 |
| `FORGED_BACKUP_PASSPHRASE` | — | 设置后自动/后台备份加密为 `.tar.gz.enc`;`forged restore` 和后台校验用它解密(见 OPERATE.md 第 2 节) |
| `FORGED_BACKUP_TARGETS` | — | 逗号分隔,`rsync:user@host:/path` 或 `s3:bucket/prefix`;每小时把最新备份推送过去(s3 需宿主有 `aws` CLI) |
| `FORGED_TRASH_RETAIN_DAYS` | `30` | 软删除仓库/用户的回收站保留期 |

### 邮件(SMTP)

`FORGED_SMTP_HOST`、`FORGED_SMTP_PORT`(默认 587)、`FORGED_SMTP_USERNAME`、`FORGED_SMTP_PASSWORD`、
`FORGED_SMTP_FROM`、`FORGED_SMTP_TLS`(`true` = 隐式 TLS)。用于密码重置、邮箱验证、通知。
后台 `/api/admin/test-smtp` 可发测试邮件。

### AI(OpenAI 兼容,内置于二进制)

| 变量 | 默认 | 说明 |
|---|---|---|
| `FORGED_AI_API_KEY` | — | 不设则 AI 功能全部关闭(接口返回 503) |
| `FORGED_AI_BASE_URL` | `https://api.deepseek.com/v1` | 任意 OpenAI 兼容端点 |
| `FORGED_AI_MODEL` | `deepseek-chat` | 模型名 |
| `FORGED_AI_AUTO_REVIEW_PRS` | 关 | `true` 时新 PR 自动 AI review(跳过 draft) |
| `FORGED_AI_AUTO_DIAGNOSE_FAILURES` | 关 | `true` 时 CI job 失败自动诊断 |

### 单点登录

OIDC 与 SAML 也可以在管理后台 `/admin/sso` 运行时增删,无需重启;环境变量方式如下。

```bash
# OIDC(Keycloak / Casdoor / Google 等);名称中的 - 转为 _ 并大写
FORGED_OIDC_PROVIDERS=keycloak
FORGED_OIDC_KEYCLOAK_ISSUER=https://sso.example.com/realms/main
FORGED_OIDC_KEYCLOAK_CLIENT_ID=forged
FORGED_OIDC_KEYCLOAK_CLIENT_SECRET=...
FORGED_OIDC_KEYCLOAK_DISPLAY="公司 SSO"
# IdP 回调地址:https://forge.example.com/api/auth/oidc/keycloak/callback
# 仅当 IdP 返回 email_verified=true 时才按邮箱关联已有本地账号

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

### 可观测性(OpenTelemetry)

`FORGED_OTEL_EXPORTER`(`otlp` | `stdout` | `off`,默认 off)、`FORGED_OTEL_ENDPOINT`(如 `collector:4318`)、
`FORGED_OTEL_HEADERS`(`k=v,k2=v2`)、`FORGED_OTEL_SAMPLE`(0.0–1.0)。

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
├── ci-cache/                   # CI 工作目录 + actions/cache 兼容缓存
├── artifacts/                  # CI artifacts
├── release-assets/             # Release 附件
├── backups/forged-*.tar.gz     # 自动备份
├── ssh_host_ed25519            # SSH host key —— 换机必须带走
└── .internal_token             # 内部密钥,CI secrets 加密依赖它 —— 必须随备份恢复
```

---

## 5. 可选:PostgreSQL 后端

SQLite 是默认且推荐(30–200 人团队完全够用)。已有托管 Postgres、希望用 DBA 工具做 PITR,
或未来多副本部署时可切到 Postgres。整个 store 层同一份 SQL 跑两种引擎,store 测试套件在
SQLite 与 Postgres 16 上均通过。

```bash
export FORGED_DB_DRIVER=postgres
export FORGED_DATABASE_URL='postgres://forged:secret@db.internal:5432/forged?sslmode=require'
forged init -data-dir /var/lib/forged     # init 也读这两个变量
forged serve
```

- `FORGED_DB_DRIVER=postgres` 但 URL 无效 → 启动报错,不会静默回退 SQLite。
- 要求 Postgres 13+;首次迁移需要 `CREATE EXTENSION citext`(库 owner 可执行,或由 DBA 预建)。
- 驱动是 pgx(纯 Go),二进制仍无 CGO。git 仓库、LFS、artifacts 仍在数据目录。

已知限制:

- `forged backup` / 自动备份只打包数据目录,**不含 Postgres 数据库** —— 数据库用 `pg_dump` 或云厂商 PITR
  (`forged backup --pg-dump` 会顺带调用 PATH 中的 `pg_dump`,写出 `<out>.pgdump`)。
- `forged replicate`(Litestream)只适用于 SQLite。
- 管理后台的数据库大小只统计 SQLite 文件。
- 部分「先读后写」事务在高并发下可能表现为唯一约束错误而非静默串行。
- **SQLite → Postgres 数据迁移未自动化**:新装可任选引擎;已有实例需自行导出导入(如 `pgloader`),
  之后对各序列执行 `SELECT setval(...)`。

---

## 6. 高可用:Litestream 持续复制

默认架构是单实例。按需要选择容灾等级:

| 方案 | 数据丢失窗口 | 恢复时间 | 适用 |
|---|---|---|---|
| 单机 + 每 24h 备份 tarball | 0–24h | ~30 分钟 | 小团队 |
| **+ Litestream 持续复制** | **秒级** | **~15 分钟** | **30 人以上,推荐** |
| Litestream + 热备机 | 秒级 | <2 分钟 | 50 人以上 / 关键业务 |

[Litestream](https://litestream.io) 把 SQLite WAL 变更约每秒增量推到 S3(及 MinIO/R2/B2 等兼容存储)/
SFTP / GCS / Azure / 本地目录。它是外挂 sidecar;`forged replicate` 只负责生成配置并拉起 litestream。
**Litestream 只复制 SQLite,git 仓库需要另外同步**(见下方备份矩阵)。

### 验证状态

| 后端 | 状态 | 验证方式 |
|---|---|---|
| `file://` | 已验证 | `scripts/litestream-ha-test.sh file` |
| S3 / S3 兼容(自定义 endpoint + path-style) | 已验证 | `scripts/litestream-ha-test.sh s3` |
| SFTP(私钥认证 + 固定 host key) | 已验证 | `scripts/litestream-ha-test.sh sftp` |

每个后端走同一条链路:`forged serve` 在线写入 → `forged replicate <url>` → 主库运行中做一次
restore(确认刚写的数据已在副本,RPO 秒级)→ 停主库 → restore 到新目录 → `PRAGMA integrity_check`
+ 逐表行数一致 → 在恢复出的库上启动 `forged serve`,admin 能登录、仓库和 issue 能通过 API 读回。

验证环境:Litestream **0.5.11**;S3 用 gofakes3、SFTP 用 `pkg/sftp` 假服务(`scripts/litestream-fakes/`,
无 Docker 时使用)。`LS_TEST_MODE=docker`(MinIO + atmoz/sftp)未在验证机上跑过;真实 AWS S3 /
真实 NAS 未测 —— 上线前请对你自己的存储跑一遍下面的演练脚本。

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
FORGED_BIN=./forged scripts/litestream-ha-test.sh     # 复用已编好的 forged
```

依赖:`go`、`litestream`(≥0.5)、`sqlite3`、`curl`、`jq`、`python3`、`ssh-keygen`/`ssh-keyscan`。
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
- 分页枚举(上限 1 万个仓库),并发 4 个 `git clone --bare`,接口立即返回每个仓库的
  `queued` / `skipped` / `exists`。**幂等**:重跑会跳过已导入的仓库。
- 进度:`curl -H "Authorization: Bearer $PAT" "$FORGED/api/imports"`。单仓库导入超时 30 分钟(固定)。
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

`package.json` 里 `"publishConfig": { "registry": "https://forge.example.com/api/registry/npm" }`,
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
