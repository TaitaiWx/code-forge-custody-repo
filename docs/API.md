# forged API 与 MCP

`/api/openapi.json` 提供机读规范，`/api/docs` 提供交互式 Swagger UI。安装包内含文档页面所用资源。接口可用性取决于运行模式和启用的功能。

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

### 通行密钥

浏览器可通过 `GET /api/auth/passkeys` 查询功能是否可用。登录向 `POST /api/auth/passkeys/login/begin` 获取 `challenge_id` 和 WebAuthn `public_key` 选项，再向 `POST /api/auth/passkeys/login/finish` 提交 `challenge_id` 及设备生成的 `credential`。如响应要求 TOTP，继续使用 `POST /api/auth/login/totp` 完成登录。

已登录的浏览器可用 `GET /api/account/passkeys` 查看凭据，用 `POST /api/account/passkeys/register/begin` 和 `POST /api/account/passkeys/register/finish` 注册新凭据。注册开始提交 `name` 和当前 `password`，启用 TOTP 的用户还需提交 `totp_code`。撤销通过 `DELETE /api/account/passkeys/{id}` 并重新提供当前密码和适用的验证码。操作沿用浏览器 Cookie 与 CSRF 校验。

站点管理员可用 `DELETE /api/admin/users/{username}/passkeys` 撤销指定账号的全部通行密钥及浏览器会话。

### 外部身份绑定

当前账号通过 `GET /api/account/identities` 查看可选提供方和已有身份。用 `POST /api/account/identities/{kind}/{name}/begin` 发起验证，并按返回的 `authorization_url` 在浏览器打开提供方。验证成功后回到 Forge 账户页，浏览器可用 `POST /api/account/identities/preview` 查询待确认身份，再向 `POST /api/account/identities/confirm` 提交相同的 `token` 完成绑定。确认需要发起绑定时的同一浏览器会话。

`DELETE /api/account/identities/{id}` 解绑对应身份并撤销该用户浏览器会话。最近未重新登录的用户需要提供 `password` 和适用的 `totp_code`，解绑最后一个可用外部身份也需要确认本地登录方式。使用浏览器 Cookie 与 CSRF 校验。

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
| 仓库语言统计 | `GET /api/repos/{o}/{n}/languages`，按默认分支中的文件字节数统计 |
| 提交详情 | `GET /api/repos/{o}/{n}/commits/{hash}`，包含提交、父提交和相对于第一父提交的文件差异 |
| 文件历史 | `GET /api/repos/{o}/{n}/history/{ref}/{path}`，最多返回 100 条提交 |
| 逐行追溯 | `GET /api/repos/{o}/{n}/blame/{ref}/{path}`，返回行号、提交、作者、时间和原文 |
| 提交验签 | `GET /api/repos/{o}/{n}/commits/{hash}/verify`，使用完整提交哈希 |
| Star / 取消 | `POST` / `DELETE /api/repos/{o}/{n}/star` |
| clone 地址 | `GET /api/repos/{o}/{n}/clone-urls`(已考虑 `FORGED_PUBLIC_URL` / 反向代理) |
| 空仓库状态 | `GET /api/repos/{o}/{n}/empty-state`，返回 `empty`、`default_branch` 和克隆地址 |
| 创建首个提交 | `POST /api/repos/{o}/{n}/init`，需要仓库写权限。可传 `filename`、`content`、`message`、`branch`。成功返回 HTTP 201 和 `sha`、`branch`、`file`，已有分支时返回 HTTP 409 |
| 导入任意 git 仓库 | `POST /api/import` `{"url":"https://github.com/upstream/project","name":"可选","token":"可选"}`;进度 `GET /api/imports` |
| 批量导入 GitHub 组织 | `POST /api/import-from-github`,见 DEPLOY.md 第 7 节 |
| 源码包 | `GET /{o}/{n}/tar.gz/{ref}`、`/zipball/{ref}`、`/archive/{ref}.tar.gz` |
| 搜索代码 | `GET /api/search?q=keyword`，搜索有权读取的仓库默认分支 |
| 发现公开仓库 | `GET /api/discover?sort=stars&limit=30`，也可用 `sort=recent` 按更新时间排序 |

代码搜索使用 SQLite FTS5 或 PostgreSQL 全文索引。结果包含 `repo_id`、`owner`、`repo`、`ref`、`path` 和 `snippet`，每次最多返回 50 条。匿名请求只搜索公开仓库。关键词最长 512 字节，空关键词返回空数组。

