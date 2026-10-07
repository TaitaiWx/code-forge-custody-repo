# forged 故障排查手册 / Troubleshooting

按症状索引。每条都包括「**怎么确认**」「**怎么修**」「**怎么避免再出现**」。

---

## 目录

- [启动 / 部署类](#启动--部署类)
- [git push / clone 类](#git-push--clone-类)
- [Web UI 类](#web-ui-类)
- [CI / 流水线类](#ci--流水线类)
- [包仓库类](#包仓库类)
- [备份 / 恢复类](#备份--恢复类)
- [认证 / 2FA / OIDC 类](#认证--2fa--oidc-类)
- [性能类](#性能类)

---

## 启动 / 部署类

### `forged serve` 启动后立刻退出 / panic

**确认**:
```bash
journalctl -u forged --no-pager | tail -50
# 或:cat /var/log/forged.log
```

**常见原因 + 修复**:

| 错误信息 | 原因 | 修 |
|---------|------|-----|
| `bind: address already in use` | 8080 端口已被占用 | `FORGED_HTTP_ADDR=:8081 forged serve` 或 `lsof -i :8080` 杀掉冲突进程 |
| `permission denied: forged.db` | 数据目录权限 | `chown -R forged:forged /var/lib/forged` |
| `disk I/O error` | 磁盘满 / 坏盘 | `df -h` 查空间;`smartctl -a /dev/...` 查盘 |
| `migrate: ...` | DB 迁移失败 | 备份后 `forged doctor`;最坏情况从备份恢复 |
| `git: not found in PATH` | 系统没装 git CLI | `apt install git` / `yum install git` |

### `/healthz` 200 但 `/readyz` 503

**确认**:
```bash
curl -s http://localhost:8080/readyz | jq
```

会返回 JSON 列出哪个 check 挂了。常见:
- `db: fail` → SQLite 文件被锁 / 损坏。`forged doctor` 检查。
- `git_cli: fail` → systemd unit 的 PATH 缺 `/usr/bin`,在 unit 加 `Environment=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`
- `data_dir_writable: fail` → 磁盘满或权限错

---

## git push / clone 类

### `Permission denied (publickey)` SSH push

**确认**:
```bash
ssh -vT git@forge.example.com  # 看握手细节
```

**修**:
1. 浏览器打开 forge → Settings → SSH keys,确认你贴进去的是 `~/.ssh/id_ed25519.pub`(.pub!)
2. 本地 `ssh-add -L` 看 agent 有没有这个 key
3. 远端 fingerprint 是不是变了:`ssh-keygen -R forge.example.com` 然后重连

### `remote: forged: refs/heads/main rejected: branch is protected`

**原因**:你直接 push 到了被 branch protection 锁住的分支。
**修**:开 PR 走 review + merge 路径。或让管理员去 repo Settings → Branch protection 暂时放开。

### `disk quota exceeded`

**修**:管理员涨配额:`sudo forged user quota alice 100GB`,然后再 push。

### push 卡住 / 超时

**确认**:`du -sh /var/lib/forged/repos/alice/myrepo.git` —— 仓库太大?
**常见**:
- 推送了大文件(>100MB binary)。考虑 git-lfs(forged 不内置 LFS,但兼容外部 LFS server via env var)
- 反向代理超时太短:nginx `client_max_body_size 500M; proxy_read_timeout 600s;`

### `git clone` URL 显示 `127.0.0.1:8080`

**修**:管理员设 `FORGED_PUBLIC_URL=https://forge.example.com` 后重启。详见 `DEPLOY.md` § 反向代理。

---

## Web UI 类

### 页面打开是空白(白屏)

**确认**:浏览器 DevTools Console。
**常见**:
- React error #310 等 → 升级到最新 forged(我们已修)
- Asset 404 → 反向代理把 `/assets/` 缓存了旧版本。`docker compose down && up -d` 或浏览器硬刷新 `Cmd+Shift+R`。

### 页面里中英文混杂

**修**:右上角 EN/中文 切换按钮。bug 报告:[github.com/fengwenxuan/forged/issues](https://github.com/fengwenxuan/forged/issues)。

### 页面 401 反复 redirect 登录

**确认**:Cookie 是否被屏蔽(隐私扩展)。
**修**:把 forge 域加到 Cookie 白名单。或检查反向代理是不是没传 `Cookie` header。

### `pattern attribute ... is not a valid regular expression` 控制台报错

**修**:升级到最新版(R26 已修)。

---

## CI / 流水线类

### Pipeline 一直 pending

**确认**:`/admin → System → Queues` 看 `ci_queue_depth` 和 `ci_workers` 数。

**常见**:
- workers=0 — 配置 `FORGED_CI_WORKERS=2` 至少 2
- 所有 worker 都卡在某个 job(死锁/超时太长) — 浏览器进 Pipelines → Cancel 卡住的 job
- Docker daemon 未跑:`systemctl start docker`,或设 `FORGED_CI_DOCKER=false` 走本地 exec

### `docker: Cannot connect to the Docker daemon` 在 job 日志里

**修**:
- 主机装了 docker:`systemctl start docker; usermod -aG docker forged`,重启 forged
- 主机没 docker(K8s/macOS dev):`FORGED_CI_DOCKER=false`,job 用宿主 shell 跑(注意安全)

### Job 永远 stuck "running"

**修**:job 默认 60 分钟硬超时。如果一直在 running:数据库里手动 cancel。
```bash
sqlite3 /var/lib/forged/forged.db \
  "UPDATE jobs SET status='canceled', exit_code=-1 WHERE status='running' AND started_at < datetime('now','-2 hours');"
```

### `actions/<name>@v...` 失败 "not implemented"

**修**:forged 只翻译 `actions/checkout`、`actions/setup-{node,go,python,java}`、`actions/cache`、`actions/upload-artifact`、`actions/download-artifact`。第三方 action 不支持,改成等价的 `run:` shell。

---

## 包仓库类

### `docker push` 401 unauthorized

**修**:
1. 重新 login:`docker login forge.example.com -u alice -p fpr_xxx`
2. 检查 token 没过期:Web UI → Packages → Registry tokens
3. tag 必须用全路径:`forge.example.com/alice/myimage:v1`(不能是 `myimage:v1`)

### `npm publish` 403 EFORBIDDEN

**修**:发布的命名空间必须是你自己。`package.json` 里 `name` 必须是 `@alice/foo` 或 `alice/foo`(forged 用 owner 命名空间)。

### Docker pull 报 manifest unknown

**确认**:
```bash
curl -u alice:fpr_xxx https://forge.example.com/v2/alice/myimage/tags/list
```
**修**:tag 名不对 / push 没成功完整。重新 push。

---

## 备份 / 恢复类

### 自动备份没在产生

**确认**:`/admin/storage → 后台任务最近一次运行` 看 `backup` 行。
**修**:`FORGED_BACKUP_SCHEDULE_HOURS` 是不是 0(默认 24)。

### 备份解密失败

**确认**:文件首 8 字节是 `FORGEDB1`?
```bash
head -c 8 /var/lib/forged/backups/forged-*.tar.gz.enc
```
**修**:启动 forged 时配的 `FORGED_BACKUP_PASSPHRASE` 必须跟当时一致。**密码丢了 = 备份永久不可读**。请把 passphrase 存到密码管理器。

### 恢复后 secrets 全部解密失败

**修**:`.internal_token` 文件没随备份恢复。备份 tarball 必须包含 `<data-dir>/.internal_token`。如果丢了 = 所有加密的 CI secrets 永远解密不了,只能重新填。

### S3 / rsync mirror 一直失败

**确认**:`/admin/storage → 备份镜像同步` 看 `last_err_msg`。
**常见**:
- `aws CLI not found` → 装 awscli
- `Permission denied (publickey)` → ssh key 不对,`ssh-add` 加进 forged 用户的 agent

---

## 认证 / 2FA / OIDC 类

### 启用了 2FA 后丢手机进不去

**修**:用恢复码登录。每个账号在启用 TOTP 时都给了 10 个一次性恢复码。如果你也丢了 → 联系管理员:
```bash
sudo sqlite3 /var/lib/forged/forged.db "UPDATE totp SET enabled=0 WHERE user_id=$(sudo sqlite3 /var/lib/forged/forged.db \"SELECT id FROM users WHERE username='alice'\");"
```
然后让用户重新启用 + 备份恢复码到密码管理器。

### OIDC 回调地址错了 / 一直回 IdP 登录页

**修**:让管理员设 `FORGED_PUBLIC_URL=https://forge.example.com`(回调拼接基于这个),并在 IdP 上配回调:`https://forge.example.com/api/auth/oidc/<provider-name>/callback`。

### 强制 2FA 后所有用户被锁外面

**修**:管理员 SSH 到机器上,临时关 2FA:
```bash
sudo sqlite3 /var/lib/forged/forged.db "UPDATE site_settings SET require_2fa_global=0;"
```
然后让所有用户启用 2FA,再开回去。

---

## 性能类

### Web UI 卡顿 / SQLite locked

**症状**:`database is locked` 在日志里。
**确认**:
```bash
ls -la /var/lib/forged/forged.db*
# forged.db-wal 多大?(>100MB 就异常)
```
**修**:
- 减少并发 push 数(限制 CI workers / 反向代理限速)
- 升级到 SSD(机械盘 IOPS 跟不上 SQLite WAL)
- 长期方案:用 litestream 把 SQLite 实时复制到第二台机,出问题切换

### `/api/repos` 响应慢

**确认**:`forged_http_duration_ms_bucket{le="100"}` vs `le="1000"` 比例。
**常见**:
- 仓库数 >1000 — 加索引 `CREATE INDEX IF NOT EXISTS idx_repos_updated ON repos(updated_at DESC);`(我们建表已加)
- 反向代理日志开太多 — 关掉 `access_log` 或异步写

### Background scrub 跑太久

**修**:调小 `ScrubBytesPerRun`,让每周 scrub 只校验 1 GiB(默认 5 GiB)。在 storage 工作器代码里改,或加 env(暂未暴露)。

---

## 找不到答案?

1. 看 `OPERATE.md` 里运维流程
2. `/admin/system/logs` 实时尾随日志
3. `/admin/audit` 看是不是有人误操作
4. 提 issue: [github.com/fengwenxuan/forged/issues](https://github.com/fengwenxuan/forged/issues),附 `forged version` 输出 + 复现步骤
