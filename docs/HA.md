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

[Litestream](https://litestream.io) 把 SQLite 的 WAL 文件**每 1 秒**增量推送到 S3 / GCS / SFTP / Azure / 任意 NFS。
机器宕了之后,在新机器上 `litestream restore` 一条命令就能恢复到**最近 1 秒前**的状态。

forged 不需要做任何代码改动 —— Litestream 是**完全外挂**的 sidecar。

### 安装

```bash
# Ubuntu / Debian
wget https://github.com/benbjohnson/litestream/releases/download/v0.3.13/litestream-v0.3.13-linux-amd64.deb
sudo dpkg -i litestream-v0.3.13-linux-amd64.deb

# macOS
brew install benbjohnson/litestream/litestream
```

### 配置

`/etc/litestream.yml`:

```yaml
dbs:
  - path: /var/lib/forged/forged.db
    replicas:
      # S3 / S3-兼容 (MinIO/R2/B2/etc.)
      - type: s3
        bucket: my-forge-backup
        path: forged.db
        region: us-east-1
        access-key-id: AKIA...
        secret-access-key: ...
        # 或用 IAM role / IMDS。
      # 备份策略:每 24 小时存一份,保留 90 天的快照
      - type: s3
        bucket: my-forge-backup
        path: snapshots
        region: us-east-1
        retention: 2160h  # 90 天
        snapshot-interval: 24h
```

启动:

```bash
sudo systemctl enable --now litestream
sudo systemctl status litestream
# 应该看到 "successfully copied wal-segment"
```

### 验证复制在跑

```bash
# 看 litestream 状态
litestream replicas /var/lib/forged/forged.db

# 看 S3 上的对象
aws s3 ls s3://my-forge-backup/forged.db/ --recursive | tail -5
# 你应该看到 generations/<id>/wal/<index>.wal 文件不断更新
```

### 上线前先跑一次端到端演练

不要直接对着生产 S3 跑没验证过的复制配置。仓库里附带一个**用本机 MinIO
模拟 S3** 的脚本,会跑完整的 `seed → replicate → snapshot 落到 S3 →
restore → 验证数据完整` 流程:

```bash
make build  # 需要先有 ./forged
scripts/litestream-s3-test.sh
```

依赖:`docker`(跑 MinIO 容器)、`litestream` 二进制(`brew install
benbjohnson/litestream/litestream`)。脚本自己起 MinIO、自己创桶、自己
清理,跑完会打印 `✓ Litestream S3 round-trip works against MinIO`。

如果失败了,生产配置八成也跑不通 —— 先把脚本里的配置和你的对齐再说。

---

## 灾难恢复演练(RPO < 5s, RTO ~15 分钟)

```bash
# 1. 备份机或新机:停 forged
sudo systemctl stop forged

# 2. 把 forged.db 恢复到「最近一次 wal segment」
sudo litestream restore -o /var/lib/forged/forged.db.restored s3://my-forge-backup/forged.db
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

# 2. Restore latest SQLite snapshot from S3
litestream restore -o /var/lib/forged/forged.db s3://my-forge-backup/forged.db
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
      - alert: LitestreamLagging
        expr: time() - litestream_replica_last_sync_seconds > 60
        for: 5m
        labels: { severity: critical }
        annotations:
          summary: Litestream replication is >60s behind primary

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
A: 不会,除非你告警监控了 `litestream_replica_last_sync_seconds`。**这是配置 litestream 的人的责任**,我们文档里挂的告警规则就是这个。

**Q: 能用 PostgreSQL 替代 SQLite 吗?**
A: 暂时不行。所有 store 代码都是 SQLite 方言(`AUTOINCREMENT`, `INSERT ... ON CONFLICT DO UPDATE`)。迁 PG 是 1-2 周工作。Roadmap 上有但优先级低。

**Q: litestream 占多少 IO / CPU?**
A: 实测 < 5% CPU,< 1 MB/s 网络(小变更)。跟 forged 跑同机零感知。

**Q: 我已经在用 R24 的 `FORGED_BACKUP_TARGETS=s3:...`,还需要 litestream 吗?**
A: **需要**。R24 是定时(每 N 小时)tarball,丢失窗口 = N 小时。Litestream 是持续 ≈ 1 秒。两个一起用最稳:litestream 抗机器宕,R24 tarball 抗误删 / 误改(可以 rollback 到任意快照)。
