# Forge 运维

安装、升级和存储拓扑见 [部署文档](deploy-01.md)。

## 健康检查

```bash
curl -fsS http://127.0.0.1:8080/readyz
sudo journalctl -u forged -n 100
sudo -u forged forged --data-dir /var/lib/forged doctor
```

`/api/health` 返回版本和存活状态。`/healthz` 检查进程存活。`/readyz` 用于负载均衡，检查数据库可写性、Git、curl、数据目录和推送日志目录。支持推送的实例还会试建策略套接字（`git_push_policy`），任一失败返回 503。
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

### 资源预算

| 参数 | 默认值 | 允许范围 |
| --- | --- | --- |
| `FORGED_HTTP_BACKLOG` | 1024 | HTTP 监听队列 1–65535，实际受系统上限约束。该队列只容纳等待接收的连接，Git 和 Runner 并发预算独立生效 |
| `FORGED_HTTP_TCP_USER_TIMEOUT_SECONDS` | 120 | 仅 Linux，1–3600 秒。对端长期不确认数据或持续通告零窗口导致无法发送时关闭连接，不限制传输总时长。使用反向代理时，对端为代理 |
| `FORGED_POSTGRES_POOL_LIMIT` | 8 | 每个 Store 共 1–256 个连接。上限达到 4 时，为令牌、会话、SSH 身份、仓库权限和推送策略读取预留 1/8（向上取整）。预留连接用尽且普通池有至少两个空闲连接时，读取可借用普通池 |
| `FORGED_PR_PLAN_CONCURRENCY` | 16 | 每实例 1–128。仓库打开后准入。分支按名称顺序加锁。同仓库在申请数据库连接前排队，分配编号后放行下一项。排队期间不占用 Git 校验名额 |
| `FORGED_GIT_PACK_CACHE_MIB` | 256 | HTTP、SSH 和 Runner 检出共用的实例级 Git 包磁盘缓存，0–65536 MiB。有效期 60 秒，超出单槽容量时直接流式传输。设为 0 关闭 |
| `FORGED_GIT_PACK_CONCURRENCY` | 可用 CPU 数的两倍，最少 2、最多 32 | 1–128 个并行打包进程 |
| `FORGED_GIT_PACK_STREAMS` | 48 | 每实例 1–1024 个共享包发送槽位。仅限制超过 128 KiB 的共享 HTTP 响应，独立于打包进程。根据出口带宽和 `forged_git_pack_stream_timeouts_total` 调整 |
| `FORGED_GIT_PACK_MIN_STREAMS` | 发送上限的一半，向上取整 | Linux cgroup v2 共享包发送下限，1 至发送上限。设为上限可固定并发 |
| `FORGED_GIT_SPOOL_MIB` | 512 | 单实例共享大包的临时文件预算，0–65536 MiB。0 禁用 |
| `FORGED_LFS_SPOOL_MIB` | 10240 | 单实例 LFS 上传暂存预算，1–1048576 MiB。按 MiB 向上取整，耗尽返回 503。单对象上限 5 GiB。仓库盘的 tus 续传区另有同额预算，按声明大小预留，最多 1024 个会话，接收新会话时回收闲置超过 24 小时的文件 |
| `FORGED_RUNNER_MIN_CONCURRENCY` | Linux Docker Runner 并发上限的一半，向上取整 | 1 至 `--concurrency`，设为上限可固定并发 |
| `FORGED_RUNNER_DOCKER_CPUSET_CPUS` | 由 Docker 分配 | 限制作业和服务容器可用的逻辑 CPU，例如 `2-5,8`。按 Docker 主机的核心拓扑分配，同一物理核的线程尽量一起划分。不会独占 CPU，也不替代作业 CPU 配额 |
| `FORGED_RUNNER_DOCKER_CPU_SHARES` | 沿用 Docker 默认值 | 作业 CPU 相对权重，2–262144。主容器与服务容器均分并向下取整，每个容器至少 2。仅在争用时影响调度，仍受绑核范围、父组和 CPU 硬上限约束 |
| `FORGED_RUNNER_DOCKER_SLICE` | 沿用 Docker 父组 | 本机 rootful Docker、systemd 和 cgroup v2 可指定专用组，例如 `forge-jobs.slice`。作业和服务容器共用该组。已有父组限额时在其下分组，避免绕开上级预算 |
| `FORGED_RUNNER_PREPULL_IMAGES` | 空 | 逗号分隔的镜像列表，必须符合镜像策略并固定 SHA-256 摘要。启动时最多并行预取两个，失败则停止启动 |
| `FORGED_GIT_RECEIVE_CONCURRENCY` | 可用 CPU 数的四倍，最少 4、最多 24 | HTTP 与 SSH 共享 1–128 个推送槽，获取策略锁前排队。钩子通过一次性 Unix 套接字请求服务端校验，复用数据库连接池。通道不可用时拒绝推送 |
| `FORGED_GIT_PACK_MIN_CONCURRENCY` | Linux 为上限的四分之一，向上取整。其他平台等于上限 | Linux cgroup v2 自动调节，设为上限可固定并发 |
| `FORGED_GIT_RECEIVE_MIN_CONCURRENCY` | 同打包下限的计算方式，采用推送上限 | Linux cgroup v2 下，数据库连接池连续两次采样满载也会降低推送并发。设为上限可固定并发 |
| `FORGED_GIT_PACK_WAIT_SECONDS` | 30 | 1–300 秒，推送槽位和仓库策略锁共用排队时限，策略锁另受 5 秒上限约束。超出排队时限时 HTTP 返回 503 和 `Retry-After` |
| `FORGED_GIT_RECEIVE_UNPACK_LIMIT` | 8 | 1–10000 个对象。达到阈值的推送保留压缩包，更小的推送拆成独立对象 |
| `FORGED_GIT_MERGE_MAX_TREE_FILES` | 50000 | 1–10000000 项 |
| `FORGED_GIT_MERGE_MAX_TREE_BYTES` | 536870912 | 1 字节至 1 TiB |
| `FORGED_GIT_MERGE_MAX_PACK_BYTES` | 268435456 | 12 字节至 64 GiB |
| `FORGED_GIT_MERGE_COMMAND_SECONDS` | 30 | 1–3600 秒 |
| `FORGED_GIT_MERGE_PACK_SECONDS` | 45 | 1–3600 秒 |

