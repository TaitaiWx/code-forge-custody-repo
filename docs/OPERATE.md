# 日常运维 / Day-2 operations

## 创建用户(初始无 SMTP 时)

```bash
# 通过 CLI(交互式输入密码)
forged user add alice -email alice@example.com
```

加 `-admin` 创建管理员。

## 重置某个用户的密码(用户忘记密码 + 没配 SMTP)

```bash
forged user passwd alice
```

## 用户配了 SMTP 时的自助流程

1. 用户在登录页点 **「忘记密码?」**
2. 输入用户名或邮箱
3. 收到 reset 邮件,点击链接
4. 设置新密码,所有旧 session 自动失效

## TOTP 锁死(用户丢手机)

用户启用 2FA 时会拿到 10 个一次性恢复码(只显示一次)。
丢手机后,登录时输入恢复码即可。
如果连恢复码都丢了 → admin 帮忙在 `/admin/users` 直接关掉用户的 2FA。

## 看谁登录在哪

普通用户:`/account → Active sessions` 看自己的所有设备,可以单独吊销。
管理员:在 `/admin/system` 看 active_sessions 总数。

## 查看实时日志

不需要 `journalctl -f`,管理员直接进 `/admin/system` 看 **Recent logs (live tail)**。
所有 HTTP 请求(method/path/status/duration/actor/ip)都会打 INFO,
4xx 是 WARN,5xx 是 ERROR,可以直接定位异常。

## 备份恢复(灾难恢复)

```bash
# 拷贝最新的 tarball
scp server:/var/lib/forged/backups/forged-2026-04-30-*.tar.gz .

# 在新机器上
sudo systemctl stop forged   # 或者 docker compose down
forged restore forged-2026-04-30-*.tar.gz --force
sudo systemctl start forged
```

> tar.gz 包含 `.internal_token`,这是解密 CI secrets 的密钥派生源。
> **千万不要**分别备份(漏掉 token 会让所有 CI secrets 永久不可用)。

## CI 任务卡死

每个 CI job 默认 60 分钟硬超时(`timeout-minutes:` 在 workflow 里可改,上限 24h)。
卡死的 worker 会自动 kill。
手动取消:`/repos/<owner>/<name>/pipelines/<id>` 上点 **Cancel**。

## Webhook 失败

每个 webhook 投递都会进 `webhook_deliveries` 表,失败按指数退避重试 5 次:
5s → 30s → 2m → 10m → 1h。
全部失败后状态改为 `failed`,在 repo settings 的 webhook 详情页可见。
最大失败计数:`/metrics → forged_webhook_deliveries_failed_total`。

## 改密码 / 旋转 admin

```bash
forged user passwd admin
```

## 换 SSH host key

`<data-dir>/ssh_host_ed25519` 是 SSH 服务器的 host key。
**不要随意删除**——所有用户的 known_hosts 都信任这个 key,删了之后用户每次推送都会被警告。
真要换 key:
```bash
sudo systemctl stop forged
mv /var/lib/forged/ssh_host_ed25519 /var/lib/forged/ssh_host_ed25519.bak
sudo systemctl start forged   # 自动生成新 key
# 通知所有用户重新接受 host key
```

## 观察哪些仓库占磁盘

`/admin/system → Top repositories by disk size` 显示 25 个最大仓库,缓存 30s。
也可以 SSH 上去:
```bash
du -sh /var/lib/forged/repos/*/*.git | sort -h | tail -20
```

## 性能调优

SQLite 默认配置已经是 WAL + NORMAL + 64MiB 缓存 + 256MiB mmap,
对小团队(<200 人)足够。如果遇到瓶颈:
1. 看 `/metrics` 里 `forged_http_duration_ms_bucket` 分布
2. 看 `forged_ci_queue_depth` 是不是经常顶满 → 加 worker (`FORGED_CI_WORKERS=4`)
3. 看 goroutine 数(`forged_go_goroutines`)是不是涨着不下来 → 可能有 leak,联系开发

## 开放/关闭自助注册 (`allow_registration`)

新 forged 实例**默认关闭**自助注册:登录页只显示「登录」,不显示「注册」按钮。
这是对内部 / 公司用户场景的默认安全姿势 —— admin 主动创建账号,避免外部人意外拿到入口。

打开自助注册的两种方式:

**1. 通过管理面板 (推荐)**

`/admin/system → Site settings → Allow user self-registration` 勾上,Save。
即时生效,登录页立刻出现「注册」入口。

**2. 通过 API (适合脚本化部署)**

```bash
curl -X PATCH http://forged.example.com/api/admin/site-settings \
  -H "Cookie: forged_session=..." \
  -H "X-CSRF-Token: ..." \
  -H "Content-Type: application/json" \
  -d '{"allow_registration": true}'
```

关闭时把 `true` 改成 `false` 即可。已经注册的用户不受影响,只是新人无法自助加入。

**当 SMTP 没配时的注意事项:** 自助注册会要求 email 验证,但 SMTP 没配的话验证邮件发不出去,
注册的用户会卡在「待验证」。建议:
- 不配 SMTP → 保持 `allow_registration=false`,admin 用 `forged user add` 手工建账号。
- 配了 SMTP → 自助注册才有意义,可以开。

**SaaS 场景 (未来):** 如果未来对外开放 SaaS,除了 `allow_registration=true`,还需要:
- 配 SMTP (邮箱验证 + 密码找回)
- 开 rate limit (`FORGED_DISABLE_RATE_LIMIT` 千万别设 — 那是测试模式开关)
- 考虑加 CAPTCHA 反爬,后台支持已经接入了 hCaptcha 配置项 (`/admin/system → Captcha`)

## 恢复管理员

```bash
# 1. 确认数据库里 admin 还在
sqlite3 /var/lib/forged/forged.db "SELECT username, is_admin FROM users WHERE is_admin = 1"

# 2. 没有 admin?把第一个用户提成 admin
sqlite3 /var/lib/forged/forged.db "UPDATE users SET is_admin = 1 WHERE id = 1"

# 3. 重启 forged 让新会话生效
sudo systemctl restart forged
```
