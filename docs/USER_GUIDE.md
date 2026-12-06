# forged 用户指南

针对**第一次用 forged 的开发者**,5 分钟内能 push 第一个 commit,30 分钟能完成 PR review + 合并。
部署与运维见 [DEPLOY.md](DEPLOY.md) / [OPERATE.md](OPERATE.md),API 与 MCP 见 [API.md](API.md)。

---

## 0. 一句话理解 forged

它是 **GitHub / GitLab 的自托管替代**:代码托管 + PR + Issue + CI + 包仓库 + 内置 AI 放在**一个二进制**里,
默认 SQLite 单文件存元数据,跟原生 git CLI 完全兼容。

---

## 1. 创建账号

如果实例开放了注册,直接打开 `https://your-forge.example.com/register`;配置了 SSO 的实例在登录页直接点 SSO 按钮。

否则(默认关闭自助注册)请管理员建号:

```bash
# 管理员在服务器上执行
sudo -u forged forged user add alice -email alice@company.com --data-dir /var/lib/forged
sudo -u forged forged user passwd alice --data-dir /var/lib/forged
```

### 使用通行密钥登录

管理员配置访问地址后，在「账户 → 通行密钥」填写名称和当前密码，再用设备的指纹、人脸、PIN 或安全密钥完成注册。已启用 TOTP 的账户还需输入当前验证码。可以为不同设备登记多把密钥。

登录时选择「使用通行密钥登录」。站点和组织的 TOTP 要求继续生效，已启用 TOTP 的用户还需完成验证码验证。设备遗失时，可通过已有登录方式进入账户设置撤销对应密钥。

### 绑定外部身份

已有 Forge 账号时，先用现有方式登录，再在「账户 → 外部身份」选择 OIDC 或 SAML 提供方。在提供方完成验证后，Forge 会显示待绑定的身份，确认后即可用该提供方登录原账号。

解绑会结束该 Forge 账号的所有浏览器会话。解绑最后一个可用外部身份前，需验证在当前组织策略下可用的本地登录方式，或先绑定另一个可用的外部身份。

---

## 2. 配置 SSH 密钥(推荐)

避免每次 push 输密码:

```bash
# 1. 生成密钥(如果还没)
ssh-keygen -t ed25519 -C "alice@company.com"

# 2. 复制公钥
cat ~/.ssh/id_ed25519.pub

# 3. 浏览器打开 Settings → SSH keys,粘进去
```

第一次 ssh push 会问你信不信主机指纹。在 forge **首页**或 `/api/setup/ssh-fingerprint` 拿到正确指纹核对。
SSH 默认端口是 2222(以仓库页「克隆」框显示的地址为准);HTTPS 方式用户名 + PAT(「设置 → 密钥」创建)作密码。

---

## 3. 创建第一个仓库

1. 右上角「**新建仓库**」
2. 起名字(字母 / 数字 / `-` / `_`),选可见性(公开 / 私有)
3. 创建

页面跳转到一个空仓库页,有三种入门方式:

### A. 在线创建 README(最快)

页面里点「**创建 README 并初始化**」，Forge 会在默认分支创建包含 `README.md` 的首个提交。密钥保护、分支保护和存储配额与其他网页提交相同。

### B. 推送已有项目

```bash
cd ~/code/my-project
git remote add origin ssh://git@your-forge.example.com:2222/alice/my-project.git
# 或 HTTPS:
# git remote add origin https://your-forge.example.com/alice/my-project.git
git push -u origin main
```

### C. 克隆空仓库再推送

```bash
git clone ssh://git@your-forge.example.com:2222/alice/my-project.git
cd my-project
echo "# my-project" > README.md
git add . && git commit -m "init"
git push origin main
```

---

## 4. 提一个 Pull Request

```bash
git checkout -b feature/login-page
# ... 改代码 ...
git push -u origin feature/login-page
```

浏览器打开仓库 → **Pull requests** → **新建合并请求**。
- 选 source: `feature/login-page`
- 选 target: `main`
- 写标题 + 描述(Markdown)
- 提交

PR 页面会显示:
- **Conversation** — 总体讨论
- **Commits** — 这个 PR 的所有 commit
- **Files** — 完整 diff,每行可以右点提行级评论(review comment)

### Review