Linux 每秒采样 cgroup v2。内存 high 或 max 事件增加、内存 PSI full 达到 2%、至少 5 个 CPU 周期中有 25% 被限流，或 CPU PSI some 达到 25% 时，默认将打包和推送并发减半至配置下限。在途任务自然结束，压力缓解后每秒加 1。缺少 PSI 时仍检查限流和内存事件，基础采样不可用时恢复固定上限。

I/O PSI full 连续两次达到 10% 时，打包和推送并发同样减半，连续两次低于阈值才恢复常规扩容。共享包发送单独调节。`forged_git_io_pressure_samples_total` 统计持续拥堵的采样次数，实际降载次数见 `forged_git_pack_reductions_total` 和 `forged_git_receive_reductions_total`。

共享包发送遇到内存压力立即降载。推送连续两次满载且排队数达到推送上限，或共享发送满载排队且连续两次吞吐低于移动平均值的 75% 时，还要满足 CPU 压力或推送排队数达到推送上限两倍才降载。吞吐按 HTTP 取走的包字节数计算，每次采样权重为 1/4，队列消退后重置。对照 `forged_git_pack_stream_bytes_total`、`forged_git_pack_stream_limit` 和 `forged_git_pack_stream_reductions_total`。

发送槽分配后才为每个请求准备分块索引或磁盘读取流。仍有排队且本次采样的平均等待达到排队时限一半时，降载目标下限提高到发送上限的 2/3（向上取整，保留更高的配置下限）。并发已低于该值时每次恢复一个槽位。无新样本时沿用上次判断，队列清空后重置。内存压力或 CPU 限流达到阈值时取消该保护。

仅当压力来自 25% 至不足 50% 的 CPU 等待、用核低于可用并行度的 75%、数据库连接池未满，且连续两次采样的等待数都达到推送并发时，接收并发向可用并行度逐步调整。该目标不高于接收上限的一半（向上取整），也不低于配置下限。打包仍按原规则降载。监控 `forged_git_pack_limit`、`forged_git_receive_limit`、`forged_db_pool_limit`、`forged_db_pool_size`、`forged_db_pool_idle`。