`GET /api/search/entities?q=keyword` 最多返回 20 条仓库及账号结果。仓库匹配命名空间、名称和说明，账号匹配用户名。Rust 的全站搜索使用当前仓库权限，索引随仓库和账号变更更新。

`GET /api/users/{username}` 返回账号资料、可见的仓库和收藏，以及最近的可见仓库活动。`GET /api/users/search?q=keyword` 登录后提供协作者和评审者补全。Rust 的这两个接口只向账号本人和站点管理员提供邮箱。账号补全也按相同权限决定邮箱是否参与匹配。

### 常用回复

登录后用 `GET /api/account/saved-replies` 查看本账号的回复。`POST /api/account/saved-replies` 提交 `title` 和 `body`，返回新回复的 `id`。用 `DELETE /api/account/saved-replies/{id}` 删除本账号的回复。

### 表情回应

在 Issue、PR 或评论的 `/reactions` 路径用 `GET` 读取汇总，用 `POST` 提交 `{"emoji":"..."}` 添加，用 `DELETE ?emoji=...` 删除本账号的回应。响应按表情返回 `emoji`、`count` 和 `mine`。评论路径为 `/api/comments/{kind}/{id}/reactions`，其中 `kind` 为 `pr`、`issue` 或 `review`。

### OpenPGP 公钥

用 `GET /api/account/gpg-keys` 查看本账号的公钥，向同一路径提交 `{"public_key":"ASCII-armored OpenPGP 公钥"}` 添加密钥，用 `DELETE /api/account/gpg-keys/{id}` 删除。Rust 通过已登记的公钥验证提交签名。验签响应包含 `signed`、`verified`、`signer` 和 `method`。验签成功时，`signer` 返回证书指纹，表示签名与证书匹配。

### 站点账号管理

站点管理员可用 `GET /api/admin/users`、`GET /api/admin/repos` 和 `GET /api/admin/activity` 分页查看用户、仓库和活动。列表接受 `limit` 和 `offset`，返回 `items`、`total`、`limit` 和 `offset`。

`POST /api/admin/users` 接受 `username`、`email`、可选的 `password` 和 `admin`。省略密码时，响应会提供一次 `generated_password`。向 `/api/admin/users/{username}/reset-password` 发送 `POST` 会签发临时密码并撤销该账号的浏览器会话及待处理的密码重置请求。

用 `POST /api/admin/users/{username}/admin` 提交 `admin` 来变更站点管理员权限，或用 `POST /api/admin/users/{username}/disable-totp` 重置 TOTP 和恢复码。`DELETE /api/admin/users/{username}` 关闭账号并撤销凭据，组织仓库保持在原组织下。Rust 会阻止降权或关闭最后一名有效的站点管理员。

### 站点阈值告警

站点管理员用 `GET /api/admin/alerts` 查看规则，向同一路径提交 `name`、`metric`、`op`、`threshold` 和 `webhook_url` 按名称保存。比较运算为 `>` 或 `<`，`transformer` 默认为 `raw`，也支持 `slack`。新规则默认启用，可以提交 `"enabled":false` 停用。