PR 作者可以点「**Request review**」邀请其他 reviewer。
被邀请的人在 review 时可以:
- 行级评论(在 Files tab 里点行号);用 ```` ```suggestion ```` 代码块给出可直接采纳的修改建议
- 点「开始 review」批量写评论,最后一次性提交 Approve / Request changes / Comment
- 讨论串可「解决 / 重新打开」
- 看到 CODEOWNERS 自动指派的 reviewer
- 配置了 AI 时可一键 AI review;卡住的 PR 可用「Unblock」生成催办草稿

分支保护可要求:必须走 PR、N 个 approve、CODEOWNERS 批准、所有讨论已解决;新 push 会使旧 approve 失效(可配)。

### 合并

可选合并方式:
- **Fast-forward** — 默认。要求线性历史。
- **Squash** — 把所有 commit 压缩成一个。
- **Rebase** — 重写到 target 分支顶上。

合并按钮旁有下拉切换。开启「流水线通过后自动合并」后，Forge 检查源分支当前提交的 `push` 和 `pull_request` 流水线。每个工作流和触发类型的最新一次运行都须通过，重试可替换对应的结果。源分支有新推送时自动取消。需要强制对合并后的提交运行指定工作流时，为目标分支启用下方的合并队列。

历史自动合并请求若缺少源提交，会显示为待确认。仓库写入者可核对 PR 差异后，用「Confirm auto-merge」确认按钮上显示的提交。确认会沿用原合并方式和提交说明，也可以取消旧请求。

### 代码所有者审批

在目标分支提交 `.forge/CODEOWNERS`、`.github/CODEOWNERS` 或根目录下的 `CODEOWNERS`，Forge 按此顺序读取第一份文件。仓库管理员可在「设置 → Branch protection」启用「Require code owner approval」。

```text
/deploy/** @acme/platform
/docs/** @alice @bob
```

每个变更路径以最后命中的规则为准，每条命中的规则至少需要一名列出的用户或子组成员批准。审批人须有当前仓库的写入权限，PR 作者的审批不计入代码所有者审批。源分支切换到不同提交后须重新批准。移除的路径和改名前后的路径都参与检查。首次引入 CODEOWNERS 或修改未指定所有者的 CODEOWNERS 文件需经仓库管理员批准。合并结果必须保留一份有效的 CODEOWNERS 文件。

此设置拦截目标分支上的直接写入和删除。手动合并、自动合并和合并队列在发布前都检查当前策略和审批，站点管理员也遵守代码所有者审批规则。

仓库管理员可在「设置 → 分支保护」设置最低审批数。只有对当前源提交给出批准、仍有仓库写入权限的其他用户计入。最低审批数对手动合并、自动合并和合并队列均生效。

### 组织合并审批

组织和子组管理员可在组织页面设置最低审批数。目标分支留空时规则适用于各仓库的默认分支，也可以填写 `release/stable` 这样的确切分支名。旧仓库如果配置的默认分支与 Git 远程 HEAD 不一致，默认规则会同时保护这两个分支。规则覆盖本组及所有下属组，多个规则同时匹配时取最高审批数。

审批必须对应 PR 当前的源提交。当前仍属于仓库所在组或其上级组、且拥有仓库写权限的成员，每人计一次。PR 作者的审批不计入最低数。手动合并、自动合并和合并队列在更新目标分支前重新核对有效审批。

仓库管理员可以创建受管分支。已有受管分支的更新必须走 PR，分支删除受规则限制。默认分支受组织规则管理时，需要在组织层调整规则后才能更换默认分支。移往规则覆盖范围之外的仓库须由设置相关规则的组织管理员授权。

### 合并队列

仓库管理员可以在「设置 → 合并队列」为具体目标分支指定验证工作流，例如 `.forge/workflow.yaml`。启用后，仓库写入者从 PR 页面加入队列。目标分支的直接推送、网页编辑、手动合并和原自动合并会被拒绝。现有分支审批规则继续生效。站点管理员也通过同一个队列合并。

每个目标分支从队首依次处理。同仓库和跨 fork PR 都会生成包含源和当前目标提交的双亲合并提交，使用目标提交上的工作流验证。工作流通过后，Forge 将验证过的提交发布到目标分支。目标更新时重新验证，源分支更新、冲突、检查失败或超时会退出队列，PR 页面显示原因。修复后可重新加入。

跨 fork 验证工作流的每个作业都要选择 `self-hosted` Runner。可以加上 `fork-validation` 等标签指定专用运行池。fork 分支发生变化后，有源仓库写入权限的用户可在 PR 页面点击「刷新 fork 分支」。目标仓库按新的源提交评审和入队，之前提交的审批会标记为过期。

选择专用的自动验证工作流。队列不会发放仓库 CI secrets，工作流支持自动测试作业和 Forge 已兼容的常见 Actions 步骤。部署和人工审批继续在发布流水线上配置。

### 仓库推送镜像

在远端先建好目标仓库，再由仓库管理员从「设置 → 推送镜像」添加目标。使用站点管理员批准的 HTTPS 仓库地址，并填写仅能推送到目标仓库的访问令牌。保存后自动同步分支、标签以及它们可达的 Git 对象。同步状态、失败原因和最近成功时间可在设置中查看。

默认保留远端独立提交、远端已有的不同标签及仅在远端存在的引用。需要覆盖分叉时，可在设置中开启对应选项。开启删除同步后，Forge 会删除源仓库已删除、且远端仍与上次确认同步一致的分支和标签。

Git LFS 对象、发布附件、包、CI 制品、议题和 PR 由各自的存储或备份流程处理。

### 密钥推送保护

仓库管理员可在「设置 → 密钥推送保护」开启「仅记录」或「阻止」，也可按需扫描已有历史。保护检查 Git HTTP、SSH、网页写入和跨 fork PR 新引入的文件、提交和标签对象。一次推送中先加入密钥再删除文件，仍会检查中间提交。「仅记录」允许写入并记录发现。「阻止」拒绝发现密钥或未完成扫描的写入。

组织所有者和管理员可在组织页设置推送保护最低级别。现有和新增仓库都会继承其组织及上级组的设置。仓库页同时显示本仓库设置与当前生效级别。选择「停用」会清除本级要求，上级组的要求仍然生效。

内置规则覆盖常见私钥格式、Forge、GitHub、GitLab 和 Slack 令牌，以及配置中的 AWS Secret Access Key。扫描结果和审计展示规则、Git 对象编号和行号。发现真实凭证时，应先撤销或轮换，再清理相关提交。

点击「扫描历史」后，Forge 固定当时的分支和标签并在后台分批检查可达的 Git 对象。关闭页面或重启 Forge 后，可以接着处理已经保存的进度。扫描结束后可分页查看匹配对象。报告会标明跳过的超大对象，以及浅克隆仅覆盖本地历史的情况。要纳入后续推送，可以再启动一轮历史扫描。

---

## 5. 跨 fork PR(OSS 协作)

适用场景:你想给一个**别人的公开仓库**贡献代码。

1. 浏览到原仓库,点「**Fork**」
2. 在你自己的账号下出现 `<你>/项目名`
3. 把 fork clone 到本地:
   ```bash
   git clone ssh://git@your-forge.example.com:2222/你/项目名.git
   git checkout -b my-fix
   # ...改...
   git push -u origin my-fix
   ```
4. 打开**原仓库**(不是 fork)→ Pull requests → **从 fork**(从 fork 提 PR)
5. 选你的 fork 作为源仓库,源分支 `my-fix`,目标分支 `main`,写 PR

---

## 6. 配置 CI

### 按推送路径触发

分支与路径条件同时满足时才会排队。以下配置只在推送到 `main` 且改动了 `web/` 中的非文档路径时触发。

```yaml
on:
  push:
    branches: [main]
    paths:
      - 'web/**'
      - '!web/docs/**'
```

`paths-ignore` 可用于只排除某些路径。已有分支比较推送前后的提交，新建分支按新提交树中的路径匹配。标签推送使用标签过滤规则。

### 依赖漏洞报告

Runner 可运行 OSV-Scanner，并把 JSON 上传为当前作业的依赖报告。流水线详情展示依赖数量、公告编号、包名和版本。仓库管理员可在「设置 → 合并队列」填写目标工作流中的「依赖扫描作业」。合并时，Forge 要求该作业的所有矩阵变体均成功并提交完整报告，任意已知漏洞匹配都会阻止合并。

下面的作业适用于已安装 OSV-Scanner 和 curl 的可信 Runner 镜像。使用 `--all-packages` 保留无漏洞依赖的记录，使用作业生成的可信配置，并将示例中的锁文件换为仓库实际使用的锁文件。生产镜像可以从固定版本的 OSV-Scanner 镜像复制 `/osv-scanner` 到带 shell 和 curl 的基础镜像。

```yaml
on: [merge_queue]
jobs:
  dependency-scan:
    runs-on: [self-hosted]
    image: registry.example.com/security/osv-ci:2.7.1
    steps:
      - run: |
          work=$(mktemp -d)
          trap 'rm -r "$work"' EXIT
          : > "$work/config.toml"
          scan_status=0
          osv-scanner scan source --no-resolve --all-packages --format=json \
            --config="$work/config.toml" -L package-lock.json \
            --output-file "$work/osv.json" || scan_status=$?
          case "$scan_status" in 0|1) ;; *) exit "$scan_status";; esac
          curl --fail --silent --show-error -X PUT \
            -H "Authorization: Bearer $FORGED_JOB_TOKEN" \
            -H 'Content-Type: application/json' \
            --data-binary @"$work/osv.json" "$FORGED_API_BASE/api/ci/dependency-report"
          exit "$scan_status"
```

普通流水线也可上传报告。离线 Runner 可使用预置的 OSV 漏洞库与 `--offline-vulnerabilities`，联网 Runner 由扫描器配置决定访问哪些数据库。参见 [OSV-Scanner 用法](https://google.github.io/osv-scanner/usage/)。

管理员在部署配置中启用 OSV 复扫后，Forge 会定期检查已保存的依赖清单。流水线详情同时显示 CI 上传时的结果和最近一次公告复扫。仓库没有新提交时，新增公告也会出现在复扫结果中。配置了依赖扫描作业的合并队列会等待候选提交的复扫，每个作业变体都需有有效的零匹配结果。[复扫部署配置](DEPLOY.md#ci)

### 静态应用安全扫描

Runner 可把 Semgrep JSON 或 SARIF 2.1.0 上传为当前作业的静态扫描报告。仓库写入者可在流水线详情和 PR 的合并队列中查看扫描范围、规则编号和文件行号。仓库管理员可在「设置 → 合并队列」填写「静态扫描作业」。队列会验证候选提交，要求该作业的每个矩阵变体都成功并提交完整、零发现的报告。

下面的作业需要固定版本的可信 Runner 镜像。将示例镜像名换成实际地址，并在镜像中安装 Semgrep 1.187.0、curl 和由管理员维护的 `/opt/forge-sast/rules`。使用对候选代码只读的隔离 Runner，不给这个作业注入生产凭证，也不要在该作业里执行候选仓库中的脚本。示例忽略候选仓库提供的忽略规则和行内抑制，扫描范围由镜像中的规则定义。`--x-ignore-semgrepignore-files` 是 Semgrep 的内部选项，升级 Semgrep 时重新验证该选项和扫描范围。

```yaml
on: [merge_queue]
jobs:
  static-scan:
    runs-on: [self-hosted]
    image: registry.example.com/security/semgrep-ci:1.187.0
    steps:
      - run: |
          set -eu
          work=$(mktemp -d)
          trap 'rm -r "$work"' EXIT
          scan_status=0
          semgrep scan --config /opt/forge-sast/rules --no-rewrite-rule-ids \
            --strict --disable-nosem --no-git-ignore --x-ignore-semgrepignore-files \
            --metrics=off --disable-version-check --json-output "$work/report.json" . \
            >/dev/null 2>"$work/scanner.log" || scan_status=$?
          if [ -s "$work/report.json" ]; then
            curl --fail --silent --show-error --retry 2 -X PUT \
              -H "Authorization: Bearer $FORGED_JOB_TOKEN" \
              -H 'Content-Type: application/json' \
              --data-binary @"$work/report.json" "$FORGED_API_BASE/api/ci/sast-report"
          else
            echo 'Semgrep did not write a report' >&2
            exit 1
          fi
          exit "$scan_status"
```

普通流水线也可上传报告。若希望普通流水线在发现问题时失败，可给 Semgrep 加 `--error`。可用其他工具生成 SARIF，参与合并门槛的报告需具备明确的扫描成功和覆盖证据。参见 [SAST API](API.md#静态扫描报告) 和 [Semgrep CLI](https://docs.semgrep.dev/cli-reference)。

### 保护发布标签

在仓库的「设置 → 标签保护」中添加完整标签名或 `release/*` 这样的模式。`*` 可匹配斜杠。默认允许仓库管理员创建，也可允许写权限成员创建或禁止创建。同一个标签匹配多条规则时使用最严格的权限。

受保护标签的指向固定。仓库管理员可以在「查看标签」中输入标签全名来确认删除，同时需要当前规则授予的创建权限。发布记录和附件的修改，以及标签流水线的重试、取消和手动作业，也使用当前标签规则。

只希望发布流水线响应标签推送时，在工作流中使用 `on.push.tags`。例如下面的写法匹配 `release/` 下各级标签。

```yaml
on:
  push:
    tags: ['release/**']
```

新建 `.github/workflows/ci.yml`(forged 兼容 GitHub Actions YAML 子集):

```yaml
name: ci
on: [push, pull_request]
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-go@v5
        with:
          go-version: '1.22'
      - run: go test ./...
```

支持的 `uses:`:
- `actions/checkout@*` — 已经在 forged checkout 过,no-op
- `actions/setup-node@*` / `setup-go@*` / `setup-python@*` / `setup-java@*` — 自动装
- `actions/cache@*` — best-effort 占位
- `actions/upload-artifact@*` / `download-artifact@*` — 走 forged artifact API
- `actions/*` 其它 — 直接报错(避免静默失败)
- 第三方 action — 不支持

支持的表达式:`${{ matrix.x }}` `${{ secrets.X }}` `${{ env.X }}` `${{ github.event_name }}` `${{ github.ref }}` 等。

步骤可使用 `if:`。常用写法包括 `==`、`!=`、`&&`、`||`、`!`、括号，以及 `success()`、`failure()`、`always()` 和 `canceled()`。步骤输出条件支持 `actions/cache` 的 `cache-hit`。未支持的表达式会报告配置错误。`github.ref` 使用完整引用，例如 `refs/heads/main`。

```yaml
- name: only-on-main
  if: github.event_name == 'push' && github.ref == 'refs/heads/main'
  run: echo yes
```

矩阵构建:

```yaml
strategy:
  matrix:
    go: ['1.22', '1.23']
    os: [ubuntu, alpine]
```

CI Secrets 在仓库 **Settings → CI secrets** 页配置,在 yaml 里 `${{ secrets.X }}` 引用。

PR 流水线和合并队列只执行验证，不会取得仓库级 CI 密钥。使用独立 Runner 的安装默认开启 `FORGED_CI_PROTECT_SECRETS`。启用后，推送、手动及定时作业只能在受保护分支上取得密钥。分支规则须要求通过 PR 合并、至少一人审批，并禁止强推和删除。发放密钥时，作业提交须仍是该分支的当前提交。启用规则前先核对分支现有工作流，已排队且引用当前提交的作业也按新规则评估。已有作业的提交落后后，需从当前提交重新发起含密钥的作业。标签触发的作业在此模式下无密钥。

其它常用能力:

- 原生路径 `.forge/workflow.yaml` 优先于 `.github/workflows/*.yml`。
- job 级 `timeout-minutes:`(默认 60,上限 24h)、`needs:` 依赖、`services:` sidecar 容器(Docker 模式)。
- `when: manual` 的 job 会暂停,在流水线页点「触发」后继续;`environment:` 会生成部署记录并支持审批门。
- `runs-on: [self-hosted, linux]` 的 job 派发给匹配仓库范围和标签的独立 Runner。
- `if:` 支持写在步骤上。作业级 `if:`、未知 `when` 值、无法解析的 `uses:` 会使配置或作业报错。
- 普通仓库的 PR 创建和源分支推送支持 `pull_request` 触发；跨 fork PR 默认不在目标仓库的 Runner 上运行。
- 失败的 job 可一键 AI 诊断(管理员开启 `FORGED_AI_AUTO_DIAGNOSE_FAILURES` 后自动诊断)。

### 定时作业停机补跑

需要补跑的仓库可在 `.forge/workflow.yaml` 显式启用。定时表达式按 UTC 计算。

```yaml
name: Nightly checks
schedule-catch-up: true
on:
  schedule:
    - cron: '0 2 * * *'
jobs:
  check:
    image: alpine:3.24
    steps:
      - run: sh ci/nightly-check.sh
```

首次记录或工作流定义变更时，从当前分钟开始计算。重启后，Forge 在最近 24 小时内只补最近一次错过的触发，使用默认分支的当前提交。同一工作流的同一计划分钟只会建单一次。未启用的工作流只按当前计划时间触发。

### 启动独立 Runner

在隔离的工作机器安装 Docker 和 Git，下载发行版的 `forged-runner`，或用 `make runner` 编译。在 Forge 中注册 Runner 时选择仓库或组织范围，并填写作业的 `runs-on` 标签。把一次性展示的注册令牌保存到有访问权限限制的文件。

```bash
./forged-runner --server https://forge.example.com \
  --token-file /etc/forged-runner/token \
  --work-dir /var/lib/forged-runner/work
```

Compose 和 systemd 安装默认由独立 Runner 执行所有 CI 作业。直接运行 `forged serve` 的生产实例可设置 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=1` 启用同样的配置。需要让作业容器通过不同地址访问 Forge 的制品接口时，给 Runner 设置 `--job-api-url`。每个 Runner 进程一次执行一个作业，可在独立机器或执行池横向增加进程。本机执行只适合由可信提交者触发的作业。

独立 Runner 从 Forge 读取作业的提交和变量。作业和 service 运行在自己的 Docker 网络内，作业可用服务名连接容器。`services.<名称>.options` 支持 `--health-cmd`、`--health-interval`、`--health-timeout`、`--health-start-period`、`--health-start-interval` 和 `--health-retries`，也可用 `--no-healthcheck` 禁用镜像自带的检查。需要 `--health-start-interval` 的 Runner 池使用 Docker Engine 25 或更新版本。作业步骤中的服务就绪检查沿用现有工作流。 [Docker 健康检查](https://docs.docker.com/reference/cli/docker/container/run/)

生产 Runner 使用固定的私有 `--work-dir` 和独立注册凭据。重启后，它先回收同一状态目录所标记的遗留作业容器、匿名卷、网络及工作副本，再领取新作业。升级前版本创建的无标记资源需由运维核对。更换工作目录、服务地址或注册凭据前，先让原 Runner 完成作业并清理资源。

滚动维护时可以设置 `--shutdown-grace=15m`。Runner 收到停止信号后停止发出领单请求，在同一个等待窗口内处理已发出的请求和在途作业。超时则取消作业并尝试上报和清理。用 systemd 管理 Runner 时可设置 `KillMode=mixed`，并在 `TimeoutStopSec` 中为最后的上报和清理留出时间。

执行池可以使用 `--allowed-registries=registry.example.com,docker.io` 限制作业和 service 镜像来源。开启后每个镜像必须显式写仓库主机名，例如 `docker.io/library/alpine:3.24`。`--require-image-digest` 可进一步要求 `@sha256:…` 固定镜像内容。私有镜像的拉取凭据由 Runner 主机上的 Docker 配置管理。 [Docker 镜像引用](https://docs.docker.com/reference/cli/docker/image/tag/)

需要离线运行的池可设置 `--network-mode=isolated`，要求 Docker Engine 28 或以上。作业容器只能与本次作业的 service 通信，作业内直接访问 Forge、外部依赖源或上传制品的步骤需要使用允许联网的池。Runner 本身仍通过宿主网络领取作业和提交结果。普通 `bridge` 模式的出口由宿主机网络策略控制。 [Docker 隔离网络](https://docs.docker.com/engine/network/port-publishing/#gateway-modes)

`services.<名称>.ports` 只在为可信工作流启用端口发布时使用。用 Docker Engine 28 或更新版本，给仓库专用的 `bridge` Runner 设置 `--service-port-bind=127.0.0.1`。工作流可声明 `15432:5432`，将容器的 `5432/tcp` 发布到 Runner 主机的 `127.0.0.1:15432`。显式填写的地址必须与 Runner 配置一致。多个 Runner 领取同一仓库的此类作业时应使用一致的地址。 [Docker 端口发布](https://docs.docker.com/engine/network/port-publishing/)

### 缓存依赖

`actions/cache@v4` 可在内置执行器和独立 Runner 中使用。给缓存设置 `key` 和工作目录内的路径。相对路径从检出的仓库根目录解析，`~/` 指向本次作业的独立 home 目录。可以每行填写一个文件或目录。

```yaml
steps:
  - id: go-cache
    uses: actions/cache@v4
    with:
      path: |
        ~/.cache/go-build
        ~/go/pkg/mod
      key: ${{ runner.os }}-${{ runner.arch }}-go-${{ hashFiles('**/go.sum') }}
      restore-keys: ${{ runner.os }}-${{ runner.arch }}-go-