Git 克隆和 Runner 源码检出各自排队，共享打包总上限。推送日志按仓库顺序处理，有空闲槽位时可接收其他仓库的新推送。

`forged_git_receive_waiting` 包括等待推送名额和仓库策略锁的请求。`forged_git_pack_waiting` 和 `forged_git_pack_stream_waiting` 分别统计等待打包和等待共享包发送的请求。发送等待沿用本次请求的排队截止时间，超时返回 503。响应读完或取消时释放槽位。用同一时间窗口内 `_wait_seconds_total` 的增量除以 `_admissions_total` 的增量，得到结束等待的请求平均等待秒数，含取消和失败。分母为零时无样本。

Runner 空闲时只发起一次长轮询，领取成功后逐步增加至最多 4 个并行请求。领取中的请求和运行中的任务合计不超过 `--concurrency`。队列为空时服务端等待新任务通知，领取竞争时由本实例的领单完成通知唤醒，未收到通知时按 8–128 毫秒指数退避重试，沿用同一个 2 秒长轮询期限。

Runner 领取作业 3 秒后开始续租，正常间隔 15 秒。服务端最多等待 12 秒，手动取消或合并队列撤销在事务提交后唤醒同实例上的对应作业。跨实例由续租时的数据库校验识别撤销。部署时为续租请求保留至少 20 秒的反向代理超时。

相同 HTTP 克隆请求独立鉴权后组批，共享内存总预算为 64 MiB，单包最多 16 MiB。最后一个读者释放某个 128 KiB 数据块时归还该块容量。等待共享缓冲和启动打包共用同一排队时限，超时整批返回 503。

超过内存预算的包可写入匿名临时文件。累计 32 段或达到 1 MiB 就批量写入，末批按实际长度写入。各读者独立定位，复用相同位置的活跃数据块。最后一个读者退出后释放文件。预算不足或写入失败时回退至独立传输。

在同一时间窗查看 `forged_git_pack_spool_chunks_total` 和 `forged_git_pack_spool_batches_total` 的增量，两者之比为每批平均段数。`forged_git_pack_disk_responses_total` 和 `forged_git_pack_spool_fallbacks_total` 统计共享响应和回退次数。`forged_git_pack_spool_read_bytes_total` 和 `forged_git_pack_spool_reused_bytes_total` 统计读取和复用字节数。建议将 `TMPDIR` 指向有足够空间的本地磁盘。

本机 Linux Docker Runner 每 2 秒采样一次，连续两次拥塞才减半并发，连续两次缓解才加 1，已领取作业继续执行。整机 CPU PSI some 达到 85% 或作业组达到 25% 判为拥塞。两者都检查内存 PSI full 2% 和 I/O PSI full 10%。远程引擎使用固定上限。指定专用组时须能读取宿主机 cgroup，空组释放后继续采样整机。

Git 2.34 起，仓库容量巡检利用空闲打包槽维护提交图、路径过滤器和多包位图，单仓库索引维护限时 300 秒。

默认的 `actions/checkout` 直接记录已检出提交。Docker 作业只有一条普通命令时可直接运行，包括指定工作目录的步骤。多条命令继续共用作业内的容器。

常驻 Docker 和 Kubernetes Runner 按仓库复用已校验的 Git 包，每进程最多缓存 8 个仓库，每仓库最多 32 个包、合计 512 MiB 磁盘空间。同一进程内并发检出同一仓库的同一提交时，其他作业最多等待首个作业 5 秒，超时后独立拉取。每个作业单独鉴权并使用独立工作区。增量校验失败时重试一次全量检出，进程重启后重新预热。

合并候选限制为两个并发。游戏素材优先使用 Git LFS。用代表性分支测量合并耗时、对象体积、临时盘与内存峰值，再逐项调整预算。Compose 可用 `FORGED_MEMORY_LIMIT`、`FORGED_CPU_LIMIT`、`FORGED_PIDS_LIMIT` 限制服务，PostgreSQL 对应使用 `FORGED_POSTGRES_` 前缀。默认沿用宿主机额度。`FORGED_CPUSET_CPUS` 和 `FORGED_POSTGRES_CPUSET_CPUS` 可分别指定服务和数据库的逻辑核范围。先按宿主机拓扑核对有效 CPU，留空则由系统调度。Agent 切换容器时继承原有内存、CPU、绑核和进程数限制。

