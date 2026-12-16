# forged 用户指南

从第一次推送到 PR 合并、CI 和包发布。[部署](deploy-01.md) · [运维](operate-02.md) · [API 与 MCP](api-04.md)

## 登录与 Git 凭证

实例开放注册时访问 `/register`。启用单点登录时在登录页选择提供方，其余情况请管理员建号。在「账户」可添加通行密钥、配置 TOTP 和保存恢复码。已有账号先登录，再从「外部身份」绑定 OIDC 或 SAML。

SSH 用户在「设置 → SSH keys」添加公钥，例如 `~/.ssh/id_ed25519.pub`。没有密钥时运行 `ssh-keygen -t ed25519`。首次连接时核对空仓库页或 `/api/setup/ssh-fingerprint` 提供的主机指纹。地址和端口以仓库页的「克隆」为准。HTTPS 使用用户名和个人访问令牌（PAT），在「设置 → 密钥」创建后将令牌用作密码。使用 `forge auth ssh-key` 时需勾选 SSH 公钥管理，或在 CLI 密码登录时加 `--allow-ssh-keys`。

## 克隆与推送

在「新建仓库」选择命名空间和可见性，然后点「创建 README 并初始化」。用仓库页的克隆地址替换下面的示例地址。

```bash
git clone ssh://git@forge.example.com:2222/alice/my-project.git
cd my-project
git switch -c feature/update-readme
printf '\n使用说明见项目文档。\n' >> README.md
git add README.md
git commit -m "更新使用说明"
git push -u origin feature/update-readme
```

导入已有本地项目时，创建空仓库，运行 `git remote add forge <克隆地址>`，再运行 `git push -u forge main`。将 `main` 改为本地要发布的分支。

## 提交和合并 PR

1. 在仓库的「Pull requests」新建 PR，选择已推送的源分支和目标分支，填写标题和变更说明。
2. 用「Request review」邀请评审者。在「Files」中提交行级评论或批量评审。评审者可批准、要求修改或仅评论。
3. 满足目标分支要求后合并。默认 fast-forward，需要线性历史，也可选择 squash 或 rebase。

给其他仓库贡献代码时，先 fork、推送到自己的 fork，再回到原仓库从 fork 创建 PR。fork 更新后，有源仓库写权限的用户可点「刷新 fork 分支」，评审按新提交进行。

## Web IDE、工时与 Pages

