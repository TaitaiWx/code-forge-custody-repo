# 高可用 / 副本 / 容灾 (HA + Replication)

forged 默认是**单实例**架构(SQLite + 单 binary)。这一文讲怎么把它做成**生产级容灾**:磁盘坏了不丢数据,机器宕了 5 分钟内能恢复。

---

## 风险等级速查

| 部署方式 | 数据丢失风险 | 切换时间 | 配置复杂度 | 推荐场景 |
|---------|-----------|---------|----------|---------|
| 默认(单机 + 24h tarball) | 0–24h 数据 | 30 分钟 | 0 | 个人 / 5–10 人小队 |
| **+ Litestream 持续复制** | **数秒** | **15 分钟** | 5 分钟配 | **30+ 人公司,推荐** |
| Litestream + 热备机 | 数秒 | **<2 分钟** | 30 分钟配 | 50+ 人 / 关键业务 |
| 全 HA 主备 + load balancer | 数秒 | <30 秒 | 几小时 | OSS 公网 / SaaS |

---

## 推荐方案:Litestream 持续复制

[Litestream](https://litestream.io) 把 SQLite 的 WAL 变更**每 1 秒**打包成 LTX 文件增量推送到 S3(及 MinIO/R2/B2 等兼容存储)/ SFTP / GCS / Azure / 本地目录。
机器宕了之后,在新机器上 `litestream restore` 一条命令就能恢复到**最近 1 秒前**的状态。

forged 不需要做任何代码改动 —— Litestream 是**完全外挂**的 sidecar。`forged replicate` 只负责生成配置并拉起 litestream。

### 验证状态

| 后端 | 状态 | 怎么验证的 |
|------|------|-----------|
| `file://` | ✅ 已验证 | `scripts/litestream-ha-test.sh file` |
| S3 / S3 兼容(自定义 endpoint + path-style) | ✅ 已验证 | `scripts/litestream-ha-test.sh s3` |
| SFTP(私钥认证 + 固定 host key) | ✅ 已验证 | `scripts/litestream-ha-test.sh sftp` |

每个后端都跑的是同一条链路:`forged serve` 在线写入 → `forged replicate <url>` 持续复制 →
**主库仍在运行时**做一次 restore,确认刚写的 issue 已经在副本里(RPO 秒级)→ 停主库 →
restore 到全新目录 → `PRAGMA integrity_check` + 87 张表逐表行数一致 → 在恢复出的库上启动
`forged serve`,admin 能登录、repo 和 issue 通过 API 能读回。

验证环境:Litestream **0.5.11**,S3 用 gofakes3、SFTP 用 Go 写的 `pkg/sftp` 服务端
(`scripts/litestream-fakes/`,本机无 Docker 时使用)。脚本也支持
`LS_TEST_MODE=docker`(MinIO + atmoz/sftp 容器),但 Docker 模式这次没有在验证机上跑过。
真实 AWS S3 / 真实 NAS 没有测;上线前请把下面「上线前演练」那段对着你自己的存储跑一遍。

### 安装

**需要 Litestream ≥ 0.5**。`forged replicate` 生成的是 0.5 格式的配置(每个库只有一个
`replica:`,快照策略放在顶层 `snapshot:`)。0.3.x 的配置格式不兼容,0.3 的副本数据
(`generations/…`)0.5 也读不了。

```bash
# Ubuntu / Debian(版本号以 https://github.com/benbjohnson/litestream/releases 为准)
wget https://github.com/benbjohnson/litestream/releases/download/v0.5.11/litestream-0.5.11-linux-x86_64.deb
sudo dpkg -i litestream-0.5.11-linux-x86_64.deb

# macOS
brew install benbjohnson/litestream/litestream

litestream version   # 应该 >= 0.5
```

### 配置:用 `forged replicate` 生成

```bash
# S3(AWS)
forged replicate --data-dir=/var/lib/forged --config-only \
  's3://my-forge-backup/forged?region=us-east-1' | sudo tee /etc/litestream.yml

# S3 兼容(MinIO / R2 / B2 …):endpoint + path-style 放在 URL query 里
forged replicate --data-dir=/var/lib/forged --config-only \
  's3://forged-backup/forged?endpoint=https://minio.lan:9000&region=us-east-1&forcePathStyle=true' \
  | sudo tee /etc/litestream.yml

# SFTP:私钥认证 + 固定 host key(防中间人)
ssh-keyscan -t ed25519 -p 22 nas.lan > /etc/forged/nas.hostkey
forged replicate --data-dir=/var/lib/forged --config-only \
  --sftp-key=/etc/forged/backup_ed25519 --sftp-host-key-file=/etc/forged/nas.hostkey \
  sftp://backup@nas.lan:22/srv/backup/forged | sudo tee /etc/litestream.yml
```

S3 生成出来的就是脚本实测通过的配置(以 MinIO 为例):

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

SFTP:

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

- **S3 凭证不写进配置**,放环境变量 `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`
  (或 `LITESTREAM_ACCESS_KEY_ID` / `LITESTREAM_SECRET_ACCESS_KEY`),或用 IAM role。
  systemd 下放进 `EnvironmentFile=`。
- URL query 支持 `endpoint`、`region`、`forcePathStyle`、`skipVerify`(与 litestream 自己的 URL 参数同名)。
- SFTP 必须二选一:`--sftp-key=<私钥>`(推荐)或 URL 里带密码 `sftp://user:pass@host/path`。
  litestream 不支持 ssh-agent,两样都没有时 `forged replicate` 直接报错。
  `--sftp-host-key-file` 接受 `ssh-keyscan` 输出或 authorized_keys 格式;不给就不校验 host key(litestream 会打 warning)。
- SFTP 的 `path` 是服务器上的绝对路径(chroot 的 SFTP 服务就是 chroot 内路径),目录不存在会自动创建。
- **一个库只能有一个副本**(0.5 起 litestream 不再支持多副本)。要异地多份,在存储侧做(S3 跨区复制 / NAS 再 rsync)。
- `--metrics-addr=:9090` 会在配置里加 `addr:`,暴露 Prometheus 指标(见下面「监控」)。

### 运行

两种方式任选:

```bash
# A. 用 litestream 自带的 systemd unit(读 /etc/litestream.yml)
sudo systemctl enable --now litestream
journalctl -u litestream -f
# 应该看到 "ltx file uploaded" / "snapshot complete"

# B. 直接让 forged 拉起 litestream(前台运行,适合放进自己的 systemd unit / 容器)
AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=... \
  forged replicate --data-dir=/var/lib/forged --metrics-addr=:9090 \
  's3://forged-backup/forged?endpoint=https://minio.lan:9000&forcePathStyle=true'
```

`forged replicate` 会把 SIGINT/SIGTERM 转发给 litestream,`systemctl stop` / `docker stop`
时 litestream 会做完最后一次同步再退出。

### 验证复制在跑

```bash
litestream status -config /etc/litestream.yml
litestream ltx -config /etc/litestream.yml /var/lib/forged/forged.db   # 列出副本上的 LTX 文件

# S3 上的对象布局(0.5):<path>/ltx/<level>/<minTXID>-<maxTXID>.ltx
aws s3 ls s3://my-forge-backup/forged/ltx/0/ | tail -5
```

### 上线前演练

不要直接对着生产存储跑没验证过的复制配置。仓库里附带的脚本会对每个后端跑完整的
「在线写入 → 复制 → 在线 restore → 停机 restore → 逐表核对 → 在恢复库上启动 forged」流程:

```bash
scripts/litestream-ha-test.sh            # file + s3 + sftp 全跑
scripts/litestream-ha-test.sh s3         # 只跑 S3
scripts/litestream-ha-test.sh sftp       # 只跑 SFTP
LS_TEST_MODE=docker scripts/litestream-ha-test.sh s3   # 强制用 MinIO / atmoz/sftp 容器
FORGED_BIN=./forged scripts/litestream-ha-test.sh      # 复用已编好的 forged
```

依赖:`go`、`litestream`(≥ 0.5)、`sqlite3`、`curl`、`jq`、`python3`、`ssh-keygen`/`ssh-keyscan`。
`LS_TEST_MODE=auto`(默认)在 `docker ps` 能用时起容器,否则编译
`scripts/litestream-fakes/` 在本机起 S3/SFTP 假服务,不需要 Docker。脚本自己清理进程/容器,
成功时打印 `✓ Litestream round-trip verified`,失败时保留工作目录供排查。

如果失败了,生产配置八成也跑不通 —— 先把脚本里的配置和你的对齐再说。

---

## 灾难恢复演练(RPO < 5s, RTO ~15 分钟)

```bash
# 1. 备份机或新机:停 forged
sudo systemctl stop forged

# 2. 把 forged.db 恢复到最近一次同步(-o 的目标文件必须不存在)
#    有 /etc/litestream.yml(和主库同一份 `forged replicate --config-only` 输出)时:
sudo -E litestream restore -config /etc/litestream.yml \
  -o /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
#    没有配置文件时直接用副本 URL(S3 凭证走环境变量;S3 兼容存储带上 endpoint):
#    litestream restore -o /var/lib/forged/forged.db.restored \
#      's3://my-forge-backup/forged?endpoint=https://minio.lan:9000&forcePathStyle=true'
sudo sqlite3 /var/lib/forged/forged.db.restored 'PRAGMA integrity_check'   # 应输出 ok
# 旧的 -wal/-shm 必须一起删掉,否则 SQLite 会把旧 WAL 叠到恢复出的库上
sudo rm -f /var/lib/forged/forged.db-wal /var/lib/forged/forged.db-shm
sudo mv /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
sudo chown forged:forged /var/lib/forged/forged.db

# 3. 仓库目录:
#    a. 如果是同一台磁盘,啥都不用做。
#    b. 如果新机器,从你 S3 mirror 备份(R24 设的 FORGED_BACKUP_TARGETS)拉:
sudo aws s3 sync s3://my-forge-backup/repos /var/lib/forged/repos

# 4. 启
sudo systemctl start forged
curl http://localhost:8080/readyz   # 应返 200
```

**注意**:litestream 只复制 SQLite。git repos 是单独的 bare 仓库,要单独同步。
最简单办法:用 R24 的 backup mirror(rsync / S3)同步 `/var/lib/forged/repos`。

---

## 进阶:热备机(<2 分钟切换)

如果你不能容忍 15 分钟 RTO:

### 架构

```
        [ DNS ]
            |
   ┌────────┴────────┐
   |                 |
[primary]         [standby]
forged + litestream → S3 ← litestream + forged (cold)
   |                 |
   └─[NFS / rsync]───┘
   shared repos dir or
   periodic rsync of /var/lib/forged/repos
```

### 切换脚本(failover)

```bash
#!/usr/bin/env bash
# Run on standby when primary is dead.
set -euo pipefail

# 1. Stop standby's local forged if it was running idle
systemctl stop forged 2>/dev/null || true

# 2. Restore latest SQLite state from the replica (same /etc/litestream.yml
#    as the primary; restore refuses to overwrite an existing -o target)
rm -f /var/lib/forged/forged.db.restored
litestream restore -config /etc/litestream.yml \
  -o /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
[[ "$(sqlite3 /var/lib/forged/forged.db.restored 'PRAGMA integrity_check')" == ok ]]
rm -f /var/lib/forged/forged.db-wal /var/lib/forged/forged.db-shm
mv /var/lib/forged/forged.db.restored /var/lib/forged/forged.db
chown forged:forged /var/lib/forged/forged.db

# 3. Final repo sync from primary's last rsync mirror
aws s3 sync s3://my-forge-backup/repos /var/lib/forged/repos --delete

# 4. Start
systemctl start forged

# 5. Update DNS to point at standby
aws route53 change-resource-record-sets ...

echo "failover complete"
```

跑一次大约 1–2 分钟。

---

## 备份策略矩阵

| 数据 | 工具 | 频率 | 目标 |
|------|------|-----|-----|
| `forged.db`(元数据 — repos / users / PRs / issues) | **Litestream** | 持续 (~1s) | S3 |
| `forged.db`(归档 / 长期) | Litestream snapshot | 24h | S3 |
| `repos/` (git bare 仓库) | R24 backup mirror (rsync / aws s3 sync) | 1h–6h | S3 / NFS |
| `backups/` (R24 自动 tarball) | 本地保留 7 份 | 24h | local + S3 mirror |
| `.internal_token` | **必须**在每次备份里 | 跟 forged.db 一起 | 同上 |
| `ssh_host_ed25519` | 启动时生成,**必须**复制到新机 | once | 安全的密钥库 |

---

## 监控 + 告警

复制是好的,但**复制坏了没人知道**等于没复制。最低告警:

### Prometheus

```yaml
groups:
  - name: forged
    rules:
      # 需要 `forged replicate --metrics-addr=:9090`(配置里的 addr:)并让 Prometheus 抓它。
      # Litestream 0.5 没有「上次同步时间」指标(旧文档里的
      # litestream_replica_last_sync_seconds 不存在,那条告警永远不会触发),
      # 改成「库在写、但 15 分钟没有任何 PUT 到副本」。
      - alert: LitestreamReplicationStalled
        expr: |
          (increase(litestream_txid[15m]) > 0)
            and on() (sum(increase(litestream_replica_operation_total{operation="PUT"}[15m])) == 0)
        for: 5m
        labels: { severity: critical }

      - alert: LitestreamReplicaErrors
        expr: |
          sum(increase(litestream_replica_operation_errors_total[10m])) > 0
            or sum(increase(litestream_sync_error_count[10m])) > 0
        for: 10m
        labels: { severity: critical }

      - alert: LitestreamDown
        expr: absent(litestream_db_size)
        for: 5m
        labels: { severity: critical }

      - alert: ForgedReadyzFailing
        expr: probe_success{job="forged-readyz"} == 0
        for: 3m
        labels: { severity: critical }

      - alert: ForgedDiskFull
        expr: node_filesystem_avail_bytes{mountpoint="/var/lib/forged"} / node_filesystem_size_bytes < 0.10
        for: 10m
        labels: { severity: warning }

      - alert: BackupMirrorFailingRepeatedly
        expr: forged_backup_mirror_failed_total - forged_backup_mirror_failed_total offset 24h > 5
        labels: { severity: warning }
```

### Grafana dashboard

我们提供:`deploy/grafana-dashboard.json`(R27 加的)。在 Grafana → Import → 上传 JSON。

---

## 常见错误 / FAQ

**Q: SQLite 真的够支撑「生产级」?**
A: 看负载。50 用户 / 100 仓库 / 10 并发 push:够。500 用户 / 1000 仓库 / 50 并发 push:边缘,SSD + WAL mode + litestream 还能撑;再大就该考虑迁 PostgreSQL(我们暂未支持)。

**Q: 如果 Litestream 自己挂了我会知道吗?**
A: 不会,除非你开了 `--metrics-addr` 并配了上面的 `LitestreamDown` / `LitestreamReplicationStalled` / `LitestreamReplicaErrors`(`deploy/prometheus-alerts.yml` 里有同样的规则)。**这是配置 litestream 的人的责任**。

**Q: 能用 PostgreSQL 替代 SQLite 吗?**
A: 暂时不行。所有 store 代码都是 SQLite 方言(`AUTOINCREMENT`, `INSERT ... ON CONFLICT DO UPDATE`)。迁 PG 是 1-2 周工作。Roadmap 上有但优先级低。

**Q: litestream 占多少 IO / CPU?**
A: 实测 < 5% CPU,< 1 MB/s 网络(小变更)。跟 forged 跑同机零感知。

**Q: 我已经在用 R24 的 `FORGED_BACKUP_TARGETS=s3:...`,还需要 litestream 吗?**
A: **需要**。R24 是定时(每 N 小时)tarball,丢失窗口 = N 小时。Litestream 是持续 ≈ 1 秒。两个一起用最稳:litestream 抗机器宕,R24 tarball 抗误删 / 误改(可以 rollback 到任意快照)。