### 混合负载复测

Linux glibc 镜像和 systemd 服务默认设置 `MALLOC_ARENA_MAX=4`、`MALLOC_MMAP_THRESHOLD_=1048576`，减少大块临时分配释放后的常驻内存。自举升级前重建运行基础镜像。调整时对比相同负载下的匿名内存峰值、结束值和 P95。

用 `FORGED_TEST_LFS_MIB=256 FORGED_TEST_LFS_RATE=3M bash backend/tests/acceptance/test-repository-workflows.sh` 验证 256 MiB LFS 对象限速上传、续传、越界拒绝和字节一致性。

用 `FORGED_TEST_LFS_MIB=128 python3 backend/tests/acceptance/test-shared-storage.py --lfs-concurrency postgres` 验证错误上传被拒绝、8 个账号跨两个进程上传同一对象、断点下载和配额竞争。换成 `sqlite` 可测单进程。`--restore-drill` 同样接受 `FORGED_TEST_LFS_MIB`，恢复前后流式校验素材摘要、权限和用量。通过 `FORGED_BIN` 指定服务端二进制。

同一进程内，同仓库同对象的并发上传最多等待首个写入者 20 秒。成功后，其余请求校验内容和写权限，省去重复暂存。失败时下一位接手，超时则按可用暂存预算独立写入。不同进程仍分别暂存，发布时通过共享锁和数据库事务去重。

用 `python3 backend/tests/acceptance/test-shared-storage.py --lfs-batch postgres` 验证私有仓库的 1,025 个对象。前 1,024 个对象按 7 种大小分配 `FORGED_TEST_LFS_MIB` 指定的总量（默认 1 MiB），16 路并发读写，逐个流式校验摘要。最后一个对象验证重复上传和未成功下载的访问记录。新对象的最后下载时间初始为空，重复上传保留原值。首次读完响应内容后记录时间，后续只向前更新。每个写实例最多排队 512 个对象 ID，每批最多收集 20 毫秒。队列满时对下载施加背压，正常停服时排空。访问时间用于统计，异常退出可能丢失尚未写入的时间记录。

在专用测试实例验证，混合压测需要 Python 3.12、Git、Docker 和同版本 Runner。在独立虚拟环境中执行 `python3 -m pip install --only-binary=:all: -r backend/tests/performance/requirements.txt`。把测试管理员的 `repo,admin` PAT 注入 `FORGED_PERF_PAT`，将 `--job-api-url` 设为作业容器可达的 Forge 地址。以下地址适用于 Docker Desktop。

```bash
make runner
python3 backend/tests/performance/mixed.py \
  --base-url http://127.0.0.1:8080 \
  --job-api-url http://host.docker.internal:8080 \
  --users 8 --trials 32 --repositories 4 --runners 4 \
  --repo-mib 8 --artifact-kib 1024 --secret-protection
```

可重复传入 `--max-p95 pr_open=500 --max-p95 pr_merge=500 --max-p95 repo_read=100`，单位为毫秒。指定 `--server-cgroup` 后可加 `--max-anon-mib 256`。用 `--report result.json` 保存结果，任一流程失败或超预算都返回非零。领单耗时包括容量不足时的等待，空闲唤醒需单独测试。

仓库读取、PR 创建和合并记录端到端、服务端处理（`_server`）和其余耗时（`_outside`）。`_headers` 从请求开始计至收到响应头，包含服务端处理。`_body` 记录随后读取和解析响应的时间。`_client_cpu` 记录请求期间整个事件循环线程的 CPU 时间，包含其他并发会话。各项均可设置 `--max-p95`。`slowest_5_percent` 展示各操作最慢 5% 的同批请求均值，不同指标的 P95 不能相加。

创建 PR 时，`pr_access_pool` 和 `pr_access_query` 分别记录鉴权连接等待和查询耗时。`pr_plan` 包含打开仓库、读取分支和准备工作流。`pr_writer` 记录分支排队，`pr_counter_queue` 记录同仓库编号排队，`pr_verify_queue` 和 `pr_verify_start` 分别记录 Git 校验进程的排队和启动时间。`pr_db_begin` 包含等连接和开启事务，`pr_db_hold` 从事务开启后计至提交完成。`pr_db_allocate` 包含权限复核、分配编号和插入 PR。随后引用锁定（`pr_refs`）与评审、通知和 CI 写入并行，两者共用的时间段计入 `pr_prepare`。合并分段从进入合并逻辑开始，不含请求鉴权。

