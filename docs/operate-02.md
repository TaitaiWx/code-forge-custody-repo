# Forge 运维

安装、升级和存储拓扑见 [部署文档](deploy-01.md)。

## 健康检查

```bash
curl -fsS http://127.0.0.1:8080/readyz
sudo journalctl -u forged -n 100
sudo -u forged forged --data-dir /var/lib/forged doctor
```

`/api/health` 返回版本和存活状态。`/healthz` 检查进程存活。`/readyz` 用于负载均衡，检查数据库可写性、Git、curl、数据目录和推送日志目录，任一失败返回 503。
Compose 用 `docker compose logs -f forged` 和带项目配置的 `docker compose exec -T forged forged doctor`。在宿主机运行管理命令时加载与服务相同的数据库和存储配置。

## 账号与审计

启用 SMTP 后，通知按收件人偏好投递，发送前复核邮箱验证状态和仓库权限。日报按 UTC 零点、周报按周一 UTC 零点汇总，最多列出最近 50 条。投递失败最多尝试 5 次，可按 notifications.mail_status 查询失败记录。SMTP 超时后重试可能重复投递。

新实例默认关闭自助注册。配置 SMTP 并验证密码重置邮件后，可在「管理后台 → 系统 → 站点设置」开启注册，用户须验证邮箱。

```bash
forged user list
forged user add alice --email alice@example.com
forged user passwd alice
forged user quota alice 50GB
forged audit tail -n=50
```

CLI 默认使用当前目录，可通过 `FORGED_DATA_DIR` 或 `--data-dir` 指定数据目录。用户可在登录页自助重置密码，未接入 SMTP 时由管理员用 CLI 重置。丢失 TOTP 设备优先使用恢复码，管理员可在「管理后台 → 用户」重置 2FA 或撤销通行密钥。撤销通行密钥会结束账号的浏览器会话。保留至少一位有效站点管理员。