`POST /api/admin/alerts/{id}/test` 发送一条试投递并返回接收状态。`DELETE /api/admin/alerts/{id}` 删除规则及其待处理通知。Rust 保留已有规则和状态，指标及投递配置见 [运维文档](OPERATE.md#站点阈值告警)。

### 标签与标签保护

仓库管理员可通过 `GET /api/repos/{o}/{n}/tag-protections` 查看规则。向同一地址发送 `POST` 可创建或更新规则。请求体如 `{"pattern":"release/*","allowed_to_create":"administrators"}`。权限也可设为 `writers` 或 `nobody`，多个匹配规则取最严格的一条。`DELETE /api/repos/{o}/{n}/tag-protections/{id}` 移除规则。

`GET /api/repos/{o}/{n}/tags` 返回标签的 `object_id`、目标提交及保护状态。向同一地址发送 `POST` 可创建轻量标签，请求体如 `{"name":"release/v1","target":"refs/heads/main"}`。省略 `target` 时使用默认分支。删除使用 `DELETE /api/repos/{o}/{n}/tags?name=release%2Fv1&object_id=<object_id>`，需要仓库管理权限及对应标签的创建权限。如果标签指向在请求发出前发生变化，返回 HTTP 409。

示例:

```bash
curl -X POST -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"name":"api-server","is_private":true}' $FORGED/api/repos

git remote add origin "https://alice:$TOKEN@forge.example.com/alice/api-server.git"
git push origin main
```

### 仓库推送镜像

仓库管理员可用 `GET /api/repos/{owner}/{name}/push-mirrors` 查看镜像。响应的 `available` 表示站点已配置允许的目标来源。向同一路径发送 `POST` 新建镜像，请求体包含 `url`，可选 `username`、`token`、`enabled`、`prune_deleted` 和 `overwrite_diverged`。默认启用同步，默认保留远端分叉及源仓库已删除的引用，每个仓库最多配置 10 个目标。

向 `/push-mirrors/{id}` 发送 `PATCH` 修改选项。目标 URL 在创建时确定。省略 `token` 则继续使用已保存的凭据，传空字符串移除凭据。响应以 `has_credential` 标示是否已配置凭据，可查看状态、最近成功时间和错误原因。向 `/push-mirrors/{id}/sync` 发送 `POST` 可请求立即同步，返回 HTTP 202。向 `/push-mirrors/{id}` 发送 `DELETE` 可移除配置。

### 代码所有者审批

仓库管理员可用 `GET /api/repos/{owner}/{name}/protections` 读取分支保护。向同一路径发送 `POST` 可创建或更新规则，`require_codeowner_review` 控制是否要求代码所有者审批。多个分支模式命中时，任一规则开启即生效。

对启用此规则的目标分支，向 `POST /api/repos/{owner}/{name}/pulls/{number}/reviews/submit` 提交审批结论时，须附 PR diff 返回的 `head_sha`。旧的 `/prs/{number}/review-action` 同样接受该字段。提交变化时返回 HTTP 409，合并时缺少必要审批返回 HTTP 403。

### 密钥推送保护

仓库管理员可用 `GET /api/repos/{owner}/{name}/secret-protection` 查看配置和最近 30 条扫描记录。用 `PUT` 设置 `{"mode":"disabled"}`、`{"mode":"monitor"}` 或 `{"mode":"block"}`。两者返回仓库的 `mode`、组织继承的 `inherited_minimum` 和当前生效的 `effective_mode`。子组命名空间在仓库路径中按单个 URL 段编码，例如 `/api/repos/acme%2Fplatform/example/secret-protection`。

`GET /api/groups/secret-protection?path=acme%2Fplatform` 返回该组织或子组的三个模式及调用者的 `editable` 权限。组织成员可以读取，组织所有者、组织管理员和实例管理员可用同一路径的 `PUT` 设置本组最低级别。各级组和仓库配置取最严格值，仓库转移后按目标命名空间计算。

`POST /api/repos/{owner}/{name}/secret-protection/scan` 触发历史扫描，返回 `complete` 和脱敏的 `findings`。每项发现包含 `rule`、`kind`、`line`，Git 对象扫描还包含 `object`。当 `complete` 为 false 时，结果覆盖已扫描的对象。阻止模式下，网页写入发现密钥返回 HTTP 422，扫描不可用返回 HTTP 503。

历史较长的仓库使用 `POST /api/repos/{owner}/{name}/secret-protection/scan?background=1` 排队，正常返回 HTTP 202。对同一个进行中的扫描重复请求会返回同一代任务。管理员可在相同路径用 `GET` 查看最新一代的进度，包括 `status`、`checked_objects`、`total_objects`、`skipped_objects`、`finding_count` 和脱敏的 `findings`。从未排队时返回 `null`。

扫描结束后，响应会在还有发现时提供 `next_after`。下一页传 `?generation=<本次响应的 generation>&after=<next_after>`，每页最多 50 项。开始新一代后，旧分页游标返回 HTTP 409。浅克隆或跳过超大对象时，状态为 `partial`，`complete` 为 false。扫描进度和脱敏发现随数据库持久化。Rust 和 Go 共用命名空间布局的 Git 卷时，可以使用同一队列及扫描快照。

### 依赖漏洞报告

运行中的 CI 作业使用 `Authorization: Bearer $FORGED_JOB_TOKEN` 上传 OSV-Scanner JSON 到 `PUT /api/ci/dependency-report`。请求体上限为 8 MiB。报告必须包含至少一项已扫描依赖，运行 OSV-Scanner 时可加 `--all-packages`。Forge 从作业凭证绑定流水线和提交，同一作业可重复提交同一份报告，尝试更换返回 HTTP 409。

流水线读取者可用 `GET /api/repos/{owner}/{name}/pipelines/{id}/dependency-reports` 查看报告摘要，再用 `/{job_id}` 查看指定作业的前 500 条匹配。合并判断使用完整匹配数。报告保留依赖名、版本、生态、公告编号和可用的仓库相对路径。

启用 OSV 复扫后，带清单的报告可包含 `rescan`，包括 `status`、最近成功检查的 `checked_at` 和 `finding_count`。作业详情可包含最多 500 条 `rescan_findings`。状态 `pending` 表示等待匹配，`complete` 表示已成功查询，`unavailable` 表示当前查询未成功，此时仍可查看同一服务的最近成功结果。CI 上传的原始计数和匹配保持原来的字段和语义。

### 静态扫描报告

运行中的作业用 `Authorization: Bearer $FORGED_JOB_TOKEN` 向 `PUT /api/ci/sast-report` 上传最多 8 MiB 的 Semgrep JSON 或 SARIF 2.1.0。首次保存返回 HTTP 201，当前作业执行重复上传同一份内容返回 200，替换报告返回 409，格式无效返回 422。Forge 按作业凭证绑定流水线、提交和 Runner 租约。

Semgrep 完整报告须包含非空的仓库相对 `paths.scanned`、`results` 数组和空的 `errors` 数组。完整的 SARIF 报告要求每个 run 有内嵌 `results`、至少一个仓库相对的 `analysisTarget`，并且所有 invocation 明确记录成功且无错误通知。引用外部属性文件的报告按扫描不完整处理。扫描不完整的可读报告返回 `complete: false`。

有仓库写权限的用户可用 `GET /api/repos/{owner}/{name}/pipelines/{id}/sast-reports` 查看流水线的报告摘要，再用 `/{job_id}` 查看前 500 条脱敏发现。合并判断使用完整发现数。可见字段包括扫描器、规则编号、归一后的级别以及仓库相对路径和行号。原始报告、源码片段和工具消息仅留在生成报告的一侧。

### 组织合并审批

组织成员可调用 `GET /api/groups/merge-approvals?path=engineering%2Fplatform` 查看本组和继承的规则。符合权限的管理员用 `PUT` 保存，例如 `{"branch":"release/stable","required_approvals":2}`。`branch` 为空时适用于各仓库的默认分支。将 `required_approvals` 设为 `0` 会移除对应的本组规则。

受管分支上的评审决策须提交 `head_sha`。打开的 PR 详情通过 `organization_approvals` 返回适用的最低数 `required` 和当前有效审批数 `approved`。

### 合并队列

仓库读取者可用 `GET /api/repos/{owner}/{name}/merge-queue` 查看已配置的分支和工作流。加 `?branch=main` 查询该分支，返回当前排队记录和最近历史，最多 100 条。

仓库管理员可用 `PUT /api/repos/{owner}/{name}/merge-queue` 配置目标分支，例如 `{"branch":"main","workflow":".forge/workflow.yaml"}`。把 `workflow` 设为空字符串即可停用该分支队列。

可选字段 `dependency_scan_job` 指定目标工作流中的必需扫描作业，例如 `dependency-scan`。更新配置时省略该字段会保留现有要求，提交空字符串会移除作业要求。任一必需变体缺报告、扫描失败或存在公告匹配时，队列会停止合并该 PR。

启用 OSV 复扫时，依赖门槛还会检查同一次作业提交的依赖清单。查询等待期间队列保持 `checking`，存在复扫匹配会阻止合并。超过队列验证时限仍缺少有效结果时，队列会将本次验证标记为失败。

可选字段 `sast_scan_job` 指定必需的静态扫描作业，例如 `static-scan`。可与依赖扫描同时启用，省略和清除规则相同。静态门槛要求候选提交的每个作业变体均成功并提供完整、零发现的报告。

写入者用 `PUT /api/repos/{owner}/{name}/pulls/{number}/merge-queue` 排队，返回 HTTP 202 和队列记录。对同一条活动记录重复请求会返回原记录。用 `DELETE` 移出队列。PR 详情返回 `merge_queue_required` 和最新的 `merge_queue_entry`，包括状态、原因和验证流水线 ID。队列流水线的 `trigger` 为 `merge_queue`。

跨 fork PR 按实际源分支和目标仓库中的评审快照校验。源码有变化时，源仓库写入者可调用 `POST /api/repos/{owner}/{name}/pulls/{number}/refresh-fork`，返回新的 `head_sha`。提交队列保护下的跨 fork 审批时须带上该字段，验证工作流的每个作业须选择 `self-hosted` Runner。

### 自动合并

PR 详情的 `auto_merge.requires_confirmation` 为 `true` 时，旧请求在等待确认。仓库写入者可向 `PUT /api/repos/{owner}/{name}/pulls/{number}/auto-merge` 提交 `confirm: true` 和 PR 差异返回的完整 `head_sha`。省略 `style`、`title` 和 `body` 时沿用旧请求的设置。确认前请求已变更或源提交已移动时返回 HTTP 409。向同一路径发送 `DELETE` 可取消请求。

### 组织、成员和子组

登录后用 `POST /api/orgs` 创建组织，提交 `name` 和 `description`。创建者成为所有者。`GET /api/my/orgs` 列出当前账号加入的组织，`GET /api/orgs/{name}` 返回组织、成员和调用者有权读取的仓库。

组织管理员、所有者和站点管理员可以用 `PATCH /api/orgs/{name}` 更新说明。`POST /api/orgs/{name}/members` 提交 `username` 和 `role`，角色为 `member`、`admin` 或 `owner`。用 `DELETE /api/orgs/{name}/members/{username}` 移除成员。成员变更与审计记录一同提交。

`GET /api/groups/by-path?path=acme/platform` 按完整路径定位组。`GET /api/groups/subgroups?parent_path=acme` 返回直接子组。用 `POST /api/groups/subgroups` 提交 `parent_path`、子组的短 `name` 和 `description`，需要对父组具有直接或继承的所有者或管理员权限。

`GET /api/orgs/{name}/policy` 向组织成员及站点管理员返回组织策略。用 `PUT` 修改同一资源需要组织所有者或站点管理员权限。

### 组织 CI 容量

顶层组织的所有者、组织管理员或站点管理员可用 `GET /api/orgs/{name}/ci-capacity` 查看组织及其子组的流水线、外部 Runner 作业占用与排队数。默认上限为 4 个流水线调度名额和 16 个并发 Runner 作业。

实例级 Runner 由站点管理员注册和撤销。仓库级 Runner 由仓库管理员管理，组织级 Runner 由该组织的所有者或管理员管理。通过 `POST /api/runners` 注册，响应只返回一次凭据。通过 `GET /api/runners?org_id={id}` 列出指定组织的 Runner，通过 `DELETE /api/runners/{id}` 撤销凭据。正在执行的作业会在后续凭据检查或租约过期时结束。仓库转移到其他命名空间时，仓库原有 Runner 凭据会停用，由新管理员按需注册。

站点管理员可发送 `PUT /api/orgs/{name}/ci-capacity`，请求体示例为 `{"pipeline_limit":4,"runner_job_limit":16}`。两个值都必填，范围分别为 1–1024 和 1–4096。修改即时生效并记录在站点审计日志中。降低上限后，已占用的名额继续保留，新的流水线或作业会等待空位。

### 组织存储

顶层组织和子组共用一个存储配额。组织管理员可用 `GET /api/orgs/{name}/storage` 查看 `git_bytes`、`lfs_bytes`、`release_bytes`、`artifact_bytes`、`cache_bytes`、`package_bytes`、`used_bytes` 和上传预留 `reserved_bytes`。

站点管理员可用 `PUT /api/orgs/{name}/storage` 设置 `quota_bytes`。设为 `0` 表示不限。LFS、发布附件、CI 制品和 CI 缓存按实际增长量预留额度，超额时返回 HTTP 507。删除后的仓库在回收站保留期间仍计入用量。Git 用量在推送后和定期维护时采样，受限仓库在更新引用前还会重新测量。组织包的文件、已发布镜像引用的对象和最近 24 小时已完成上传的镜像层，在同一顶层组织内按内容摘要计量一次。包发布超额时返回 HTTP 507。

通过 `GET /api/ci/cache/download/{id}` 下载缓存时，需要登录或提供令牌，并具备对应仓库的读取权限。

### 工作流依赖缓存

工作流使用 `FORGED_JOB_TOKEN` 访问缓存。`POST /api/ci/workflow-cache/lookup` 接收 `key`、`version` 和可选的 `restore_keys`。`GET /api/ci/workflow-cache/{id}` 返回缓存内容，查找和下载均要求作业正在运行，仓库和可见分支由作业决定。`PUT /api/ci/workflow-cache?key=…&version=…` 仅接受已记录为成功且令牌仍有效的作业上传。已有同键缓存时返回 HTTP 409。每份压缩缓存上限为 512 MiB。

### 组织用量历史

顶层组织管理员可用 `GET /api/orgs/{name}/usage` 查询存储和 CI 用量。默认返回最近 30 个 UTC 日期。可传 `from=YYYY-MM-DD&until=YYYY-MM-DD`，开始日期包含在内，结束日期为开区间，单次最多 366 天。加 `format=csv` 下载同一区间的原始字节数、执行毫秒数和计量开始时间。

每个 UTC 日期保留首次成功取得的存储快照，`observed_at` 为采样时间。缺少采样时 `storage` 为 `null`，CSV 对应字段留空。CI 分开记录本机作业和独立 Runner。执行时长在作业结束或执行租约中断后记入，并按实际覆盖的 UTC 日期拆分。作业归属以启动时的顶层组织为准。`tracked_since` 标记计量开始时间，保存最近 400 天。

顶层组织管理员可用 `GET /api/orgs/{name}/usage/monthly/{month}` 查看月度用量对账单，`month` 使用 UTC 的 `YYYY-MM`。锁定前返回预览。存储按已有的每日样本计算字节天，预留空间不计入。响应给出采样天数、CI 记录天数、未结束的作业次数及原始日明细。字节天和执行毫秒以十进制字符串返回。

站点管理员可通过 `PUT /api/orgs/{name}/usage/monthly/{month}` 锁定已结束的月份。该月须有用量记录，且覆盖该月的作业已结束。成功后保存用量和明细的快照，并记录 `org.usage.month.finalize` 审计事件。重试返回同一快照。对账单提供内部核对所需的计量记录，金额由后续定价模型计算。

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

## 4. 审计日志

站点管理员可通过 `GET /api/admin/audit` 查询事件。支持按 `action`、`target_type`、`target_id`、`since` 和 `until` 筛选，使用 `limit` 与 `cursor` 分页。添加 `format=csv` 可下载同一页结果，`limit` 最大为 500。原 `/api/admin/audit.csv` 继续导出活动日志。

组织成员授权、角色变更及撤权分别记录 `org.member.add`、`org.member.update` 和 `org.member.remove`。`target_type` 为 `org`，详情包含受影响用户和变更前后角色。这些事件与权限变更同事务提交。站点可以为这些事件单独配置 sink，动作前缀为 `org.member.`。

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

forged 在 `POST /api/mcp/v1` 提供 MCP。每次发送一个 JSON-RPC 2.0 消息，请求返回 JSON，通知返回 `202 Accepted`。Streamable HTTP 支持 `2025-06-18` 和 `2025-03-26`，已有的 `2024-11-05` JSON POST 客户端也可继续调用。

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

每次调用都要提供 PAT。工具按 PAT 所属用户检查仓库可见性，回收站中的仓库不会出现在结果里。创建 Issue、开 PR 和评论沿用相应 REST 接口的讨论权限与仓库状态校验。

### 直接调用

```bash
curl -X POST $FORGED/api/mcp/v1 -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'

curl -X POST $FORGED/api/mcp/v1 -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call",
       "params":{"name":"search_code","arguments":{"query":"handleLogin"}}}'
```

### 注意

- Bearer PAT 认证免 CSRF。请求带 `Origin` 时，其来源必须与 `FORGED_PUBLIC_URL` 一致。PAT 可在「设置 → 密钥」吊销。
- Rust 的 MCP 和代码搜索共用按客户端 IP 计算的限速，使用 `FORGED_RATE_LIMIT_RPS` 和 `FORGED_RATE_LIMIT_BURST`。
- 写操作沿用对应 REST 接口的审计和通知行为，操作者记录为 PAT 所属用户。
- `read_file` 最多读取文件开头 64 KiB，超出部分会标记为截断。
- 客户端看不到工具:检查 URL 是否带 `/api/mcp/v1` 后缀、PAT 是否过期、端口是否被防火墙拦截。
- agent 在外网、forged 在内网:通过反向代理 + IP 白名单,或 tailscale / cloudflared 只暴露该路径。