GitHub 手动运行 ci 时可选 1–200 个并发用户。SQLite 和 PostgreSQL 使用独立空库，分别上传 `mixed-workload-sqlite` 和 `mixed-workload-postgres`。

Linux 本机设置 `FORGED_BIN`、`FORGED_RUNNER_BIN` 后运行 `python3 backend/tests/acceptance/test-runner.py --mixed-users 30 --report result.json`，自动创建独立服务、账号与 4 个 Runner。默认 SQLite，PostgreSQL 需用 `FORGED_TEST_RUNNER_POSTGRES_URL` 指定用后销毁的空库。调整 `--runner-concurrency` 时同步调整 `FORGED_RUNNER_DOCKER_CPU_MILLIS` 与 `FORGED_RUNNER_DOCKER_MEMORY_MIB`，保持作业总预算一致。

`pr_merge_checks` 记录密钥扫描与 Git 发布准备并行执行的总耗时。`pr_merge_scan` 和 `pr_merge_prepare` 分别记录两项耗时，两者有重叠。

单机压测用 cgroup v2 隔离服务、客户端和 Runner。以下示例适用于 10 个逻辑 CPU、独立 PostgreSQL 空库和 4 个共享 Runner。按主机拓扑调整核分配。数据库和 Docker 作业容器单独计量。

```sh
ulimit -n 8192
FORGED_TEST_RUNNER_POSTGRES_URL="${FORGED_TEST_RUNNER_POSTGRES_URL:?请指定独立验收空库}" \
FORGED_GIT_PACK_CONCURRENCY=24 FORGED_GIT_RECEIVE_CONCURRENCY=8 FORGED_POSTGRES_POOL_LIMIT=16 \
FORGED_RUNNER_DOCKER_CPUSET_CPUS=4-9 FORGED_RUNNER_DOCKER_CPU_MILLIS=666 FORGED_RUNNER_DOCKER_MEMORY_MIB=682 \
systemd-run --user --scope -p CPUQuota=500% -p MemoryMax=5G -p TasksMax=2400 \
  python3 backend/tests/acceptance/test-runner.py --load-cpu-percent 300 --runner-cpu-percent 50 \
  --server-cpus 0-3 --load-cpus 6,7,8,9 --load-processes 4 --packed-clone \
  --mixed-users 200 --shared-runners --runner-concurrency 3 \
  --max-p95 repo_read=100 --max-p95 pr_open=500 --max-p95 pr_merge=500 --max-anon-mib 256 --report result.json
```

作业默认用 `python:3.13-alpine`。在各 Runner 上运行 `docker build --target python-ci -t forged-ci-python:3.13 .` 可预编译标准库。保持 CPU、内存、并发和负载不变，加 `--job-image forged-ci-python:3.13` 对照 `program_setup_cpu`、`dispatch_to_claim` 和 `push_to_ci_success`。报告记录镜像引用。其他工具链需用对应的真实作业单独测量。

`--load-processes` 默认为 1。上例将会话均分到 4 个进程，共享客户端资源上限。每个进程分别调度 HTTP 请求与 Git 子进程。不同进程数的结果应分开比较。

所有账号准备好工作目录后同步起跑，每个账号用独立的 HTTP 会话。首次 `repo_read` 从所有进程共同的起跑时间计至响应解析完成，包含事件循环排队（`_client_queue`）。`repo_read_to_clone` 计至克隆子进程创建完成，`repo_read_to_checkout` 计至克隆和检出返回，可用 `--max-p95` 分别限制。比较时核对报告中的 `http_client`、`load_processes` 和 `scopes.load.cpu_max`。

`_connect` 记录建连耗时，复用时为零。`_send` 记录发送耗时，`_response_headers` 从发送完成计至读完响应头。三项都包含客户端调度等待，响应阶段还包括服务端处理。隔离压测的 `network_namespace` 记录当前网络命名空间的监听队列溢出、丢弃和 SYN 重传增量，可能包含同机其他服务的流量。