```

Forge 先查当前分支，再查默认分支。精确命中时 `steps.go-cache.outputs.cache-hit` 为 `true`。遇到未命中或前缀命中时，作业成功后保存到当前分支的新键。推送、定时和手动分支作业可使用缓存。PR、合并队列和标签作业跳过缓存。缓存归档普通文件和目录，`hashFiles` 可使用通配符匹配锁文件。

### 接入 Argo CD

Forge 管理部署环境、审批和记录，Argo CD 执行 GitOps 同步并报告应用健康。此集成默认关闭，SQLite 和 PostgreSQL 安装均可按需启用。

在 Forge 服务端设置 `FORGED_CI_REQUIRE_EXTERNAL_RUNNER=1`，将服务账号令牌留在 Forge 服务进程，并在独立机器上执行 CI。再配置 `FORGED_ARGOCD_URL`（Argo CD 的 HTTPS 地址）、`FORGED_ARGOCD_TOKEN`（服务账号令牌）和 `FORGED_ARGOCD_BINDINGS`（由实例管理员维护的 JSON 文件路径）。为令牌配置对应应用的 `applications, get` 权限。需要发起同步时，再授权 `applications, sync`。绑定文件中的 `repository_id` 来自 Forge 仓库详情 API，`namespace` 是 Argo CD Application 对象的命名空间。 [Argo CD API](https://argo-cd.readthedocs.io/en/stable/developer-guide/api-docs/) · [Argo CD RBAC](https://argo-cd.readthedocs.io/en/stable/operator-manual/rbac/)

使用 Docker Compose 时，在本地覆盖配置中将这些变量传入 Forge 容器，将绑定文件以只读方式挂载，并将 `FORGED_ARGOCD_BINDINGS` 指向容器内的路径。

```json
[
  {
    "repository_id": 42,
    "repository": "platform/services/catalog",
    "environment": "production",
    "project": "platform",
    "namespace": "argocd",
    "application": "catalog-production",
    "allow_sync": false
  }
]
```

启用人工同步时，实例管理员将该环境的 `allow_sync` 设为 `true`，并确认 Argo CD 应用只有一个 Git 源且关闭自动同步。Forge 仓库管理员创建需要人工审批的环境，可设置允许部署的分支模式，例如 `main`。

1. 向 `POST /api/repos/{owner}/{repo}/environments/{env}/deployments` 提交部署记录。`commit_sha` 是待上线的服务源码提交，`gitops_revision` 是包含发布清单的完整 40 位 Git 提交哈希。配置了分支模式时，`branch` 必须匹配，`commit_sha` 必须是该分支当前的提交。
2. 仓库管理员在部署页审核并批准，或调用 `POST /api/repos/{owner}/{repo}/deployments/{id}/approve`。批准后，在部署页读取 Argo CD 状态并点击「同步已批准的提交」，或调用对应的 `POST .../deployments/{id}/sync`。
3. 部署页与 `GET .../deployments/{id}/delivery` 提供 Argo CD 的同步、健康和实际提交。当同步状态为 `Synced`、健康为 `Healthy`、没有排队或进行中的操作，且最近一次完整成功同步的提交等于该部署记录的 GitOps 提交时，状态显示为就绪。CI 作业和 Argo CD 的状态分别记录。

Forge 从 Argo CD 的同步历史读取实际提交。同步历史关闭、尚无成功记录或应用已经改用其他 Git 源时，实际提交保持为空。升级时会清除旧的实际提交缓存，部署页下次读取 Argo CD 状态时重新确认。 [Argo CD 同步与历史字段](https://github.com/argoproj/argo-cd/blob/v3.6.3/pkg/apis/application/v1alpha1/types.go#L1703)

每条部署记录最多向 Argo CD 提交一次同步命令。请求超时或 Forge 进程中断后，先读取 Argo CD 的当前操作和实际提交，再决定是否创建新的部署记录。配置中变更应用、项目或命名空间后，针对旧目标记录的同步需要重新创建和审批。

---

### 服务目录与项目模板

在仓库的「服务目录」页登记由默认分支管理的组件。目录页按仓库的读取权限展示登记结果，也可以按组织或个人命名空间筛选。
仓库管理员可以登记和移除组件。描述文件中的负责人用于展示责任归属，仓库权限仍按 Forge 的访问设置执行。

空仓库可填写负责人并点击「初始化服务模板」。Forge 会生成一条提交，写入 `README.md`、`catalog-info.yaml` 和
`.forge/workflow.yaml`。初始流水线检查描述文件是否存在，随后可按项目需要添加构建和部署步骤。
初始化后点击「登记到目录」。要求 PR 的默认分支继续遵循分支保护。

已有仓库可以通过 PR 提交根目录的 `catalog-info.yaml`，再到仓库页登记。示例使用 Backstage `Component` 描述格式。
[Backstage 描述格式](https://backstage.io/docs/features/software-catalog/descriptor-format/)

```yaml
apiVersion: backstage.io/v1alpha1
kind: Component
metadata:
  name: payments-api
  title: 支付接口
