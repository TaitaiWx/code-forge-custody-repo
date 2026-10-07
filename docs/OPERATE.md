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
forged user disable alice               # 软删除,级联到其仓库,可从回收站恢复
forged user enable alice
forged user quota alice 50GB            # 0 = 不限
forged user delete alice
forged repo list | archive <o>/<n> | unarchive <o>/<n> | transfer <o>/<n> <new-owner> | delete <o>/<n>
forged audit tail -n=50 [-since=2026-10-01T00:00:00Z] [-action=repo.delete]
forged doctor                           # 检查 DB、目录、端口、依赖
```

所有读写数据目录的子命令(user / repo / audit / admin quota / doctor / backup / restore / replicate /
install)都接受 `--data-dir=DIR`,等价于 `FORGED_DATA_DIR`,两者同时存在时 flag 优先;都没设时为当前目录。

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
- 审计日志在 `/admin/audit`(可导出 CSV),也可配置 audit sink 推送到 file / syslog / webhook(见 API.md)。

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

- 每 `FORGED_BACKUP_SCHEDULE_HOURS`(默认 24)小时把整个数据目录(DB、repos、LFS、artifacts、
  `.internal_token`、SSH host key)打包到 `<data-dir>/backups/forged-<时间>.tar.gz`,保留最近
  `FORGED_BACKUP_RETAIN`(默认 7)份。
- `/admin` → 系统 → 备份:立即创建、列表、下载、清理、完整性校验(完整读一遍 tar.gz;加密备份
  用 `FORGED_BACKUP_PASSPHRASE` 解密后校验,口令错误会标记为不健康)。
- `FORGED_BACKUP_TARGETS` 配置后,每小时把最新一份推送到 rsync / S3 目标;状态和 `last_err_msg`
  在 `/admin/storage` 的「备份镜像同步」。
- Postgres 模式下 tarball 不含数据库,数据库需用 `pg_dump` / PITR 另行备份(手工备份可加 `--pg-dump`)。
- 秒级 RPO 用 Litestream,见 DEPLOY.md 第 6 节。

### 手工备份与恢复

```bash
# 不依赖运行中的实例
sudo -u forged forged backup --data-dir=/var/lib/forged /backup/forged-$(date +%F).tar.gz
#   --encrypt [--passphrase-file=FILE]  加密输出为 .tar.gz.enc
#   --pg-dump                          Postgres 模式:同时调用 pg_dump 写 <out>.pgdump(需在 PATH 中)

sudo systemctl stop forged                           # 或 docker compose down
sudo -u forged forged restore --data-dir=/var/lib/forged /backup/forged-2026-10-01.tar.gz --force   # 非空目录需 --force
sudo systemctl start forged
```

`backup -h` / `restore -h` 查看完整参数。Postgres 模式下 `forged backup` 会提示数据库不在归档里;
数据库用 `pg_dump --format=custom` 备份(或加 `--pg-dump`),`pg_restore --clean --if-exists --no-owner
-d "$FORGED_DATABASE_URL" forged.pgdump` 恢复。

> `.internal_token` 是 CI secrets 加密的密钥来源,必须和数据库一起恢复。丢失 = 所有 CI secrets
> 永久无法解密,只能重新录入。不要把 token 和数据库分开备份。

### 加密备份(`FORGED_BACKUP_PASSPHRASE`)

设置后自动备份会以 AES-GCM(Argon2id 派生密钥)加密为 `.tar.gz.enc`,文件头 8 字节为 `FORGEDB1`。
**口令丢失 = 备份永久不可读**,请存入密码管理器。

恢复时 `forged restore` 按文件头自动识别加密归档(与扩展名无关),用 `FORGED_BACKUP_PASSPHRASE`
或 `--passphrase-file=FILE`(取第一行)解密;未提供口令或口令错误会直接报错退出,不会写入半份数据:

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
- `/readyz`:能否服务流量,JSON 列出 `db`、`git_cli`、`data_dir_writable`,任一失败返回 503。

### Prometheus 指标(`/metrics`)

forged 自身不做 IP 过滤,务必在反向代理上限制为内网(nginx 样板已含)。导出的指标:

```
forged_build_info  forged_uptime_seconds
forged_http_requests_total{class="2xx|4xx|5xx"}  forged_http_duration_ms_bucket/_sum/_count
forged_ci_workers  forged_ci_queue_depth  forged_ci_active_jobs
forged_users  forged_repos  forged_active_sessions
forged_webhook_deliveries_failed_total
forged_last_backup_seconds                # 最新本地备份的 unix 时间(0 = 还没有)
forged_backup_mirror_failed_total         # FORGED_BACKUP_TARGETS 推送失败次数
forged_login_attempts_failed_total        # 密码/2FA 登录被拒(401)或被限流(429)次数
forged_audit_sink_last_ok_seconds{sink,kind}     # 每个启用的审计 sink 最近一次成功/失败投递时间
forged_audit_sink_last_error_seconds{sink,kind}
forged_go_goroutines  forged_go_gc_count_total  forged_go_memstats_heap_alloc_bytes  forged_go_memstats_heap_inuse_bytes
```

```yaml
- job_name: forged
  metrics_path: /metrics
  static_configs:
    - targets: ['127.0.0.1:8080']