- 在代码页打开文本文件并选择编辑。可切换文件、新建或删除文件，一次提交最多 32 项更改。草稿仅保留在当前页面。分支已更新时提交会被拒绝，先保留草稿并核对最新代码。
- 在「问题 → Epic 与工时报表」创建 Epic，用 `#12` 或 `owner/repo#12` 关联 Issue。关联需要两个仓库的写权限。进入 Issue 的「工时记录」设置预估、登记分钟数或撤销自己的记录。报表只统计你可见的问题，日期筛选只影响实际工时。
- 在「仓库设置 → Pages」发布包含 `index.html` 的目录，或留空发布根目录。站点固定到本次提交，后续更改需重新发布。保留该提交的 Git 历史。私有仓库仅对读者开放，公开仓库默认仅对写入者开放。转私有将撤销匿名访问。可随时停止发布。[域名配置](deploy-01.md#邮件与静态站点)

## 仓库保护

- **分支审批**。在「设置 → 分支保护」要求通过 PR、达到最低审批数或解决全部讨论。最低审批数统计当前源提交上其他写入者的批准。组织或子组也可设审批下限，多条组织规则同时命中时取最高值。
- **代码所有者**。在目标分支添加 `.forge/CODEOWNERS`，也可用 `.github/CODEOWNERS` 或根目录的 `CODEOWNERS`，按此顺序读取首份文件。启用代码所有者审批后，每个变更路径取最后命中的规则，默认每条匹配规则要求一名可写的所有者批准。用 `backend/ 2: @acme/dev @alice | 1: @acme/security` 要求开发组和 Alice 合计至少两人、安全组至少一人。每组独立计算，同一组按账号去重。人数范围为 1–100，作者及旧提交的批准不计入。
- **自动合并**。等待当前源提交上各工作流及其触发类型的最新 `push`、`pull_request` 流水线通过，再按分支规则合并。源分支新推送会取消该请求。
- **合并队列**。在「设置 → 合并队列」为目标分支指定验证工作流，从 PR 加入队列。Forge 用目标提交中的工作流验证候选合并提交，通过后更新目标分支。目标更新会重新验证，源更新、冲突、失败或超时会退出队列。跨 fork 工作流的每个作业须使用 `self-hosted`。
- **标签保护**。为 `release/*` 等模式限制标签创建权限。受保护标签的指向固定，删除须由有创建权限的仓库管理员确认。
- **密钥推送保护**。在仓库设置选择「仅记录」或「阻止」，并可扫描已有历史。生效级别取仓库和各级组织设置的最严格值。「阻止」会拒绝发现密钥或扫描未完成的写入。发现真实凭证时先撤销或轮换，再清理历史。

## 配置 CI

在仓库根目录创建 `.forge/workflow.yaml`。多个工作流可分别放入 `.forge/workflows/` 下的 `.yaml` 或 `.yml` 文件，使用 `on.push.paths` 按路径触发。Forge 同时读取原生目录和 `.forge/workflow.yaml`、`.forge/workflow.yml`。没有原生文件或目录时，Forge 读取 `.github/workflows/` 下支持的 Actions YAML。下面的作业使用匹配 `linux` 标签的独立 Runner。

```yaml
name: ci
on: [push, pull_request, workflow_dispatch]
jobs:
  test:
    runs-on: [self-hosted, linux]
    image: docker.io/library/alpine:3.24
    steps:
      - run: test -f README.md
```

- **触发**。支持推送、同仓库 PR、手动触发和 UTC 定时触发。推送可按 `branches`、`tags`、`paths` 或 `paths-ignore` 过滤，同时配置分支和路径时两项都需匹配。跨 fork PR 可用合并队列验证。
- **作业**。支持 `needs`、`strategy.matrix`、步骤级 `if`、`timeout-minutes`、Docker `services`、`when: manual` 和带审批的部署环境。可用 `${{ matrix.x }}`、`${{ env.X }}` 等表达式。分支的 `github.ref` 使用 `refs/heads/main` 这样的完整引用。
- **内置 Actions**。Runner 自动检出源码，兼容 `actions/checkout`、`actions/setup-node`、`actions/setup-go`、`actions/setup-python`、`actions/setup-java`、`actions/cache`、`actions/upload-artifact` 和 `actions/download-artifact`。使用 `名称@版本` 格式。第三方 Action 和作业级 `if` 会报错。
- **扫描门槛**。CI 可上传依赖漏洞和静态扫描报告。合并队列可要求指定作业的所有变体通过并提交完整、零发现的报告。[扫描报告 API](api-04.md#扫描报告)
- **部署**。在流水线中用 `environment` 创建部署记录，可配置人工审批。在部署页查看审批结果和部署状态。历史成功版本可重新运行整条原流水线。部署作业中可用 `forge deploy --apply ./publish --rollback ./restore --health-url https://app.example.com/ready --expect-status ready --timeout 60`，就绪探测只接受 HTTP 200 或 204，拒绝 HTML 页面和跳转。可选参数 `--expect-status` 校验 JSON 的 status 字段。两个可执行程序继承作业环境，回滚程序须幂等。发布失败或健康检查超时时执行回滚并重新探测，作业仍标记失败。通过作业超时限制程序执行时间。

从工作区的「流水线中心」按仓库或状态筛选运行。从分支、提交或 PR 进入时，页面会定位对应提交。合并队列单独显示候选合并提交的验证结果。

在仓库的「流水线」选择「运行工作流」和分支，提交后直接进入该次运行。图中每个节点对应一个作业实例，连线表示 `needs`，矩阵的每个组合都有自己的节点。选择节点可查看 Runner 标签、领取时间和日志，复制当前地址可分享这个节点。

终端可用 `forge repo clone alice/my-project --ssh`、`forge pr review alice/my-project 42 --approve`，以及 `forge ci run alice/my-project --branch main`。用 `forge ci logs alice/my-project 81 --follow` 跟踪作业日志，用 `forge ci logs alice/my-project 81 --search error` 搜索历史日志，`forge ci artifacts alice/my-project 27` 列出制品，再用 `forge ci download 9 --output ./artifact.tgz` 下载。

### CI 密钥

在「设置 → CI secrets」保存密钥，工作流用 `${{ secrets.NAME }}` 引用。PR 和合并队列作业无仓库级 CI 密钥。启用 `FORGED_CI_PROTECT_SECRETS` 时，只有当前提交仍位于受保护分支顶端的推送、手动或定时作业能获取密钥。分支须要求通过 PR、至少一人批准，并禁止强推和删除。启用独立 Runner 模式时默认开启这项保护。

## 启动独立 Runner

在独立工作机安装 Git 和所选执行器需要的 Docker 或 kubectl，从发行版获取 `forged-runner`，或运行 `make runner` 构建。下面用有仓库管理权限的 PAT 注册仓库级 Runner。将 `FORGED` 设为实例地址，`TOKEN` 设为 PAT，并将 `repo_id` 改为仓库详情 API 返回的 ID。注册响应只展示一次 Runner 凭据。

```bash
runner_token=$(
  curl -fsS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
    -d '{"name":"linux-ci","scope":"repo","repo_id":42,"labels":["linux"]}' \
    "$FORGED/api/runners" | jq -er '.token'
) &&
(umask 077 && printf '%s\n' "$runner_token" > runner.token)
unset runner_token
```

```bash
./forged-runner --server "$FORGED" --token-file ./runner.token \
  --work-dir /var/lib/forged-runner/work
```

工作目录应固定、私有，并可由 Runner 进程写入。默认使用 Docker 串行执行。Docker 和 Kubernetes 模式可用 `--concurrency N` 设置每进程的并发作业上限（1–64），按可用内存和 CPU 配置。Docker 由 Runner 管理员通过 `FORGED_RUNNER_DOCKER_CPU_MILLIS` 和 `FORGED_RUNNER_DOCKER_MEMORY_MIB` 限制每个容器的 CPU 和内存，默认 2000 毫核、2048 MiB。估算总量时包含每个服务容器及并发作业。作业独享工作区和容器，同一宿主机只运行同一信任域的任务。Shell 和 `--once` 仅允许串行。多个进程使用各自的工作目录和凭据。系统支持实例级、组织级和仓库级 Runner，领单按范围和作业标签匹配。[Runner API](api-04.md#ci-与-runner)

### Kubernetes 执行器

为独立 Runner 配置固定的 `KUBECONFIG` 和专用命名空间。建议单独注册带 `kubernetes` 标签的 Runner，工作流使用 `runs-on: [self-hosted, kubernetes]`。Runner 启动时用 [kubectl auth can-i](https://kubernetes.io/docs/reference/kubectl/generated/kubectl_auth/kubectl_auth_can-i/) 检查该命名空间下 `pods` 的 `get/list/watch/create/delete` 和 `pods/exec` 的 `get/create` 权限。通过命名空间配额和 NetworkPolicy 控制作业总资源和网络访问，允许访问所需的 DNS、Forge 和依赖源。

```bash
./forged-runner --server "$FORGED" --token-file ./runner.token \
  --work-dir /var/lib/forged-runner/work --executor kubernetes \
  --kubernetes-namespace forge-ci --concurrency 2 \
  --kubernetes-cpu-millis 2000 --kubernetes-memory-mib 2048 \
  --kubernetes-storage-mib 8192 --allowed-registries docker.io
```

启用 `--allowed-registries` 后，工作流中的作业和服务镜像都要写全仓库地址，例如 `image: docker.io/library/alpine:3.24`。

上述 CPU、内存和临时存储值为每个容器的默认请求量及上限。每个作业创建一个 Linux Pod，按 [Restricted 安全标准](https://kubernetes.io/docs/concepts/security/pod-security-standards/) 配置，使用 UID/GID 1000，不自动挂载服务账号令牌。镜像需包含 `/bin/sh`、`sleep` 和 `tar`。Runner 将检出的提交和 `.git` 流式传入 `emptyDir`，步骤共用 `/workspace/checkout`。脚本和作业密钥经 [kubectl exec](https://kubernetes.io/docs/reference/kubectl/generated/kubectl_exec/) 的标准输入传递，日志实时脱敏回传。如 Pod 无法直连 `--server`，通过 `--job-api-url` 指定可达的 Forge 地址。

Pod 就绪等待上限为 180 秒，工作区传输上限为 600 秒，均计入作业超时。作业结束、取消或租约丢失后按 Runner 和领单标签删除 Pod。重启时用原凭据和工作目录回收残留 Pod。基础服务容器通过服务名访问同一 Pod 的回环地址，须使用不同端口。服务环境只接受明文和矩阵值。服务密钥、Docker 健康检查和宿主端口映射请使用 Docker 执行器。

### 缓存依赖

```yaml
- id: cargo-cache
  uses: actions/cache@v4
  with:
    path: |
      ~/.cargo/registry
      ~/.cargo/git
    key: ${{ runner.os }}-${{ runner.arch }}-cargo-${{ hashFiles('**/Cargo.lock') }}
    restore-keys: ${{ runner.os }}-${{ runner.arch }}-cargo-
```

相对路径从仓库根目录解析，`~/` 指作业的独立 home。缓存先查当前分支，再查默认分支。精确命中时 `steps.cargo-cache.outputs.cache-hit` 为 `true`，否则在作业成功后保存新键。推送、手动和定时的分支作业可用缓存，PR、合并队列和标签作业跳过缓存。

Kubernetes 缓存还需镜像提供 `uname -m`。Runner 从 Pod 读取执行架构，按实时工作区计算 `hashFiles`，在删除 Pod 前仅取回声明的缓存路径。每次快照最多 10 万个归档条目、1 GiB 内容，单个压缩缓存最多 512 MiB。缓存传输失败时跳过该次缓存。

## 包仓库

从「包仓库 → 注册令牌」创建 `fpr_…` 令牌，只展示一次。个人包使用个人命名空间。组织所有者和管理员可发布组织包，组织成员可拉取私有组织包。仅拉取时，可用 [注册令牌 API](api-04.md#认证) 创建 `read:packages` 令牌。

先将令牌放入 `FORGED_REGISTRY_TOKEN` 环境变量，并替换下例的主机名、用户和命名空间。

```bash
printf '%s' "$FORGED_REGISTRY_TOKEN" | docker login forge.example.com -u alice --password-stdin
docker tag myimage forge.example.com/acme/myimage:v1
docker push forge.example.com/acme/myimage:v1
```

- **npm**。对 `@acme/library`，在 `.npmrc` 设置 `@acme:registry=https://forge.example.com/api/registry/npm/` 和 `//forge.example.com/api/registry/npm/:_authToken=${FORGED_REGISTRY_TOKEN}`，再运行 `npm publish`。
- **Maven**。在 POM 的 `distributionManagement` 指向 `https://forge.example.com/api/registry/maven/acme/`。在 `settings.xml` 用同一仓库 ID 配置用户名和令牌，再运行 `mvn deploy`。
- **PyPI**。设置 `TWINE_USERNAME` 和 `TWINE_PASSWORD` 后运行 `twine upload --repository-url https://forge.example.com/api/registry/pypi/acme/ dist/*`。个人发布用 `/api/registry/pypi/`，组织安装索引用 `/api/registry/pypi/simple/acme/`。

## 存储与协作

- 大二进制文件可用 Git LFS。顶层组织与子组共用 Git、LFS、附件、制品、缓存和包的存储配额。配额不足或误删仓库时联系管理员，在配额页或回收站处理。[运维](operate-02.md)
- 在「设置 → 推送镜像」可同步分支和标签到站点允许的 HTTPS 目标。Git LFS、发布附件、包和 CI 制品有各自的存储与备份流程。
- 用 Issue 跟踪问题，用 Watch 订阅仓库动态。订阅设置可在「账户 → 通知偏好」调整。实例启用 AI 后，可在 PR 和流水线页发起评审或失败诊断。
