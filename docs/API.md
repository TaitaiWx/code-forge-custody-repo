# forged API 与 MCP

完整机读规范:`/api/openapi.json`;HTML 浏览器:`/api/docs`。本文是常用自动化场景速查,
以及给 IDE / AI agent 用的 MCP 接入说明。

---

## 1. 认证

| 方式 | 用途 | 用法 |
|---|---|---|
| PAT(`forged_pat_...`) | 脚本、CI、CLI、MCP | 「设置 → 密钥」(`/settings/keys`)创建,仅显示一次;`Authorization: Bearer <token>`,免 CSRF |
| Session cookie | 浏览器 | `POST /api/auth/login`;写操作需带 `X-CSRF-Token`(值取自 `forged_csrf` cookie) |
| Registry token(`fpr_...`) | `docker login` / npm / Maven / PyPI | 「包 → 注册令牌」创建,见 USER_GUIDE.md 第 7 节 |
| git 凭证 | Smart-HTTP clone/push、源码 tarball | HTTP Basic,用户名 + PAT 作密码 |

```bash
export FORGED=https://forge.example.com
export TOKEN=forged_pat_xxx
curl -H "Authorization: Bearer $TOKEN" $FORGED/api/auth/me
```

命令行也可以用 `forge` CLI(`make forge` 构建):`forge auth login`、`forge repo create|list|clone`、
`forge pr list|view|create|merge`、`forge ci status|jobs`、`forge import-org`。

---

## 2. 常用操作

以下均省略 `-H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json"`。

| 操作 | 请求 |
|---|---|
| 创建仓库 | `POST /api/repos` `{"name":"api-server","description":"...","is_private":true,"owner":"可选 org"}` |
| 列出仓库 | `GET /api/repos` |
| 开 PR | `POST /api/repos/{o}/{n}/prs` `{"title":"...","description":"...","source_branch":"feature/x","target_branch":"main"}`(也接受 GitHub 风格 `head`/`base`/`body`) |
| 跨 fork PR | `POST /api/repos/{o}/{n}/cross-fork-prs` `{"title":"...","source_owner":"bob","source_name":"api-server","source_branch":"fix","target_branch":"main"}` |
| 设置 CI secret | `PUT /api/repos/{o}/{n}/secrets` `{"name":"DEPLOY_KEY","value":"..."}`(需仓库管理权限) |
| 手动触发流水线 | `POST /api/repos/{o}/{n}/pipelines/dispatch` `{"branch":"main"}`(省略则默认分支) |
| 流水线列表 | `GET /api/repos/{o}/{n}/pipelines` |
| 设置 topics | `PUT /api/repos/{o}/{n}/topics` `{"topics":["go","cli"]}` |
| 仓库洞察 | `GET /api/repos/{o}/{n}/insights` |
| Star / 取消 | `POST` / `DELETE /api/repos/{o}/{n}/star` |
| clone 地址 | `GET /api/repos/{o}/{n}/clone-urls`(已考虑 `FORGED_PUBLIC_URL` / 反向代理) |
| 导入任意 git 仓库 | `POST /api/import` `{"url":"https://github.com/upstream/project","name":"可选","token":"可选"}`;进度 `GET /api/imports` |
| 批量导入 GitHub 组织 | `POST /api/import-from-github`,见 DEPLOY.md 第 7 节 |
| 源码包 | `GET /{o}/{n}/tar.gz/{ref}`、`/zipball/{ref}`、`/archive/{ref}.tar.gz` |

示例:

```bash
curl -X POST -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"name":"api-server","is_private":true}' $FORGED/api/repos

git remote add origin "https://alice:$TOKEN@forge.example.com/alice/api-server.git"
git push origin main
```

### AI 接口(需配置 `FORGED_AI_API_KEY`,否则返回 503)

`POST /api/repos/{o}/{n}/prs/{num}/ai-review`(PR 审查)、`.../prs/{num}/ai-nudge`(卡住 PR 的催办草稿)、
`POST /api/repos/{o}/{n}/ai/risk-files`(风险文件分析)、`POST /api/repos/{o}/{n}/pipelines/{id}/ai-diagnose`
(流水线失败诊断,另有 `/stream` SSE 版本)、`POST /api/ai/explain`、`POST /api/ai/commit-msg`、
`POST /api/repos/{o}/{n}/ai/commit-msg-from-diff`、`POST /api/repos/{o}/{n}/ai/ask`。状态:`GET /api/ai/status`。

---

## 3. Webhook

在仓库「设置 → Webhooks」添加。负载格式:`raw`(默认,forged JSON)、`slack`、`dingtalk`、`feishu`/`lark`。
配置了 secret 时带 `X-Forged-Signature: sha256=<hex>`(对原始负载做 HMAC-SHA256)。
订阅 `pr` 会匹配所有 `pr.*` 事件,`*` 匹配全部。

当前实际发出的事件:

- `push`
- `pr.opened` / `pr.merged` / `pr.closed` / `pr.review.submitted` / `pr.review.dismissed` / `pr.ai_review`
- `pr.auto_merge.enabled` / `pr.auto_merge.disabled` / `pr.auto_merge.dismissed` / `pr.auto_merged`
- `issue.opened` / `issue.closed`
- `deployment.created` / `deployment.<state>`
- `ci.manual_triggered`

失败重试策略见 OPERATE.md 第 5 节。

---

## 4. 审计日志推送

管理员在审计 sink 中配置 `file:`、`udp://syslog:514` 或 `https://...` webhook。webhook 带
`X-Forged-Audit-Signature: sha256=<hex>`。每条事件:

```json
{
  "id": 42, "ts": "2026-04-30T10:11:12Z",
  "actor_id": 1, "actor_name": "admin",
  "action": "repo.delete.soft",
  "target_type": "repo", "target_id": 7, "target_name": "alice/old-thing",
  "ip": "10.0.0.5", "user_agent": "curl/8.7.1",
  "detail": "{...}"
}
```

---

## 5. 限速与错误

- 只对 `/api/*` 限速:匿名按 IP `FORGED_RATE_LIMIT_RPS`/`_BURST`(默认 30/60),登录用户为其 4 倍,管理员不限。
  Smart-HTTP git、源码包等非 `/api` 路径不限速。
- 错误统一为 `{"error": "..."}`。常见:`400` 请求体错误;`401` 未登录;`403` 无权限 / CSRF 不匹配 /
  配额 / 分支保护 / 强制 2FA;`404` 不存在**或在回收站**;`409` 冲突(重名、版本已发布、OIDC 邮箱冲突);
  `429` 限速;`503` 依赖不可用(`/readyz` 失败、AI 未配置)。

---

## 6. 脚本示例:镜像全部仓库

```bash
for repo in $(curl -sH "Authorization: Bearer $TOKEN" "$FORGED/api/repos" | jq -r '.[].name'); do
  if [ -d "/backup/$repo.git" ]; then git -C "/backup/$repo.git" fetch --all
  else git clone --mirror "https://alice:$TOKEN@forge.example.com/alice/$repo.git" "/backup/$repo.git"; fi
done
```

---

## 7. MCP(给 IDE / AI agent 用)

forged 内置 JSON-RPC 2.0 [MCP](https://modelcontextprotocol.io) server:`POST /api/mcp/v1`
(Streamable HTTP 形式,单次请求单次 JSON 响应;notification 返回 202)。Claude Code、Cursor、Cline、
Continue、Zed 等支持 HTTP transport 的客户端可直接接入,让 agent 读私有代码、提 issue、开 PR。

### 配置

1. 「设置 → 密钥」新建一个**专用** PAT(如 `mcp-cursor`),便于审计和吊销。
2. 客户端配置(以 `.mcp.json` / Cursor 为例):

```json
{
  "mcpServers": {
    "forged": {
      "type": "http",
      "url": "https://forge.example.com/api/mcp/v1",
      "headers": { "Authorization": "Bearer forged_pat_xxxxxxxx" }
    }
  }
}
```

只支持 stdio 的客户端需要一个 HTTP→stdio 桥(如 `mcp-remote`)转发到上面的 URL 并带上 header。

### 工具

| 工具 | 参数 | 写操作 |
|---|---|---|
| `list_repos` | — | 否 |
| `list_files` | `owner, name, ref?, path?` | 否 |
| `read_file` | `owner, name, path, ref?` | 否 |
| `search_code` | `query`(默认分支全文索引) | 否 |
| `list_prs` | `owner, name, state?`(open/closed/merged/all) | 否 |
| `list_issues` | `owner, name, state?`(open/closed/all) | 否 |
| `create_issue` | `owner, name, title, description?` | 是 |
| `comment_issue` | `owner, name, number, body` | 是 |
| `open_pr` | `owner, name, title, source_branch, target_branch, description?` | 是 |
| `comment_pr` | `owner, name, number, body` | 是 |

token 的权限等同其所属用户;写操作需要对目标仓库有写权限。回收站中的仓库不可见。

### 直接调用

```bash
curl -X POST $FORGED/api/mcp/v1 -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'

curl -X POST $FORGED/api/mcp/v1 -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call",
       "params":{"name":"search_code","arguments":{"query":"handleLogin"}}}'
```

### 注意

- `/api/mcp/v1` 免 CSRF 但必须带 Bearer token —— token 泄漏等同账号泄漏,立即在「设置 → 密钥」吊销。
- 只想让 agent 只读时,用一个只有读权限的普通用户的 token。
- 写操作会出现在动态和审计日志中,actor 为 token 持有者。
- 客户端看不到工具:检查 URL 是否带 `/api/mcp/v1` 后缀、PAT 是否过期、端口是否被防火墙拦截。
- agent 在外网、forged 在内网:通过反向代理 + IP 白名单,或 tailscale / cloudflared 只暴露该路径。