独立验收作业组时，设置 `FORGED_RUNNER_DOCKER_SLICE` 和 `FORGED_RUNNER_DOCKER_CPUSET_CPUS`，把作业限制在一个可用逻辑核心。加 `--archive-source --verify-runner-pressure` 验证二进制文件压缩、解包、逐文件校验和并发调节。必须观测到作业组单独触发降载且所有调节过的 Runner 都恢复到上限。恢复等待不计入工作负载用时。

固定打包上限、数据库池和 Runner 预算，单独调整 `FORGED_GIT_RECEIVE_CONCURRENCY`。普通克隆和 `--packed-clone` 分开复测，对照推送、创建、合并和 CI 排队的 P95。若最慢 5% 的请求同时卡在 `pr_db_allocate` 和 `pr_db_commit`，检查 PostgreSQL 的 `transactionid`、`WALWrite` 和 `WALSync` 等待。报告中的 `peak_rss_bytes` 仅含服务主进程。

报告的 `scopes` 给出各组平均用核、限流周期和压力。启用 `--load-cpu-percent` 后，可追加 `--runner-cpu-percent` 为每个 Runner 进程单独设置 CPU 配额。作业容器仍使用自己的资源限制。Linux 上加 `--server-cpus 0-3` 可用 taskset 绑定 Forge 和 Git 子进程，实际范围记录在 `server_cpus`。两项均启用时，可用 `--load-cpus 6,7,8,9` 将开发者请求和 Git 客户端限制在指定 CPU 上，Git 子进程的 nice 值增加 5。加 `--git-client-cpus 7,8,9` 可将 Git 客户端约束在 `--load-cpus` 的子集，给 API 客户端预留调度空间。这些选项不独占 CPU，不改变配额。对照时记录服务、客户端和作业容器的核分配。

同机验收自动开启 `FORGED_CI_TRACE_TIMINGS=1`，以单调时钟记录流水线阶段。日志只包含数字 ID、阶段和计时值。单独运行 mixed.py 时，`--server-timings` 接收同机服务日志路径，省略时使用 API 的 UTC 时间。报告的 `ci_clock` 标明来源。

- Linux 能读取线程 `schedstat` 时，`*_client_run_delay` 记录请求前后压测线程就绪等待 CPU 的时间差。这段等待可能与服务端处理重叠，仅用于排查客户端争用，不能从端到端延迟中扣除。
- 同机 HTTP 克隆按启动、引用通告、协商、鉴权、响应准备、等待共享发送槽和传输至进程退出分段。客户端另计响应解析完成到 Git 线程接手的 `clone_launch_queue` 和创建子进程的 `clone_spawn`，两者已包含在启动时间中。`clone_prepare` 对共享包计至打包完成，对独立传输只计至响应就绪。`clone_stream_wait` 对独立传输为零。`clone_transfer_to_exit` 包含网络传输、客户端解包和检出。