站点管理员可在 `/admin/audit` 查询和导出审计记录。数据库审计与组织权限变更同事务提交，外部文件、syslog 和 Webhook 接收器在提交后异步投递。值班可结合站点审计、请求日志和组织用量历史排查。 [审计 API](api-04.md#审计日志)

## 备份与恢复

### 备份范围

- 自动备份默认每 24 小时执行并保留 7 份，归档在 `<data-dir>/backups`。`FORGED_BACKUP_SCHEDULE_HOURS=0` 关闭定时备份，`FORGED_BACKUP_RETAIN` 调整保留数。管理后台可立即创建、下载和校验归档。
- SQLite 归档包含一致性数据库快照。PostgreSQL 的定时和后台备份默认将转储与文件放入同一归档。已有独立数据库快照或 PITR 时，可设 `FORGED_BACKUP_POSTGRES_DUMP=false`，并记录配对的数据库恢复点。
- 自动备份在线采集数据库与文件。为了让数据库、Git 引用和制品对应同一恢复点，先停止 Forge、Runner、镜像同步和其他写入者，再备份。双节点共享备份卷时保留 `.forged-backups.lock`，节点退出后可由另一节点接手。
- 备份保留 Git、Wiki、仓库布局及待处理记录、包、文件对象、`.internal_token` 和 `ssh_host_ed25519`。内部令牌用于解密 CI 密钥，SSH 私钥维持原指纹。另存服务配置、代理配置和外置 SAML 私钥。
- 启用 S3 时，归档保留对象索引，LFS、CI 制品和发布附件的 S3 正文需在存储侧保留同一恢复点。记录桶和前缀，启用版本控制或独立快照。CI 缓存可重建，未完成的包上传需重新发起。
- 设置 `FORGED_BACKUP_TARGETS` 可将最新归档复制到 `rsync:user@host:/path` 或 `s3:bucket/prefix`，S3 镜像需要 AWS CLI。状态见 `/admin/storage`。将手工归档、配套数据库转储及对象恢复点一并留存到独立存储。

### 停写备份与恢复

命令以服务账号运行。停写后备份，恢复前隔离故障数据。示例要求 `/backup` 和目标目录对服务账号可写，目标目录为空。恢复加密归档使用生成归档的版本或更新版本。

```bash
forged --data-dir /var/lib/forged backup /backup/forge.tar.gz
forged --data-dir /var/lib/forged-restored restore /backup/forge.tar.gz
```

PostgreSQL 手工备份加 `--pg-dump`，生成配套转储。下面同时加密两份文件，口令从服务账号可读的密钥文件取第一行。定时和后台备份设置 `FORGED_BACKUP_PASSPHRASE_FILE` 指向数据目录外的只读密钥文件，或单独使用 `FORGED_BACKUP_PASSPHRASE`。新归档校验通过后才发布和轮换。密钥管理器需保留口令。

```bash
FORGED_DATABASE_URL="$SOURCE_DATABASE_URL" forged --data-dir /var/lib/forged backup \
  --pg-dump --encrypt --passphrase-file=/run/secrets/backup-passphrase /backup/forge.tar.gz

FORGED_DATABASE_URL="$TARGET_DATABASE_URL" forged restore --pg-dump \
  --passphrase-file=/run/secrets/backup-passphrase /backup/forge.tar.gz.pgdump.enc
forged --data-dir /var/lib/forged-restored restore \
  --passphrase-file=/run/secrets/backup-passphrase /backup/forge.tar.gz.enc
```

目标 PostgreSQL 必须是空库，并使用相应主版本的 `pg_dump`、`pg_restore`。如果使用定时或后台生成的合并归档，两次恢复指向同一份归档，分别执行 `restore --pg-dump` 和数据目录恢复。

确认目标数据库、Git、包仓库、对象版本和密钥均已恢复。使用绝对路径保存的附件需恢复到原目录。按原服务配置启动，检查 `/readyz`、原账号及 PAT、SSH 指纹、私有 Git 引用和历史对象内容，再开放写入。记录丢失窗口与恢复时长。 [升级与回退](deploy-01.md#升级与回退)

### Litestream 恢复

停止 Forge 和 Litestream 后，在空恢复路径恢复与目标恢复点对应的 SQLite 副本。以下命令在有副本配置及凭据的恢复端运行。

```bash
litestream restore -config /etc/litestream.yml \
  -o /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
sqlite3 /var/lib/forged/forged.db.restored 'PRAGMA integrity_check'
```

完整性检查应输出 `ok`。将原数据库及同名 `-wal`、`-shm` 文件移出工作目录后，把恢复文件放到配置中的 `forged.db` 路径。核对服务用户权限，使用同恢复点的 Git、对象及密钥启动服务。复制间隔只影响数据库，整站恢复窗口由各存储共同决定。

## Prometheus 告警

通过内网抓取 `/metrics`，使用名为 `forged` 的抓取任务。将 [告警规则](../deploy/prometheus-alerts.yml) 加入 Prometheus 的 `rule_files`，配置 Alertmanager 值班接收器。仪表盘可导入 [Grafana 配置](../deploy/grafana-dashboard.json)。

- 就绪探针的抓取任务命名为 `blackbox`，将 `instance` 标签设置为以 `/readyz` 结尾的探测 URL。存储规则通过 node exporter 采集，按实际挂载点设置 `mountpoint`。
- 关注 HTTP 5xx、延迟、`forged_ci_runner_queued_jobs`、`forged_ci_runners_online`、磁盘、备份和审计投递。共享数据库的各副本会报告相同的 Runner 队列和在线数，按部署取最大值。
- 定时备份启用时，持续 30 分钟无备份或超出备份间隔的 1.5 倍会触发 `BackupNotProducing`。SQLite 使用 Litestream 时，可在 `forged replicate` 命令中添加 `--metrics-addr=:9090` 启用指标，抓取任务命名为 `litestream`。

```bash
promtool test rules deploy/tests/prometheus-alerts.yml
```

上线前模拟一次停机，确认触发通知和恢复通知到达值班接收器。

## 站点阈值告警

管理员在 `/admin/alerts` 配置 JSON 或 Slack Webhook。约每 30 秒评估，达到阈值或恢复时入队。Rust 多副本共用评估租约，投递可由其他副本接手，失败后最多重试四次。接收端按 `X-Forged-Delivery` 去重。

| 指标 | 取值 |
| --- | --- |
| `ci_queue_depth` | 等待调度的流水线 |
| `ci_active_jobs` | 持有有效租约的 CI 作业 |
| `disk_pct` | 评估副本上数据目录所在文件系统的使用率 |
| `webhook_pending` | 等待投递的仓库 Webhook |
| `failed_pushes_5m` | 五分钟内写入审计的策略拒绝推送 |

修改规则会取消该规则尚未发送的通知。对外部署可设置 `FORGED_WEBHOOK_PUBLIC_ONLY=true`，告警发送与试投递均校验接收地址为公网。用 `forged alerts status` 查看告警投递状态。

## 生产拓扑验收

采用计划上线的反向代理、数据库、Git 卷、对象存储和 Runner。按团队仓库体积、并发和作业量设目标，记录 P95、错误率、排队时长、恢复时长与数据丢失窗口。

| 场景 | 验收内容 |
| --- | --- |
| 混合负载 | 并行 clone、push、PR 合并、Runner 领单和制品上传下载，覆盖大仓库与 LFS 对象。 |
| 应用和数据库切换 | 停一个 Forge 节点，再由数据库集群切主。核对私有 Git 读写、受保护分支、作业租约和制品下载。 |
| 数据恢复 | 从实际备份恢复隔离实例，核对登录、SSH 指纹、Git、包、LFS、制品和发布附件。 |
| 组织隔离 | 用两个组织及不同 Runner 验证授权、配额、撤权和审计，检查 Git、日志、制品及企业 SSO。 |
| 分支保护与 Runner | 验证审批规则和 CI 密钥发放。终止含服务容器的作业，再检查 Runner 重启后的清理与领单。 |

```bash
make build
python3 backend/tests/acceptance/test-shared-storage.py --restore-drill sqlite
FORGED_TEST_PG_BIN=/usr/lib/postgresql/16/bin \
  python3 backend/tests/acceptance/test-shared-storage.py --restore-drill postgres
FORGED_TEST_PG_BIN=/usr/lib/postgresql/16/bin \
  python3 backend/tests/acceptance/test-shared-storage.py --process-failover
FORGED_TEST_PG_BIN=/usr/lib/postgresql/16/bin \
  python3 backend/tests/acceptance/test-shared-storage.py --postgres-failover
```

`--process-failover` 验证同机双进程接管，跨主机故障仍需在实际负载均衡和共享存储上演练。以非 root 账号运行 PostgreSQL 演练，`FORGED_TEST_PG_BIN` 指向实际工具目录。独立执行池可运行 `make runner` 后执行 `python3 backend/tests/acceptance/test-runner.py`。该测试需要 Linux Docker 网桥，设 `FORGED_TEST_RUNNER_POSTGRES_URL` 可用专用空库测试 PostgreSQL。 [PostgreSQL 主备切换](deploy-01.md#postgresql-主备切换)

### 混合负载复测

Linux glibc 镜像和 systemd 服务默认设置 `MALLOC_ARENA_MAX=4`、`MALLOC_MMAP_THRESHOLD_=1048576`，减少大块临时分配释放后的常驻内存。自举升级前重建运行基础镜像。调整时对比相同负载下的匿名内存峰值、结束值和 P95。

运行 `FORGED_TEST_LFS_MIB=256 bash backend/tests/acceptance/test-repository-workflows.sh` 可在独立 SQLite 实例验证 256 MiB LFS 对象上传和下载，逐字节比对结果。

在专用测试实例验证，压测端需要 Python 3.9+、Git、Docker 和同版本 Runner。把测试管理员的 `repo,admin` PAT 注入 `FORGED_PERF_PAT`，将 `--job-api-url` 设为作业容器可达的 Forge 地址。以下地址适用于 Docker Desktop。

```bash
make runner
python3 backend/tests/performance/mixed.py \
  --base-url http://127.0.0.1:8080 \
  --job-api-url http://host.docker.internal:8080 \
  --users 8 --trials 32 --repositories 4 --runners 4 \
  --repo-mib 8 --artifact-kib 1024 --secret-protection
```

可加 `--source /path/to/trusted.git` 将已有 Git 历史复制到隔离私有仓库，源仓库须可信且没有 `.forge`。每个仓库至少一个 Runner。`--runner-concurrency` 指定每个 Runner 的并发上限，默认 1。记录拓扑、版本、参数、完成率、各阶段 P50、P95 与失败原因。在同一 Linux 主机加 `--server-cgroup /sys/fs/cgroup/服务目录`，每 200 ms 采样 `memory.stat` 的 `anon`，涵盖 Git 子进程，排除文件缓存。单独记录主进程 `VmHWM`、数据库及 Runner 用量。创建至领单、领单至结束取自服务端的秒级时间戳。脚本用合成仓库、账号和 Runner，退出时清理测试资源。复测 SQLite 与 PostgreSQL 时保持版本、拓扑参数和仓库规模一致。

## 日常排查

| 现象 | 检查 |
| --- | --- |
| `/readyz` 返回 503 | 读检查项与服务日志。核对数据库可写性、Git 和 curl 的 PATH、共享挂载、目录权限和磁盘剩余量。 |
| clone URL 或登录回调指向本机 | 检查 `FORGED_PUBLIC_URL`、可信代理 CIDR 和转发头，核对 IdP 回调。 |
| Git SSH 认证失败 | 用 `ssh -vT -p 2222 git@forge.example.com` 检查公钥和握手。主机指纹变化时先通过可信渠道核对新指纹。 |
| Git push 超时或后续动作未触发 | 查看代理请求体和超时配置，检查 `repos/.forged-push-outbox` 的最早记录及服务日志。中断后的合并先查实际引用再重试。 |
| 流水线等待或租约过期 | 检查依赖、环境审批、Runner 在线和标签、Docker 与作业访问地址。重试前核对已产生的外部变更。 |
| 恢复后无法解密 CI 密钥 | 核对恢复的 `.internal_token` 是否与数据库快照匹配。 |
| SQLite 持续锁等待 | 检查磁盘 I/O、写入量与 CI 并发。在本地 SSD 复测，可按实际负载评估 PostgreSQL。 |

`/admin/storage` 查看回收站、CI 清理、包完整性和备份镜像。Webhook 租约过期后可由其他副本重投，接收方按 `X-Forged-Delivery` 去重。
维护窗口外保留 `ssh_host_ed25519`。计划轮换时先停机更新所有副本，公示新指纹并通知用户核对后更新 `known_hosts`。