```

Grafana 大盘:`deploy/grafana-dashboard.json`(Grafana → Import)。

### 告警规则

`deploy/prometheus-alerts.yml` 包含 forged 存活/readyz/错误率/延迟/CI 队列/磁盘、备份
(`BackupNotProducing`、`BackupMirrorRepeatedlyFailed`)、安全(`BurstOfFailedLogins`、`AuditSinkFailing`)
和 Litestream 等规则。告警和大盘引用的每个 `forged_*` 指标都有测试保证确实导出。`AuditSinkFailing`
在某个 sink 最近一次投递失败且之后没有成功时触发(没有审计事件的安静时段不会误报)。

Litestream 告警(需 `forged replicate --metrics-addr=:9090` 并抓取该端口;0.5 没有「上次同步时间」指标):

```yaml
- alert: LitestreamReplicationStalled      # 库在写,但 15 分钟没有 PUT 到副本
  expr: |
    (increase(litestream_txid[15m]) > 0)
      and on() (sum(increase(litestream_replica_operation_total{operation="PUT"}[15m])) == 0)
  for: 5m
- alert: LitestreamReplicaErrors
  expr: |
    sum(increase(litestream_replica_operation_errors_total[10m])) > 0
      or sum(increase(litestream_sync_error_count[10m])) > 0
  for: 10m
- alert: LitestreamDown
  expr: absent(litestream_db_size)
  for: 5m
```

另外建议:用 blackbox exporter 探测 `/readyz`,用 node exporter 监控数据目录剩余空间(<10% 告警)。

---

## 4. 性能基线与调优

实测(单台 M 系列 macOS 笔记本,默认配置,SQLite WAL):

| 场景 | 结果 |
|---|---|
| API 读(k6,25 VU) | 中位数 0.55 ms,P95 6.9 ms,157 req/s,检查 100% 通过 |
| 并发 push(10 worker × 5 commit,50 个分支) | 1 秒完成,0 失败,无 `database is locked` |
| 空闲资源 | 二进制 16 MB,启动 RSS 20 MB,空库 72 KB |

复测(须先起好实例):

```bash
make benchmark BASE_URL=http://localhost:8080 FORGED_PAT=forged_pat_xxx    # k6,scripts/loadtest/api.js
make stress-git REPO_URL='http://admin:forged_pat_xxx@localhost:8080/admin/loadtest.git'
```

调优顺序:

1. SQLite 默认已是 WAL + synchronous=NORMAL + 64 MiB cache + 256 MiB mmap,<200 人通常无需改动。务必用 SSD。
2. 看 `forged_http_duration_ms_bucket` 分布定位慢请求;反向代理的同步 access log 也可能拖慢。
3. `forged_ci_queue_depth` 经常顶满 → 调大 `FORGED_CI_WORKERS`(或注册外部 runner)。
4. `forged_go_goroutines` 持续上涨不回落 → 可能泄漏,收集 `/admin` 日志后找开发。
5. 真实硬件上 P95 > 500 ms 或频繁 `database is locked` → 考虑 Postgres 后端(DEPLOY.md 第 5 节)。

---

## 5. CI、Webhook 与存储维护

- **CI 超时**:每个 job 默认 60 分钟硬超时,workflow 里 `timeout-minutes:` 可改,上限 24h。
  手动取消:流水线详情页点「取消」。
- **Webhook**:每次投递记入 `webhook_deliveries`,失败按 5s → 30s → 2m → 10m → 1h 退避重试,
  最终失败标记为 `failed`,在仓库设置的 webhook 详情可见;累计数看 `forged_webhook_deliveries_failed_total`。
  投递记录保留 30 天。
- **后台存储任务**(`/admin/storage`):回收站(软删除的仓库/用户在 `FORGED_TRASH_RETAIN_DAYS` 天内可
  Restore)、CI 日志与 artifact 过期清理、孤儿 blob GC、每周完整性 scrub(每次最多校验 5 GiB)、git fsck 队列、
  备份镜像状态。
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

- **流水线一直 pending**:检查 `forged_ci_workers` / `forged_ci_queue_depth`;取消卡住的 job;
  Docker 没起则 `systemctl start docker`,或 `FORGED_CI_DOCKER=false`。
- **`Cannot connect to the Docker daemon`**:`usermod -aG docker forged` 后重启 forged;或改用 exec 模式(注意宿主安全)。
- **job 永远 running**(超过硬超时仍未结束,UI 取消无效时):

```bash
sqlite3 /var/lib/forged/forged.db \
  "UPDATE jobs SET status='canceled', exit_code=-1 WHERE status='running'
     AND started_at < strftime('%Y-%m-%dT%H:%M:%S','now','-2 hours');"
```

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
- **OIDC 登录报 409**:IdP 未返回 `email_verified=true`,而该邮箱已被本地账号占用 —— 在 IdP 侧验证邮箱,或管理员处理账号冲突。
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
