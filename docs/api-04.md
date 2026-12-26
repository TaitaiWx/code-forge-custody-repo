# forged API 与 MCP

打开实例的「API」入口进入 Swagger UI（`/api/docs`），机读规范位于 `/api/openapi.json`。可用接口随运行模式和功能配置变化。[OpenAPI 源文件](../resources/api/openapi.json) · [部署](deploy-01.md) · [运维](operate-02.md) · [用户指南](user-guide-03.md)

## 认证

- **个人访问令牌（PAT）**。在「设置 → 密钥」创建，令牌以 `forged_pat_` 开头，只展示一次。脚本、CLI 和 MCP 发送 `Authorization: Bearer <PAT>`，免 CSRF 校验。默认 `repo`，管理 SSH 公钥另选 `account:ssh`，站点管理员调用管理 API 另选 `admin`。令牌和账号凭据管理要求登录会话。
- **浏览器会话**。用 `POST /api/auth/login` 登录。写请求携带会话 Cookie 及 `X-CSRF-Token`，值取自 `forged_csrf` Cookie。登录要求 TOTP 时，调用 `POST /api/auth/login/totp`。
- **Git HTTPS**。使用 HTTP Basic，填写账号名，PAT 作密码。仅需检出时，用登录会话和 CSRF 向 `POST /api/user/tokens` 发送 `{"name":"checkout","scopes":["git:read:42"],"expires_in_days":90}`。将 42 换成仓库数字 ID。此权限独占，只允许读取该仓库的 Git、LFS 和源码归档。有效期可选 1–365 天，网页默认 90 天，API 省略时不过期。`token.expires_at` 为 Unix 秒或空值，`plain` 仅返回一次。
- **包仓库**。向 `POST /api/registry/tokens` 发送 `{"name":"ci-pull","scope":"repository:acme/myimage:pull"}` 创建单镜像只读令牌。推送用 `repository:acme/myimage:pull,push`。跨包只读用 `read:packages`。令牌以 `fpr_` 开头。[包发布配置](user-guide-03.md#包仓库)
- **Runner**。注册令牌用于领取作业，作业令牌 `FORGED_JOB_TOKEN` 用于该作业的制品、缓存与扫描报告接口。用相应令牌作为 Bearer 凭证。

将 `FORGED` 设为实例地址，`TOKEN` 设为 PAT。先确认令牌对应的账号。

```bash
curl -fsS -H "Authorization: Bearer $TOKEN" "$FORGED/api/auth/me"
```

## 仓库与 PR

`GET /api/repos` 列出当前账号可访问的仓库。创建仓库时，`owner` 可指定有权创建仓库的组织或子组命名空间，省略时使用个人命名空间。

```bash
curl -fsS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"api-server","is_private":true}' "$FORGED/api/repos"
```

- 用 `GET /api/repos/{owner}/{name}/clone-urls` 获取克隆地址。仓库 URL 中的子组命名空间作为单个路径段编码，例如 `/api/repos/acme%2Fplatform/api-server`。
- 向 `POST /api/repos/{owner}/{name}/prs` 发送 `title`、`source_branch`、`target_branch` 和可选的 `description`。跨 fork PR 在目标仓库的 `/cross-fork-prs` 路径提交，另需指定 `source_owner` 和 `source_name`。
- 受审批规则约束时，从 PR diff 读取 `head_sha`，评审时提交到 `POST /api/repos/{owner}/{name}/pulls/{number}/reviews/submit`。源提交已变化时重新读取差异再评审。
- 用 `GET /api/search?q=keyword` 搜索可读仓库的默认分支。匿名只能搜索公开仓库。

以下各节用 `{repo}` 代指 `/api/repos/{owner}/{name}`。

## 制品和部署

- `GET {repo}/artifacts` 接受 `branch`、`tag`、`commit`、`platform`、`arch`、`successful` 和 `before`。ID 倒序，最多 51 条，第 51 条表示有下一页，下一页传第 50 条的 ID。用 `GET /api/ci/artifacts/download/{id}` 下载原包或 `signature_id` 指向的签名。写入者用 `POST {repo}/artifacts/{id}/verify` 核验成功构建。只有签名校验通过才写入 `verified_at`。
- `POST {repo}/releases` 可以同时传 `tag` 和 `artifact_ids`。`PATCH {repo}/releases/{tag}` 保存完整发布说明时，可传 `artifact_ids` 追加同一提交的制品，已关联的制品保留。返回的 `builds` 与手动上传的 `assets` 分列。管理员用 `GET` 和 `PUT {repo}/release-rule` 查看或替换自动发布的制品名数组，空数组关闭。
- 管理员向 `POST {repo}/environments/{env}/deployments` 提交 `artifact_id`、完整 `commit_sha` 和该环境的 `expected_latest_id`（首次为 0）。回滚时另传原成功部署 ID `rollback_of`。环境忙或历史已变化时重新读取记录再确认。
- 执行器订阅 `deployment.created` 和 `deployment.in_progress`，校验 Webhook 并按部署 ID 去重，仅处理含 `artifact_id` 且状态为 `in_progress` 的记录。下载后核对 `artifact_sha256`，安装并检查运行版本。用仓库管理员身份向 `PATCH {repo}/deployments/{id}` 报告 `state`，成功时必须携带实际 `artifact_sha256`，失败时传 `failed`，可附 `log_url`。执行器也可轮询部署记录。

## CI 与 Runner

- `GET {repo}/jobs/{job_id}/logs?q=error&from=0` 忽略大小写，在去除 ANSI 控制码的日志中按字面搜索 1–512 字节。每页最多返回 64 行，扫描预算 8 MiB。即使 `lines` 为空，也要用 `next` 作为下一页的 `from`，直到 `next` 为空。仅加 `?format=text` 可流式下载纯文本。
- `GET {repo}/pipelines` 查看流水线，`GET {repo}/jobs/{job_id}/logs` 读取作业日志。向 `POST {repo}/pipelines/dispatch` 传 `{"branch":"main"}`，触发允许手动运行的工作流。
- `PUT {repo}/secrets` 保存仓库 CI 密钥，请求包含 `name` 和 `value`，需要仓库管理权限。[CI 密钥规则](user-guide-03.md#ci-密钥)
- `POST /api/runners` 注册 Runner，提交 `name`、`scope` 和可选的 `labels`。仓库级用 `repo` 加 `repo_id`，组织级用 `org` 加 `org_id`，站点管理员可用 `instance` 注册实例级。用 `GET /api/runners?repo_id={id}` 或 `?org_id={id}` 查询，用 `DELETE /api/runners/{id}` 撤销。[启动独立 Runner](user-guide-03.md#启动独立-runner)
- `PUT {repo}/merge-queue` 设置目标分支的验证工作流，提交 `branch` 和 `workflow`，可指定 `dependency_scan_job` 和 `sast_scan_job`。向 `PUT {repo}/pulls/{number}/merge-queue` 提交入队，成功返回 HTTP 202，用 `DELETE` 退出队列。
- 自定义缓存客户端用作业令牌调用 `POST /api/ci/workflow-cache/lookup`，传 `key`、`version` 和可选的 `restore_keys`。运行中可从 `GET /api/ci/workflow-cache/{id}` 下载，作业成功且令牌有效时用 `PUT /api/ci/workflow-cache?key=…&version=…` 上传，单份压缩缓存上限 512 MiB。

## 扫描报告

运行中的 CI 作业向 `$FORGED_API_BASE` 下的上传接口提交 JSON，使用 `Authorization: Bearer $FORGED_JOB_TOKEN`。每份报告上限 8 MiB。重复上传同一份内容可重试，替换报告返回 HTTP 409，格式无效返回 HTTP 422。

### Forge 扫描作业

`.forge/workflows/security.yaml` 由 Forge Runner 在源码变更时执行。使用 `deploy/security.Dockerfile` 的 `sast` 构建目标，构建目录须提供下载自 `https://semgrep.dev/c/p/default` 的 `rules.yaml`。核对规则变更后同步更新摘要和镜像标签。报告由当前作业令牌上传，流水线详情展示发现。报告缺失或不完整会导致作业失败。独立工作流只报告发现，要求强制拦截时须将扫描作业纳入合并队列使用的工作流并配置对应门槛。

### 依赖漏洞报告

构建 `dependency` 目标时，在同一构建目录加入 OSV-Scanner v2.7.1 的 `osv-scanner_linux_amd64`、[官方离线库](https://google.github.io/osv-scanner/usage/offline-mode/)的 `osv-scalibr/crates.io/all.zip` 和 `osv-scalibr/npm/all.zip`。按工作流中的镜像名发布到 Runner。离线作业使用镜像内的数据库快照，更新漏洞库需重新构建镜像。扫描必须覆盖两份锁文件。所有发现都保留在报告中，只有明确标记为停止维护的提示不使独立作业失败。合并队列启用零发现门槛后仍会计算这些提示。

向 `PUT /api/ci/dependency-report` 上传 OSV-Scanner JSON，保留非空依赖清单，可使用扫描器的 `--all-packages` 参数。流水线读取者用 `GET {repo}/pipelines/{id}/dependency-reports` 查看摘要，在末尾加 `/{job_id}` 查看匹配。实例启用 OSV 复扫时，原始扫描和最新复扫结果分别展示。

### 静态扫描报告

向 `PUT /api/ci/sast-report` 上传 Semgrep JSON 或 SARIF 2.1.0。完整的 Semgrep 报告须有非空的仓库相对 `paths.scanned`、`results` 数组和空的 `errors` 数组。SARIF 每项运行须有仓库相对的分析目标、内嵌结果和成功执行的记录。

仓库写入者用 `GET {repo}/pipelines/{id}/sast-reports` 查看摘要，在末尾加 `/{job_id}` 查看脱敏发现。合并门槛按完整发现数判断。

### 历史密钥扫描

仓库管理员可调用 `PUT {repo}/secret-protection` 设置 `mode`，取值为 `disabled`、`monitor` 或 `block`。用 `POST {repo}/secret-protection/scan?background=1` 排队，用同一路径的 `GET` 查看进度和脱敏发现。响应给出 `next_after` 时，下一页传本次的 `generation` 和 `after`。跳过超大对象或使用浅克隆会使结果标记为不完整。

## 组织与配额

- `GET /api/my/orgs` 列出所在组织。组织管理员可向 `POST /api/orgs/{name}/members` 提交 `username` 和 `role`，角色为 `member`、`admin` 或 `owner`。从该路径末尾附用户名并发送 `DELETE` 可移除成员。
- `GET /api/groups/by-path?path=acme%2Fplatform` 查询完整组路径。用 `GET /api/groups/subgroups?parent_path=acme` 查看直接子组。
- 顶层组织管理员用 `GET /api/orgs/{name}/ci-capacity` 和 `GET /api/orgs/{name}/storage` 查看 CI 容量和共享存储。站点管理员可用同路径的 `PUT` 修改限额。存储用量含回收站数据，`quota_bytes: 0` 表示不限。
- `GET /api/orgs/{name}/usage` 返回按 UTC 日期计量的存储和 CI 用量，支持 `from`、`until` 和 `format=csv`。月度用量见 `GET /api/orgs/{name}/usage/monthly/{month}`，月份格式为 `YYYY-MM`。

## Webhook

仓库管理员可在「设置 → Webhooks」或通过 `POST {repo}/webhooks` 创建订阅。常用事件为 `push`、`pr.opened`、`pr.merged`、`issue.opened` 和 `ci.manual_triggered`。订阅 `pr` 匹配 `pr.*`，订阅 `*` 匹配全部。默认格式 `raw` 为 Forge JSON，也支持 Slack、钉钉、飞书格式。

配置密钥后，用原始请求体计算 HMAC-SHA256，核对 `X-Forged-Signature` 的 `sha256=<hex>` 值。用 `X-Forged-Delivery` 识别投递，用 `GET {repo}/webhooks/{id}/deliveries` 查看投递状态。[运维](operate-02.md)

## 审计日志

站点管理员用 `GET /api/admin/audit` 查询。支持按 `action`、`target_type`、`target_id`、`since` 和 `until` 筛选，以 `limit`（最大 500）和 `cursor` 翻页。加 `format=csv` 导出当前页。

审计可投递到文件、syslog 或 HTTPS webhook。已配置签名的审计 webhook 用 `X-Forged-Audit-Signature` 传输原始负载的 HMAC-SHA256，格式为 `sha256=<hex>`。

## 限速与错误

REST 默认匿名按 IP 限速，每秒 30 次，突发 60 次。登录按账号计算，额度为匿名的四倍，站点管理员免限速。用 `FORGED_RATE_LIMIT_RPS` 和 `FORGED_RATE_LIMIT_BURST` 配置，收到 HTTP 429 时按 `Retry-After` 重试。

应用 REST 错误通常含 `error` 字段。HTTP 401 表示需认证，403 表示权限或策略限制，404 表示资源不可见或不存在，409 表示状态冲突，422 表示内容校验失败，507 表示存储配额不足，503 表示服务或功能暂不可用。

## MCP

用独立 PAT 调用 `POST /api/mcp/v1`。每次发送一个 JSON-RPC 2.0 消息。Streamable HTTP 支持 `2025-06-18` 和 `2025-03-26`，兼容 `2024-11-05` JSON POST。请求返回 JSON，通知返回 HTTP 202。请求有 `Origin` 时须与 `FORGED_PUBLIC_URL` 的来源一致。

在 IDE 的 MCP 配置中加入服务器，并替换实例地址和令牌。只支持 stdio 的客户端可用 HTTP 转接器。

```json
{
  "mcpServers": {
    "forged": {
      "type": "http",
      "url": "https://forge.example.com/api/mcp/v1",
      "headers": { "Authorization": "Bearer <PAT>" }
    }
  }
}
```

`tools/list` 返回工具与参数。

```bash
curl -fsS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' "$FORGED/api/mcp/v1"
```

- 读取与搜索使用 `list_repos`、`list_files`、`read_file`、`search_code`、`list_prs` 和 `list_issues`。`read_file` 最多读取开头 64 KiB。
- 创建与评论使用 `create_issue`、`comment_issue`、`open_pr` 和 `comment_pr`。工具调用沿用 PAT 所属账号的仓库权限。写操作沿用 REST 的审计和通知。