spec:
  type: service
  owner: group:default/payments
  lifecycle: production
  system: commerce
```

每个仓库登记一个组件。仓库页显示当前默认分支提交、最近流水线、最近部署记录，以及已记录的 Argo CD 观测时间与状态。
默认分支合入新描述后，目录读到新提交中的内容。若描述文件被删除或改成无效格式，目录会提示修正。

## 7. 包仓库(Docker / npm / Maven / PyPI)

用户和组织各有自己的包命名空间。组织成员可下载私有组织包，组织所有者和管理员可发布。组成员身份变更后，客户端须使用具备当前权限的账号。进入组织页的「包仓库」可查看已有包。

在「包仓库 → 注册令牌」创建客户端使用的令牌，令牌仅显示一次。自动化只需拉取时，可通过 API 创建 `read:packages` 令牌。

### Docker

```bash
docker login your-forge.example.com -u alice -p fpr_xxx
docker tag myimage your-forge.example.com/alice/myimage:v1
docker push your-forge.example.com/alice/myimage:v1
docker pull your-forge.example.com/alice/myimage:v1
```

发布到组织时，镜像名使用组织命名空间，例如 `your-forge.example.com/acme/myimage:v1`。

### npm

```bash
# 写到 .npmrc
echo "//your-forge.example.com/api/registry/npm/:_authToken=fpr_xxx" >> ~/.npmrc

