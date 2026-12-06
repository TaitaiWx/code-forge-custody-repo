# forged 日常运维

部署与配置见 [DEPLOY.md](DEPLOY.md)。下文路径默认数据目录为 `/var/lib/forged`,
管理后台入口为 `/admin`(标签页:概览 / 系统 / 用户 / 仓库 / 动态),另有 `/admin/storage`、
`/admin/audit`、`/admin/sso`、`/admin/alerts`。

- [1. 用户与账号](#1-用户与账号)
- [2. 备份与恢复](#2-备份与恢复)
- [3. 监控与告警](#3-监控与告警)
- [4. 性能基线与调优](#4-性能基线与调优)
- [5. CI、Webhook 与存储维护](#5-ciwebhook-与存储维护)
- [6. 故障排查](#6-故障排查)
- [7. 安全](#7-安全)

---

## 1. 用户与账号

### CLI 速查(`forged help` 查看全部)

```bash
forged user add alice -email alice@example.com [-admin]   # 交互输入密码
forged user list
forged user passwd alice                # 重置密码(没配 SMTP 时用这个)
forged user disable alice               # 停用账户，个人仓库和包进入回收站
forged user enable alice
forged user quota alice 50GB            # 0 = 不限
forged user delete alice
forged repo list | archive <o>/<n> | unarchive <o>/<n> | transfer <o>/<n> <new-owner> | delete <o>/<n>
forged audit tail -n=50 [-since=2026-10-01T00:00:00Z] [-action=repo.delete]
forged doctor                           # 检查 DB、目录、端口、依赖
```

所有读写数据目录的子命令(user / repo / audit / admin quota / doctor / backup / restore / replicate /
install)都接受 `--data-dir=DIR`,等价于 `FORGED_DATA_DIR`,两者同时存在时 flag 优先;都没设时为当前目录。

`forged doctor` 检查存储目录可写性、数据库迁移状态、Git 和已启用功能所需的本机依赖，并提示端口占用、密钥缺失及 SMTP 和 AI 配置状态。检查数据库时使用只读连接。

账号永久关闭后，登录凭证立即失效，个人仓库和包进入回收站。组织仓库、PR、Issue 和贡献归属会保留，历史用户名继续保留为专用标识。最后一位有效站点管理员须先指定另一位管理员，再关闭自己的账号。

### 自助注册(`allow_registration`)

新实例**默认关闭**自助注册,由管理员建号。开启方式:`/admin` → 系统 → 站点设置 → 勾选「允许自助注册」,
或 API:

```bash
curl -X PATCH https://forge.example.com/api/admin/site-settings \
  -H "Authorization: Bearer forged_pat_xxx" -H "Content-Type: application/json" \
  -d '{"allow_registration": true}'
```

自助注册要求邮箱验证 —— **没配 SMTP 时保持关闭**,否则新用户会卡在「待验证」。

### 密码找回 / 2FA

- 配了 SMTP:用户在登录页点「忘记密码」自助重置,重置后旧 session 全部失效。
- 没配 SMTP:管理员 `forged user passwd alice`。
- 用户启用 TOTP 时拿到 10 个一次性恢复码;丢手机用恢复码登录。恢复码也丢了:管理员在
  `/admin` → 用户 里关闭其 2FA(API `POST /api/admin/users/{username}/disable-totp`)。
- 通行密钥疑似泄露时，站点管理员可在「管理后台 → 用户」撤销该用户全部通行密钥。该操作同时结束该账户的浏览器会话和待完成的验证，记录审计事件。账户关闭时也会清除通行密钥。保留数据库备份可恢复凭据记录及设备计数。
- 开启「全站强制 2FA」后把所有人锁在外面:`PUT /api/admin/site/require-2fa` 关掉;管理员自己也进不去时:

```bash
sqlite3 /var/lib/forged/forged.db "UPDATE site_settings SET require_2fa_global=0;"
sqlite3 /var/lib/forged/forged.db "UPDATE users SET totp_enabled=0 WHERE username='admin';"
```

### 恢复管理员

```bash
sqlite3 /var/lib/forged/forged.db "SELECT id, username FROM users WHERE is_admin = 1"
# 没有管理员时把某个用户提权:
sqlite3 /var/lib/forged/forged.db "UPDATE users SET is_admin = 1 WHERE username = 'alice'"
sudo systemctl restart forged
```

### 会话与日志

- 用户在「账户 → 活跃会话」查看/吊销自己的设备;管理员在 系统 标签看活跃会话总数。
- 系统 标签有实时日志(live tail):每个 HTTP 请求记 method/path/status/耗时/actor/ip,4xx 为 WARN,5xx 为 ERROR。
- 站点管理员可在 `/admin/audit` 按动作和目标筛选，并导出最近 200 条匹配事件。组织成员权限变更和审计记录同事务提交。事务提交后可通过 audit sink 投递到文件、syslog 或 Webhook。 [审计 API](API.md#4-审计日志)
- 通行密钥和 TOTP 的验证请求可在同一实例的不同副本间接续。挑战五分钟内有效，只能完成一次，超期记录由后台维护清除。登录历史会记录使用通行密钥及后续 TOTP 的验证方式。

### SSH host key

`<data-dir>/ssh_host_ed25519` 被所有用户的 known_hosts 信任,**不要随意删除**。确需更换:

```bash
sudo systemctl stop forged
mv /var/lib/forged/ssh_host_ed25519 /var/lib/forged/ssh_host_ed25519.bak
sudo systemctl start forged     # 自动生成新 key,然后通知用户 ssh-keygen -R 并重新确认指纹
```

用户可在首页或 `/api/setup/ssh-fingerprint` 核对指纹。

---

## 2. 备份与恢复

### 自动备份

- `FORGED_BACKUP_SCHEDULE_HOURS` 默认 24 小时，`0` 关闭。服务启动时根据最近一份归档的时间判断是否补做备份。
  `FORGED_BACKUP_RETAIN` 默认保留最近 7 份。备份完成后发布到 `<data-dir>/backups/forged-<时间>.tar.gz`。
- SQLite 使用数据库一致性快照，将提交到 WAL 的事务合并进归档中的 `forged.db`。PostgreSQL 默认把
  `pg_dump` 和仓库、制品、密钥等文件打包在同一份归档。已有数据库快照或 PITR 的部署可设置
  `FORGED_BACKUP_POSTGRES_DUMP=false`，让 Forge 只归档数据目录。
- `/admin` → 系统 → 备份:立即创建、列表、下载、清理、完整性校验(完整读一遍 tar.gz;加密备份
  用 `FORGED_BACKUP_PASSPHRASE` 解密后校验,口令错误会标记为不健康)。
- `FORGED_BACKUP_TARGETS` 配置后，后台会把最新归档推送到 rsync 或 S3 目标。同一份归档成功上传后会跳过相同目标，失败时至少间隔一小时再试。状态在 `/admin/storage` 的「备份镜像同步」。
- SQLite 持续复制见 [Litestream 容灾](DEPLOY.md#6-sqlite-容灾与-litestream-持续复制)。

多副本使用共享 `backups` 卷时，由持有目录锁的节点执行定时备份和保留清理。该进程退出后，其他节点可接手并清理前一次留下的临时归档和转储文件。管理后台在备份进行中会提示稍后重试。保留卷上的 `.forged-backups.lock` 文件。归档会读取通过符号链接挂入的 Git、包仓库和制品目录，以及用于恢复的 SSH 主机密钥和内部令牌。恢复后请重新发起未完成的包上传，CI 缓存会重新生成。

在线快照中的数据库与文件分别采集。需要保证数据库、Git 引用和制品位于同一恢复点时，先停写再执行手工备份。

启用 `FORGED_S3_BUCKET` 后，Forge 归档包含 LFS、CI 制品和发布附件的数据库索引，S3 对象正文由存储侧备份。记录对应的桶、前缀与对象恢复点，使用版本控制或独立快照保留归档引用的对象。恢复前应确认该恢复点的对象可以读取，尤其是归档时间之后被 CI 保留策略或发布删除操作移除的对象。

使用定时或后台创建的 PostgreSQL 快照时，两条恢复命令使用同一份归档。

```bash
FORGED_DATABASE_URL="$TARGET_DATABASE_URL" forged restore --pg-dump /backup/scheduled.tar.gz.enc
forged restore --data-dir=/var/lib/forged-restored /backup/scheduled.tar.gz.enc
```

目标 PostgreSQL 必须是空库。加密归档需要 `FORGED_BACKUP_PASSPHRASE` 或 `--passphrase-file`。

### 手工备份与恢复

```bash
# 不依赖运行中的实例
sudo -u forged forged backup --data-dir=/var/lib/forged /backup/forged-$(date +%F).tar.gz
#   --encrypt [--passphrase-file=FILE]  加密输出为 .tar.gz.enc
#   --pg-dump                          同时生成 PostgreSQL 数据库备份

sudo systemctl stop forged                           # 或 docker compose down
sudo -u forged forged restore --data-dir=/var/lib/forged /backup/forged-2026-10-01.tar.gz --force   # 非空目录需 --force
sudo systemctl start forged
```

`backup -h` / `restore -h` 查看完整参数。PostgreSQL 实例在同一次停写窗口内备份文件和数据库。
`--pg-dump` 生成配套的 `.pgdump` 文件。与 `--encrypt` 合用时，两个输出为
`.tar.gz.enc` 和 `.tar.gz.pgdump.enc`。加密数据库备份和恢复均通过流处理，磁盘中没有明文转储文件。
官方镜像内置与 Compose 配套的 PostgreSQL 16 客户端。原生安装或使用其他 PostgreSQL 主版本时，
将对应主版本的 `pg_dump` 和 `pg_restore` 放到 `PATH`。

```bash
# 已停止应用和其他写入者。备份口令文件仅对运行命令的用户可读。
FORGED_DATABASE_URL="$SOURCE_DATABASE_URL" forged backup --data-dir=/var/lib/forged \
  --pg-dump --encrypt --passphrase-file=/run/secrets/backup-passphrase /backup/forged.tar.gz

# TARGET_DATABASE_URL 指向已创建的空库。确认文件和数据库均恢复后再启动应用。
FORGED_DATABASE_URL="$TARGET_DATABASE_URL" forged restore --pg-dump \
  --passphrase-file=/run/secrets/backup-passphrase /backup/forged.tar.gz.pgdump.enc
forged restore --data-dir=/var/lib/forged-restored \
  --passphrase-file=/run/secrets/backup-passphrase /backup/forged.tar.gz.enc
```

`forged restore --pg-dump` 也支持明文 `.pgdump`。数据库恢复在一个事务中执行，拒绝已有应用表的目标库。
恢复加密数据库前先验证完整文件。把两份文件作为一组保存，恢复后将应用指向新数据库和新数据目录。

> `.internal_token` 是 CI secrets 加密的密钥来源,必须和数据库一起恢复。丢失 = 所有 CI secrets
> 永久无法解密,只能重新录入。不要把 token 和数据库分开备份。

### 加密备份(`FORGED_BACKUP_PASSPHRASE`)

设置后自动备份会以 AES-GCM(Argon2id 派生密钥)加密为 `.tar.gz.enc`,文件头 8 字节为 `FORGEDB1`。
**口令丢失 = 备份永久不可读**,请存入密码管理器。

恢复时 `forged restore` 按文件头自动识别加密归档，用 `FORGED_BACKUP_PASSPHRASE` 或
`--passphrase-file=FILE`（取第一行）解密。新版归档验证分块位置和归档结尾，恢复时使用生成归档的
Forged 版本或更新版本。本版本支持还原旧版归档。

```bash
sudo -u forged env FORGED_BACKUP_PASSPHRASE='...' \
  forged restore --data-dir=/var/lib/forged /var/lib/forged/backups/forged-20261001-030000.tar.gz.enc --force
```

加密备份同样参与 `FORGED_BACKUP_RETAIN` 轮转,并可在 `/admin` 中下载、删除、校验。

---

## 3. 监控与告警

### 健康检查

- `/api/health`:存活 + 版本信息。
- `/healthz`:进程存活。
- `/readyz` 检查数据库、Git、curl、数据目录以及推送日志卷，任一失败返回 503。PostgreSQL 连接只读或 `repos/.forged-push-outbox` 无法写入时也会退出就绪，`/healthz` 继续报告进程存活。[PostgreSQL 主备切换](DEPLOY.md#postgresql-主备切换)

### Prometheus 指标(`/metrics`)

在反向代理上将 `/metrics` 限制为内网抓取，nginx 和 Caddy 样板均提供配置。Rust 用相同的接口报告 SQLite 和 PostgreSQL 的数据库汇总。数据库、进程和备份卷数据缓存 10 秒，请求计数与延迟在每次抓取时读取。采集失败返回 HTTP 503。

```
forged_build_info  forged_uptime_seconds
forged_http_requests_total{class="2xx|3xx|4xx|5xx"}  forged_http_duration_ms_bucket/_sum/_count
forged_ci_workers  forged_ci_queue_depth  forged_ci_active_jobs
forged_ci_local_queued_jobs  forged_ci_runner_queued_jobs  forged_ci_runners_online
forged_users  forged_repos  forged_active_sessions
forged_webhook_deliveries_failed_total
forged_last_backup_seconds                # 最新本地备份的 unix 时间(0 = 还没有)
forged_backup_interval_seconds            # 定时备份间隔(0 = 未配置定时备份)
forged_backup_mirror_failed_total         # FORGED_BACKUP_TARGETS 推送失败次数
forged_login_attempts_failed_total        # 密码/2FA 登录被拒(401)或被限流(429)次数
forged_audit_sink_last_ok_seconds{sink,kind}     # 每个启用的审计 sink 最近一次成功/失败投递时间
forged_audit_sink_last_error_seconds{sink,kind}
forged_process_threads  forged_process_resident_bytes  forged_process_peak_resident_bytes
```

```yaml
- job_name: forged
  metrics_path: /metrics
  static_configs:
    - targets: ['127.0.0.1:8080']
```

Grafana 可导入 `deploy/grafana-dashboard.json`。队列指标分别显示等待调度的流水线、等待本机执行的作业，以及等待独立 Runner 的作业。Go 兼容实例仍导出 `forged_go_*` 运行时指标，并沿用流水线等待数判断本机 worker 告警。

### 告警规则

将 `deploy/prometheus-alerts.yml` 加入 Prometheus 的 `rule_files`，并配置值班团队的 Alertmanager 接收器。起始配置可使用以下示例，并将规则路径和接收器地址改为环境实际值。

```yaml
rule_files:
  - /etc/prometheus/rules/forged.yml
alerting:
  alertmanagers:
    - static_configs:
        - targets: [alertmanager.internal:9093]
```

规则覆盖存活、就绪、错误率、慢请求、CI 队列、磁盘、备份和审计投递。CI 队列同时监测等待调度的流水线和等待独立 Runner 的作业。共享 PostgreSQL 的多个 Forge 实例会报出相同的 Runner 队列及在线数，仪表盘查询可按部署取最大值。`BackupNotProducing` 适用于启用了定时备份的实例。当一直没有备份，或最后一次备份超过配置间隔的 1.5 倍时，条件持续 30 分钟便触发。

就绪告警使用名为 `blackbox` 的抓取任务，并将 `instance` 标签设为以 `/readyz` 结尾的探测 URL。存储告警使用 node exporter，按实际独立挂载点配置 `mountpoint`。如果启用了 SQLite 的 Litestream 复制，用 `forged replicate --metrics-addr=:9090` 开放指标，并配置名为 `litestream` 的抓取任务。Litestream 离线告警会识别每个已配置的抓取目标。

交付前用 `promtool test rules deploy/tests/prometheus-alerts.yml` 检查告警规则。值班验收时在隔离实例中停止 Forge，确认告警到达预期接收器，再恢复 Forge 并确认恢复通知。 [Prometheus 规则测试](https://prometheus.io/docs/prometheus/latest/configuration/unit_testing_rules/)

本地演练使用实际 Forge、Prometheus、Alertmanager 和临时 Webhook 接收器。保持 `ForgedDown` 的两分钟阈值，停机后 123.1 秒收到触发通知，重启后 2.0 秒收到恢复通知。这次演练的抓取和评估间隔为 1 秒，目标环境的通知时间还取决于实际间隔、分组和接收器配置。

### 站点阈值告警

管理员可在 `/admin/alerts` 配置 JSON 或 Slack Webhook。Rust 约每 30 秒评估一次，仅在首次达到阈值或恢复时排队通知。状态与通知一起写入 SQLite 或 PostgreSQL。多个 Rust 副本共用一个评估租约，投递可由任一副本接手。同一规则按状态变化的顺序发送，失败后最多重试四次。接收方可用 `X-Forged-Delivery` 去重。

| 指标 | 取值 |
|---|---|
| `ci_queue_depth` | 等待调度的流水线数 |
| `ci_active_jobs` | 仍有有效租约的本机和独立 Runner 作业数 |
| `disk_pct` | 评估副本的 Forge 数据目录所在文件系统使用率 |
| `webhook_pending` | 等待投递的仓库 Webhook 数 |
| `failed_pushes_5m` | 最近五分钟被 Rust 接收钩子策略拒绝且已写入审计日志的推送数 |

对外部署启用 `FORGED_WEBHOOK_PUBLIC_ONLY=true` 后，告警发送和试投递均校验并固定 Webhook 域名的公网地址。自托管默认允许内部接收器及代理。修改阈值、目标或启用状态会取消该规则尚未发送的排队通知。

旧 Go 二进制不识别告警归属，升级时先停止旧版告警进程。Rust 首次取得评估租约后会持久化引擎归属，同版本的 Go 兼容服务保持待命。回退时先由 Rust 完成排队投递并停止 Rust 告警工作进程，再执行 `forged alerts hand-off-to-go`。用 `forged alerts status` 查看当前归属。启用公网限制时，自动投递和试投递都走 Rust。

组织页的「用量历史」可按日期查询和导出 CSV。后台维护每小时尝试采集一次，每天保留一份存储快照。CI 计量来自作业状态和租约，跨日作业按 UTC 拆分到相应日期，删除仓库或清理作业日志后仍可对账。运行时长从本功能启用时开始记录。存储快照反映采样时点的用量，随应用数据库一起备份。

---

## 4. 性能基线与调优

本地冒烟基线来自单台 Apple Silicon Mac。每种后端使用一个临时实例和一个小仓库，分别执行 30 秒读压测和并发 push。

| 场景 | SQLite | PostgreSQL 16 |
|---|---|---|
| API 读，25 个虚拟用户 | P95 4.39 ms，6,024 次请求，0 失败 | P95 7.6 ms，5,992 次请求，0 失败 |
| Git push，10 个并发分支，每个分支 5 个提交 | 约 1 秒，0 失败 | 约 2 秒，0 失败 |

这些数据只覆盖本地小仓库的读接口和独立分支写入。面向生产的容量取决于实际仓库、存储、网络、并发写入和 CI 负载。

组织用量报表另做了单机验证。向同一个组织导入 10 万条已结束的 CI 执行记录，查询 30 天报表，共 24 次请求，最多 4 个并发请求。SQLite 的 P95 约为 712 ms，PostgreSQL 16 约为 202 ms。两组报表都核对了执行次数。此场景的合成数据仅用于评估报表查询。

### 生产拓扑验收

内部正式部署按团队实际仓库大小、并发推送和作业量设定延迟、失败率及恢复目标。使用计划上线的反向代理、数据库、共享 Git 卷、对象存储和独立 Runner，重复执行以下路径。

| 验收项 | 记录 |
|---|---|
| 容量 | 并发 clone、push、PR 合并和 Runner 领单叠加时的 P95、错误率、排队时长和存储 I/O。比对不同仓库大小及大对象上传。 |
| 切换 | 停止一个 Forge 节点，再切换数据库主库。验证私有仓库读写、保护规则、作业租约和制品下载，并记录恢复时间。 |
| 恢复 | 从实际保留的备份恢复到独立实例，验证数据库、Git、LFS、CI 制品和包的对应关系，记录恢复时间及数据丢失窗口。 |
| 组织隔离与权限 | 用两个组织和独立 Runner 核对授权、配额、成员撤销、审计，以及 Git、日志和制品访问。接入企业 SSO 时同时验收登录和撤权。 |

核心仓库手动验收时，为目标分支配置合并队列和最低审批数。确认站点管理员也受最低审批数限制，作者自己的审批、旧提交的审批及已撤权用户的审批不计入。选一个只有测试用途的仓库密钥，确认受保护分支作业可以读取它，普通分支、PR、合并队列和标签作业无法取得它。再用一条不支持的工作流配置验证 Forge 会报告失败，合并仍被阻止。

使用专用 Runner 验收执行池。Docker daemon 必须能以相同路径访问 Runner 的作业工作目录。跨机器使用 Docker context 时，在 Docker 主机运行验收，或给两端挂载同一路径。运行带 service 的作业后强制终止 Runner，以相同地址、凭据和工作目录重启，核对遗留容器、匿名卷、网络和工作副本是否回收，再确认下一作业能领取。检查被禁止的镜像来源及缺少摘要的引用是否在创建容器前被拒绝。使用离线池时核对 service 可达，以及宿主服务和外部地址不可达。

手动验收定时补跑时，在一个专用仓库启用 `schedule-catch-up`，确认服务已记录当前计划后，在两个计划时刻间停止所有调度副本。恢复时核对日志里的 `scheduled_for` 和 `caught_up`，确认多副本只建一条补跑记录。另用未启用补跑的工作流核对其仍按当前时间触发。

手动验收条件步骤时，在发布的替代作业中只打印一行标记。确认它仅在目标分支执行，条件不成立时跳过，未知表达式会报告配置错误。

Rust CI 分别演练 SQLite 和 PostgreSQL 的加密备份恢复。演练先检查错误口令会被拒绝，再将正确快照恢复到隔离实例，核对各项数据和组织访问权限。手动运行 PostgreSQL 演练时，使用非 root 用户并将 `FORGED_TEST_PG_BIN` 指向 PostgreSQL 二进制目录，脚本会为来源和恢复实例分别建库。

```bash
make build
python3 scripts/shared-storage-integration-test.py --restore-drill sqlite
FORGED_TEST_PG_BIN=/usr/lib/postgresql/16/bin \
  python3 scripts/shared-storage-integration-test.py --restore-drill postgres
FORGED_TEST_PG_BIN=/usr/lib/postgresql/16/bin \
  python3 scripts/shared-storage-integration-test.py --postgres-failover
```

此前 Go 版在同一台 Mac 上将两种数据库的加密快照恢复到独立实例。两组均检查了私有 Git、SSH 身份、LFS、CI、发布附件、包以及跨组织授权。Rust 的恢复耗时以实际演练为准。

| Go 版历史演练 | 加密备份 | 恢复至就绪 | 恢复及校验 |
|---|---:|---:|---:|
| SQLite | 0.07 s | 0.29 s | 0.54 s |
| PostgreSQL 16 | 0.18 s | 0.63 s | 0.90 s |

此前 Go 版的本地演练中，从备库升主到 Forge 恢复就绪约 0.4 秒。原 Forge 进程随后读到了已有的私有 Git 仓库，领取了 CI 作业并接受了新的写入。该数值来自合成数据演练。Rust 的切换耗时以实际验收为准，正式生产还需要测量从故障发生到恢复服务的总时间和复制延迟。

Rust CI 的双实例演练使用共享 Git 和包仓库卷、PostgreSQL 16 与 S3 兼容存储。演练覆盖本地与 S3 间的对象迁移、两节点读取与写入、Runner 缓存复用、Webhook 重投和加密备份接管。最后将备份恢复到独立实例，核对私有 Git 提交、LFS、CI 制品、发布附件、包内容和组织用量记录。

此前 Go 版演练中，强制停止持有租约的 Forge 进程后，另一实例在 0.06 秒读到私有 Git，在 0.08 秒领到排队作业，并在 30.22 秒后确认重投 Webhook。Rust 的耗时以实际演练为准。

升级和回滚演练以 Git 提交 `0fcd47f` 构建旧二进制，在 SQLite 和 PostgreSQL 上分别创建测试数据。两种模式都已验证旧库启动候选版本、从升级前快照启动旧版本，以及原 PAT、私有 Git 引用和发布附件内容。另用候选版本生成 SQLite 测试数据并成功迁移到新 PostgreSQL 库。迁移早于候选版本的 SQLite 库时，先用候选版本完成 SQLite 自身的迁移。

本地发布演练在临时目录构建 Linux 与 macOS 的 amd64、arm64 服务端和 Runner，共八个制品。校验清单全部通过。使用本地发布镜像源测试了固定版本的服务端安装、最新版本的 Runner 安装以及损坏校验值的拒绝路径。macOS arm64 安装包与 Linux arm64 制品均已启动验证。正式发布包仍由发布流水线生成并验证。

企业登录演练使用 Dex、Nginx HTTPS 入口和两个共用 PostgreSQL、Git 卷与密钥的 Forge 进程。验证了 OIDC 登录由不同进程发起和完成，同邮箱已有账号只能主动绑定，以及新登录的身份只获得明确授予的组织访问权。移除成员后，另一进程立即拒绝已有会话访问私有仓库，也拒绝该用户的 PAT 读取 Git。删除提供方后，另一进程立即停止接受该提供方的新登录。Dex 使用隔离环境中的回环 HTTP，目标环境应使用真实企业身份源验证 TLS、回调地址和登录策略。

组织成员审计在两个 Forge 进程之间验证了授权和撤权事件的可见性，并核对文件接收器中的事件 ID。SQLite 和 PostgreSQL 均演练了审计写入失败时授权、角色修改和撤权一起回滚。已停用账号的既有组织权限仍可撤销。数据库审计是变更记录的依据，外部 sink 在事务提交后异步投递。

复测(须先起好实例):

```bash
make benchmark BASE_URL=http://localhost:8080 FORGED_PAT=forged_pat_xxx    # k6,scripts/loadtest/api.js
make stress-git REPO_URL='http://admin:forged_pat_xxx@localhost:8080/admin/loadtest.git'
```

### 混合负载复测

在专用测试实例运行 `scripts/loadtest/mixed.py`。压测端需要 Python 3.9+、Git、Docker 和当前版本的 `forged-runner`。将测试管理员具有仓库权限的 PAT 设置为环境变量 `FORGED_PERF_PAT`。脚本创建独立的合成仓库、普通开发者账号和仓库级 Runner。每个开发者并发执行克隆、推送、创建 PR、等待 CI、读取并校验制品、合并 PR。退出时撤销 Runner、注销测试账号，并按正常流程软删除合成仓库。

```bash
make runner
python3 scripts/loadtest/mixed.py \
  --base-url http://127.0.0.1:8080 \
  --job-api-url http://host.docker.internal:8080 \
  --users 8 --trials 32 --repositories 4 --runners 4 \
  --repo-mib 8 --artifact-kib 1024 --secret-protection
```

`--job-api-url` 使用作业容器能访问的 Forge 地址。上例适用于 Docker Desktop。其余环境可使用测试域名或容器可达的内网地址。每个仓库至少分配一个 Runner。脚本报告各阶段的 P50、P95、完成数和失败原因，任一场景失败都会返回非零退出码。推送至 CI 完成的耗时包含调度、Runner 轮询、容器运行、制品上传和测试端观测延时。

在同一台 Apple Silicon Mac 上按上面的参数运行，Forge 和数据库使用本机磁盘，Runner 使用 Docker Desktop。两个后端均开启密钥阻止模式。32 轮都完成了 CI、制品内容校验及 PR 合并。

| 场景 | SQLite | PostgreSQL 16 |
|---|---|---|
| 完成数／总耗时 | 32/32，26.37 s | 32/32，31.57 s |
| Git clone P95 | 1.05 s | 3.47 s |
| Git push P95 | 305 ms | 507 ms |
| PR 创建／合并 P95 | 11 ms／127 ms | 17 ms／159 ms |
| 推送至 CI 成功 P95 | 7.33 s | 8.57 s |
| 1 MiB 制品下载 P95 | 2.6 ms | 5.4 ms |

该基线来自每个后端各一次运行，四个仓库各含约 8 MiB 合成文件及 1 MiB 制品源文件。上线前应在实际网络、共享卷、数据库和对象存储上用代表性仓库复测。

随后将负载提高到 16 个并发开发者、64 轮、8 个 Docker Runner 和四个各含 16 MiB 合成文件的仓库，保留 1 MiB 制品和密钥阻止模式。两个实例都将限流设置为每秒 300 次、突发 600 次，以覆盖本机单来源地址的并发。PostgreSQL 初测在同仓库并发 PR 合并时出现 2 次锁冲突。PR 操作增加限时等待后，使用相同配置复测完成全部 64 轮。

| 场景 | SQLite 初测 | PostgreSQL 16 修复后复测 |
|---|---:|---:|
| 完成数／总耗时 | 64/64，74.57 s | 64/64，52.94 s |
| Git clone P95 | 7.63 s | 4.80 s |
| Git push P95 | 700 ms | 627 ms |
| PR 创建／合并 P95 | 19 ms／237 ms | 27 ms／254 ms |
| 推送至 CI 成功 P95 | 16.45 s | 12.58 s |
| 1 MiB 制品下载 P95 | 8.2 ms | 5.5 ms |

这两组是单机独立运行的结果，采样包含本机磁盘和 Docker Desktop 的开销。生产验收需用同一版本在目标拓扑重复采样。

另一次验收在同一台主机上通过 Nginx 连接两个 Forge 进程，两者共用 PostgreSQL、Git 数据卷和 S3 兼容制品存储。8 个开发者完成 16/16 轮，两端均收到实际制品上传。停止一个 Forge 进程后，经同一入口仍能读取之前创建的私有仓库。这轮验证覆盖应用进程故障，跨主机切换时间仍需在目标环境测量。

调优顺序:

1. SQLite 默认使用 WAL、`synchronous=NORMAL`、64 MiB cache 和 256 MiB mmap，优先使用本地 SSD。
2. 看 `forged_http_duration_ms_bucket` 分布定位慢请求;反向代理的同步 access log 也可能拖慢。
3. `forged_ci_queue_depth` 经常顶满 → 调大 `FORGED_CI_WORKERS`(或注册外部 runner)。
4. `forged_go_goroutines` 持续上涨不回落 → 可能泄漏,收集 `/admin` 日志后找开发。
5. 真实硬件上 P95 > 500 ms 或频繁 `database is locked` → 考虑 Postgres 后端(DEPLOY.md 第 5 节)。

---

## 5. CI、Webhook 与存储维护

- **CI 超时**:每个 job 默认 60 分钟硬超时,workflow 里 `timeout-minutes:` 可改,上限 24h。
  手动取消:流水线详情页点「取消」。
- **Webhook** 每条投递记入 `webhook_deliveries`。分发进程使用数据库租约领取待发送记录，进程中断后，
  其他节点可在 30 秒租约到期后接手。故障发生在接收方处理成功和 Forge 记录成功之间时，接收方可能收到重复请求，
  可按同一 Forge 实例发来的 `X-Forged-Delivery` 去重。请求失败会退避重试，最终 `failed` 状态在仓库的 Webhook 设置中可见。
  失败数见 `forged_webhook_deliveries_failed_total`，投递记录保留 30 天。
- HTTP 和 SSH 推送的待处理记录保存在 `repos/.forged-push-outbox`。数据库不可用时记录保留在卷上，恢复后重放。运维时可检查该目录中最早的 `.json` 文件和 `git push journal` 日志。已成功处理的文件会自动移除，超过一天的未完成临时文件会清理。备份共享 `repos` 卷时一起保留待处理记录。
- 网页编辑和合并的待处理记录使用 `.ref` 后缀，Git 收据保存在各仓库的 `refs/forged/outbox/`。处理完成后两者都会清理。未确认的操作记录保留一天后自动过期。发生中断时，结合实际分支和收据检查合并是否已经提交，再决定是否重试。
- **仓库推送镜像**在 Git 引用更新后排队，也会约每 10 分钟校验一次。同步失败从 30 秒开始退避，最长 10 分钟。镜像状态、加密凭据和已确认的引用随应用数据库备份。主机在远端写入后、记录确认前中断时，后续同步会检查远端引用，清理时只处理已确认且未被远端修改的引用。
- 生产开启推送镜像时，为 `FORGED_PUSH_MIRROR_ORIGINS` 填写受控的 HTTPS 目标，并限制 Forge 节点的网络出口。所有副本应使用同一允许列表、共享 Git 卷及同一加密密钥。同步请求禁用重定向和代理。仓库转移后，原镜像暂停，已保存的凭据和引用记录会清除，由新管理员决定是否重新启用。
- **后台存储任务**(`/admin/storage`):回收站(软删除的仓库/用户在 `FORGED_TRASH_RETAIN_DAYS` 天内可
  Restore)、CI 日志与 artifact 过期清理、孤儿 blob GC、每周完整性 scrub(每次最多校验 5 GiB)、git fsck 队列、
  备份镜像状态。
- **包仓库回收**使用 SQLite 和 PostgreSQL 上的包版本记录追踪 OCI 镜像索引、子清单、配置和镜像层。
  未被引用的 blob 在最近一次上传满 24 小时后可回收。长期遗留的上传文件会被定期清理，仍在写入的文件会保留。
  共享同一个 registry 卷的副本会协调定期维护。包发布和垃圾回收使用卷上的独立锁，镜像和包读取仍可继续。
- **磁盘大户**:系统 标签列出最大的 25 个仓库(缓存 30s),或
  `du -sh /var/lib/forged/repos/*/*.git | sort -h | tail -20`。

---

## 6. 故障排查

先看:`journalctl -u forged -n 100`、`/admin` 系统 标签实时日志、`curl -s localhost:8080/readyz | jq`、`forged doctor`。

### 启动 / 部署

| 现象 | 原因 | 处理 |
|---|---|---|
| `bind: address already in use` | 端口被占 | `lsof -i :8080`,或改 `FORGED_HTTP_ADDR` |
| `permission denied: forged.db` | 数据目录属主错误 | `chown -R forged:forged /var/lib/forged` |
| `disk I/O error` | 磁盘满 / 坏盘 | `df -h`;`smartctl -a` |
| `migrate: ...` | 迁移失败 | 先备份,`forged doctor`;最坏从备份恢复 |
| 启动即报配置错误 | 启动校验失败 | 按报错修正 env(所有错误会一次列出) |
| `/readyz` 中 `git_cli: fail` | PATH 缺 git | 装 git;systemd unit 补 `Environment=PATH=...` |
| clone URL / 邮件链接是 `127.0.0.1:8080` | 未设公开 URL | 设 `FORGED_PUBLIC_URL` 后重启 |

### git push / clone

- **`Permission denied (publickey)`**:`ssh -vT -p 2222 git@forge.example.com` 看握手;确认上传的是 `.pub`;
  `ssh-add -L` 检查 agent;host key 变了则 `ssh-keygen -R`。
- **`branch is protected`**:走 PR 合并,或让管理员调整分支保护。
- **`disk quota exceeded`**:`forged user quota alice 100GB`。
- **push 卡住 / 超时**:检查仓库体积;大二进制文件改用 Git LFS(内置);反向代理调大
  `client_max_body_size` 与 `proxy_read_timeout`。

### Web UI

- **白屏**:看浏览器控制台;资源 404 多为代理缓存了旧版 `/assets/`,强制刷新或清代理缓存。
- **反复跳登录 / 401**:Cookie 被隐私插件拦截,或代理没透传 `Cookie` 头。

### CI

- **流水线一直 pending**：检查依赖、人工触发、环境审批和 `forged_ci_queue_depth`。外置 Runner 模式下检查 Runner 在线状态及标签匹配。
- **Docker 不可用**：在负责执行的 Runner 主机检查 Docker 服务和运行账户。只有可信环境可以显式启用宿主 shell。
- **外置 job 租约过期**：服务会将作业标为失败。先核对流水线日志和作业造成的外部变更，再从 UI 发起重试。

- **`uses:` 某 action 失败**:只支持 `actions/checkout`、`setup-node/go/python/java`、`cache`、
  `upload-artifact`、`download-artifact`;第三方 action 改写成等价 `run:`。

### 包仓库

- **`docker push` 401**:重新 `docker login forge.example.com -u alice -p fpr_xxx`;检查 registry token 未过期;
  tag 必须是全路径 `forge.example.com/alice/image:v1`。
- **`npm publish` 403**:包名需在你的命名空间下(`@alice/foo`)。
- **pull 报 manifest unknown**:`curl -u alice:fpr_xxx https://forge.example.com/v2/alice/image/tags/list` 确认 tag 存在,否则重新 push。

### 备份 / 恢复

- **自动备份没产生**:`/admin/storage` 看最近一次运行;确认 `FORGED_BACKUP_SCHEDULE_HOURS` 不为 0。
- **恢复后 CI secrets 全部解密失败**:`.internal_token` 没随备份恢复(见第 2 节)。
- **镜像同步失败**:`aws CLI not found` → 安装 awscli;rsync `Permission denied (publickey)` → 给 forged 用户配好 SSH key。

### 认证 / SSO

- **OIDC 回调错误 / 循环跳回 IdP**:设 `FORGED_PUBLIC_URL`,IdP 回调配
  `https://forge.example.com/api/auth/oidc/<name>/callback`。
- **OIDC 或 SAML 登录报 409**时，先检查邮箱是否属于已有账号，或管理员是否刚更新了提供方配置。已有账号的用户先用原方式登录，再在「账户 → 外部身份」主动绑定。提供方配置变更后重新发起绑定。
- 账号绑定使用提供方确认的发行方和主体标识。绑定完成与解绑写入审计日志。解绑会结束该账号所有浏览器会话，已签发的 PAT 和 SSH 密钥由各自的凭据管理入口处理。
- **LDAP StartTLS / ldaps 证书错误**:私有 CA 用 `FORGED_LDAP_CA_FILE` 指定 PEM。

### 性能

- **日志出现 `database is locked`**:`ls -la /var/lib/forged/forged.db*`,WAL 文件 >100 MB 属异常;降低并发
  (CI worker 数、代理限速)、换 SSD;长期考虑 Postgres。

---

## 7. 安全

- **漏洞上报**:内部项目,请直接私下联系平台负责人(不要在公开 issue / 群里贴细节),附复现步骤、影响版本与影响面。
  处理目标:2 个工作日内确认,高危 30 天内修复上线。
- **重点关注范围**:未授权读写数据、普通用户提权为管理员、服务端代码/命令执行(含 CI workflow 处理)、
  绕过分支保护 / 部署审批 / 审计日志、session / cookie 缺陷。
- **运维侧基线**:生产必须 HTTPS(反向代理);`/metrics` 仅内网;不设置 `FORGED_DISABLE_RATE_LIMIT`;
  `FORGED_CI_DOCKER=false` 时 CI 直接在宿主执行,只给可信仓库使用;MCP / 自动化各用独立 PAT,泄漏立即在
  「设置 → 密钥」吊销;`.internal_token`、备份口令、SAML 私钥按密钥管理。