- 克隆通过 Git Trace2 统计 HTTP 助手 `clone_http`、抓取 `clone_fetch_pack`、索引或解包 `clone_ingest` 和工作树更新 `clone_checkout`。前三项嵌套，接收对象时可能仍在等待数据，不能相加或等同于 CPU 用时。Git 未上报的阶段不参与统计。
- `push_admission` 记录鉴权后等待接收名额和仓库策略锁的时间。`push_policy` 记录接收准备，`push_receive` 计时到 Git 返回首个数据块。对照 `slowest_5_percent.git_push` 判断慢推送的主要开销。
- `post_receive_wait` 从 Git 推送返回算到流水线创建，提前创建记为 0。`created_to_dispatch` 和 `dispatch_to_claim` 分别记录调度和领取等待。
- `runner_checkout` 记录检出，`runner_setup` 记录检出后到所有准备就绪的时间，`runner_execute` 记录执行器准备与运行。`runner_network` 单独记录 Docker 网络准备，与检出和变量加载并行，不能重复相加。领单到完成还包含通信和清理。
- 同机隔离验收将领取到结束拆为程序启动前 `claim_to_program`、准备 `program_setup`、上传 `program_upload` 和退出上报 `program_to_finish`。准备阶段另计容器内主线程 CPU 时间 `program_setup_cpu` 和 Linux 可读时的就绪等待 `program_setup_run_delay`。用同一批作业的平均值比较，分段 P95 不能相加。
- `runner_sources` 统计全量拉取（`full`）、增量拉取（`delta`）、直接复用（`cached`）和缓存校验失败后全量重试（`retry`）的作业数。
- `queue_all_busy`、`queue_repo_busy`、`queue_repo_has_free_slot` 分别记录每个作业等待时全满、仅所属仓库满和所属仓库有空位的时长。三项之和须等于该作业的 `dispatch_to_claim`，累计秒数见 `queue_job_seconds`。占用按领取到完成计，空位可能仍在清理或上报。同机测试按 `runner_capacity_changes` 调整可用槽位，使用 UTC 时间且容量变化时省略该统计。
- `runner_slot_seconds` 按实际领取、完成和并发上限变化计算槽位占用。`busy` 为所有作业占用槽位的总秒数。等待作业数达到配置槽位总数时，记录积压时长 `backlog_elapsed`、占用和空闲槽位秒数。用 `backlog_busy / (backlog_busy + backlog_idle)` 计算这段时间的利用率，分母为零时无样本。
- `runner_refill_wait` 按每个 Runner 最早空出的槽位匹配下一次领单，只累计其作用域内有作业等待的时间，初次领单从首次有需求开始。它包含上报、清理与调度，可用 `--max-p95 runner_refill_wait=毫秒数` 约束。各次领单的等待之和加上缩容回收和结束时尚未占用的空闲时间，须等于 `idle_with_demand`。
- `--repo-mib` 设置每个仓库的不可压缩数据量。验证大包共享可指定 24，并对照 `FORGED_GIT_SPOOL_MIB=0`。
- 默认用独立仓库 Runner 与普通 Git 克隆。只在隔离的临时实例上用 `--shared-runners` 对照共享执行池。用 `--packed-clone` 对照 Forge CLI 的 `fetch.unpackLimit=1`。两项分别记录在报告中。

可加 `--source /path/to/trusted.git` 将已有 Git 历史复制到隔离私有仓库，源仓库须可信且没有 `.forge`。使用仓库级 Runner 时每个仓库至少一个。`--runner-concurrency` 指定每个 Runner 的并发上限，默认 1。记录拓扑、版本、参数、完成率、各阶段 P50、P95 与失败原因。在同一 Linux 主机加 `--server-cgroup /sys/fs/cgroup/服务目录`，每 200 ms 采样 `memory.stat` 的 `anon`，涵盖 Git 子进程，排除文件缓存。单独记录主进程 `VmHWM`、数据库及 Runner 用量。脚本用合成仓库、账号和 Runner，退出时清理测试资源。复测 SQLite 与 PostgreSQL 时保持版本、拓扑参数和仓库规模一致。

## 日常排查

| 现象 | 检查 |
| --- | --- |
| `/readyz` 返回 503 | 核对数据库、共享挂载、目录权限、磁盘余量及 Git 和 curl 的 PATH。Git 所在目录须用绝对路径，变更安装位置后重启服务和 Runner。 |
| clone URL 或登录回调指向本机 | 检查 `FORGED_PUBLIC_URL`、可信代理 CIDR 和转发头，核对 IdP 回调。 |
| Git SSH 认证失败 | 用 `ssh -vT -p 2222 git@forge.example.com` 检查公钥和握手。主机指纹变化时先通过可信渠道核对新指纹。 |
| Git push 超时或后续动作未触发 | 查看代理请求体和超时配置，检查 `repos/.forged-push-outbox` 的最早记录及服务日志。中断后的合并先查实际引用再重试。 |
| 流水线等待或租约过期 | 检查依赖、环境审批、Runner 在线和标签、Docker 与作业访问地址。重试前核对已产生的外部变更。 |
| 恢复后无法解密 CI 密钥 | 核对恢复的 `.internal_token` 是否与数据库快照匹配。 |
| SQLite 持续锁等待 | 检查磁盘 I/O、写入量与 CI 并发。在本地 SSD 复测，可按实际负载评估 PostgreSQL。 |

`/admin/storage` 查看回收站、CI 清理、包完整性和备份镜像。Webhook 租约过期后可由其他副本重投，接收方按 `X-Forged-Delivery` 去重。
维护窗口外保留 `ssh_host_ed25519`。计划轮换时先停机更新所有副本，公示新指纹并通知用户核对后更新 `known_hosts`。