# package.json 中设置 "name": "@acme/library"。
# 在 .npmrc 中设置 @acme:registry=https://your-forge.example.com/api/registry/npm/

npm publish
```

### Maven (pom.xml)

```xml
<distributionManagement>
  <repository>
    <id>forged</id>
    <url>https://your-forge.example.com/api/registry/maven/alice/</url>
  </repository>
</distributionManagement>
```

组织 Maven 仓库的 URL 使用组织名，例如 `/api/registry/maven/acme/`。

`~/.m2/settings.xml`:

```xml
<servers>
  <server>
    <id>forged</id>
    <username>alice</username>
    <password>fpr_xxx</password>
  </server>
</servers>
```

### PyPI (twine)

```bash
twine upload \
  --repository-url https://your-forge.example.com/api/registry/pypi/ \
  -u alice -p fpr_xxx \
  dist/*
```

组织发布地址为 `/api/registry/pypi/acme/`，安装索引为 `/api/registry/pypi/simple/acme/`。

---

## 8. 通知与订阅

- **Star** = 收藏到「我的星标」
- **Watch** = 默认接收所有事件邮件
- 在 **账户 → 通知偏好** 关每事件订阅 + 切日 / 周汇总(避免邮箱被淹)

---

## 9. 键盘快捷键

按 `?` 打开 cheatsheet。常用:

- `/` 聚焦搜索框
- `g r` 跳到仓库列表
- `g d` 跳到探索
- `g p` 跳到包
- `g a` 跳到账户
- `g e` 跳到管理(管理员)
- `Esc` 关闭弹窗

---

## 10. 常见任务 / FAQ

**Q: clone URL 显示 `127.0.0.1:8080` 而不是公网域名?**
A: 后端没设 `FORGED_PUBLIC_URL`。让管理员在 `/etc/default/forged` 加上:`FORGED_PUBLIC_URL=https://your-forge.example.com`。

**Q: 推送报「disk quota exceeded」?**
A: 联系管理员涨配额(`forged user quota alice 50GB`),或先删大文件再 push。大二进制文件建议用 Git LFS(内置支持,`git lfs push/pull` 零配置)。

**Q: 启用了 2FA 之后想换手机?**
A: 用恢复码登录 → 账户 → 关 TOTP → 重新启用 → 扫新二维码。10 个恢复码用完一个就少一个,记得在 「重新生成 10 个新的恢复码」 处刷新。

**Q: 误删了仓库?**
A: 30 天内可恢复。让管理员去 `/admin/storage` → 回收站 → 找到你的 → Restore。

**Q: 无法登录,不知道为啥?**
A: 账户 → 登录历史 看最近的失败原因。常见:密码错 / 2FA 必填但你没设 / 账号被管理员 disabled。
