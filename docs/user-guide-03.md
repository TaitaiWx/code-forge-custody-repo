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

## 大型素材

在安装 Git LFS 的工作区执行 `git lfs track --lockable "*.uasset" "*.umap"`，将 `.gitattributes` 和素材一起提交。Git 保存指针，Forge 按仓库和 SHA-256 保存原文件。已有历史不会自动转换。

编辑前用 `git lfs lock Content/Map.umap` 锁定路径，推送后用 `git lfs unlock Content/Map.umap` 解锁。用 `git lfs locks` 查看全仓库的锁。合并请求涉及锁定路径时，先让持锁人解锁再由其他人合并。

使用 SSH 远端时，先将 `lfs.url` 配置为仓库的 HTTPS 地址加 `/info/lfs`（保留 `.git` 后缀）。在工作区运行 `git config lfs.tustransfers true` 启用断点续传。中断后以同一账号重新推送，支持 tus 的客户端会查询已接收的偏移量。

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

- **素材**。独立 Runner 默认保留 LFS 指针。在作业中设置 `lfs: ["Content/Maps/**", "Assets/**/*.png"]` 按路径下载，或设置 `lfs: true` 下载全部素材。也支持 `actions/checkout` 的 `with.lfs: true`。Runner 在步骤开始前核对大小和 SHA-256。
- **触发**。支持推送、同仓库 PR、手动触发和 UTC 定时触发。推送可按 `branches`、`tags`、`paths` 或 `paths-ignore` 过滤，同时配置分支和路径时两项都需匹配。跨 fork PR 可用合并队列验证。
- **作业**。支持 `needs`、`strategy.matrix`、步骤级 `if`、`timeout-minutes`、Docker `services`、`when: manual` 和带审批的部署环境。可用 `${{ matrix.x }}`、`${{ env.X }}` 等表达式。分支的 `github.ref` 使用 `refs/heads/main` 这样的完整引用。
- **内置 Actions**。Runner 自动检出源码，兼容 `actions/checkout`、`actions/setup-node`、`actions/setup-go`、`actions/setup-python`、`actions/setup-java`、`actions/cache`、`actions/upload-artifact` 和 `actions/download-artifact`。使用 `名称@版本` 格式。第三方 Action 和作业级 `if` 会报错。
- **扫描门槛**。CI 可上传依赖漏洞和静态扫描报告。合并队列可要求指定作业的所有变体通过并提交完整、零发现的报告。[扫描报告 API](api-04.md#扫描报告)
- **部署**。用 `environment` 指定环境。人工审批和发布期间独占环境，同一流水线的同环境作业串行运行，其他流水线冲突时失败。管理员可从部署页重新执行原提交的单个独立部署作业，仍按当前分支与审批规则执行。依赖其他作业、矩阵任务和 PR 验证不能单独重部署。页面已过期时先刷新。重新执行不保证产出相同制品。

在部署作业中执行 `forge deploy --apply ./publish --rollback ./restore --health-url https://app.example.com/ready --expect-status ready --timeout 60 --hook-timeout 300`。两个程序分别限时 300 秒，每次就绪检查限时 60 秒。作业总时限应覆盖发布、回滚和两次探测。制品模式下需额外预留一次探测时限。发布前，CLI 会确认线上服务已就绪且返回的 `sha256` 与 `--previous-sha256` 一致。核对失败时发布和回滚程序均不会执行。就绪检查接受 HTTP 200 或 204，拒绝 HTML 和跳转。指定 `--expect-status` 时还须返回对应的 JSON `status`。发布失败或超时后执行幂等回滚并重新探测，原作业仍失败。

无人值守发布建议同时传入 `--artifact`、`--sha256`、`--previous-artifact` 和 `--previous-sha256`。从已验签的清单取两份摘要，预留两份制品的临时磁盘空间。CLI 在执行前流式校验并暂存两份制品。每个程序通过 `FORGE_DEPLOY_ARTIFACT` 和 `FORGE_DEPLOY_SHA256` 读取对应文件与摘要，须在退出前完成安装。就绪接口必须返回运行中制品的十六进制小写 `sha256`。数据库变更仍需独立的恢复方案。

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

工作目录应固定、私有，并可由 Runner 进程写入。默认使用 Docker 串行执行。Docker 和 Kubernetes 模式可用 `--concurrency N` 设置每进程的并发作业上限（1–64），按可用内存和 CPU 配置。Docker 由 Runner 管理员通过 `FORGED_RUNNER_DOCKER_CPU_MILLIS` 和 `FORGED_RUNNER_DOCKER_MEMORY_MIB` 限制每个作业的 CPU 和内存，默认 2000 毫核、2048 MiB。主容器与服务容器均分作业预算，向下取整。每个容器至少需要 10 毫核和 6 MiB，预算不足时拒绝启动。带数据库等服务的作业应按容器数和单容器峰值设置预算。作业独享工作区和容器，同一宿主机只运行同一信任域的任务。Shell 和 `--once` 仅允许串行。多个进程使用各自的工作目录和凭据。系统支持实例级、组织级和仓库级 Runner，领单按范围和作业标签匹配。[Runner API](api-04.md#ci-与-runner)

### 跨平台执行器

先更新 Forge 服务端，再注册专用的 Runner。注册标签和工作流的 `runs-on` 都要包含 `self-hosted`、执行器、系统和架构。每种目标使用独立的凭据和工作目录。工具链标签由管理员按实际镜像填写。工作流不能指定 SSH 地址、虚拟机模板、`image` 或 `services`。

| 执行器 | 注册标签示例 | 运行位置 |
|---|---|---|
| `shell` | `self-hosted,shell,linux,amd64` | CI 机非 root 服务账号，自动识别本机系统与架构 |
| `ssh` | `self-hosted,ssh,windows,amd64` | Linux Runner 通过 OpenSSH 调用 Windows 宿主机 |
| `cocoon` | `self-hosted,cocoon,windows,amd64` | Linux KVM 节点从快照克隆虚拟机，用 vsock 执行 |
| `cocoon` | `self-hosted,cocoon,macos,amd64` | 独立 cocoon-macos 引擎，从关机模板克隆，经 SSH 执行 |

Shell 和 SSH 只接受仓库级 Runner。设置 `FORGED_RUNNER_TRUSTED_REPO_ID` 匹配注册仓库，串行执行。仅开放默认分支的 push，要求精确同名保护规则、强制 PR、至少一次审批、禁止强推和删除。请使用专用低权限账号，作业能访问该账号有权读取的资源。PR 和合并队列应使用隔离执行器。

例如在 CI 机上注册 Windows SSH 目标，沿用上面的注册请求，将标签改为 `["self-hosted","ssh","windows","amd64"]`。先在 Runner 账号的 SSH 配置中设置别名、用户、密钥和已核验的主机公钥。Windows 需启用 OpenSSH，安装 PowerShell 7.4+、tar.exe 和构建工具，并允许该账号写入 `C:/ForgeJobs`。

```bash
FORGED_RUNNER_TRUSTED_REPO_ID=42 FORGED_RUNNER_SSH_HOST=ci-windows \
FORGED_RUNNER_OS=windows FORGED_RUNNER_ARCH=amd64 \
./forged-runner --executor ssh --server "$FORGED" --token-file ./runner.token \
  --work-dir /var/lib/forged-runner/windows --job-api-url "$JOB_API"
```

```yaml
on:
  push:
    branches: [main]
jobs:
  windows:
    runs-on: [self-hosted, ssh, windows, amd64]
    steps:
      - run: dotnet build -c Release
        shell: pwsh
```

`JOB_API` 是执行环境能访问的 Forge 地址，用于上传下载制品。远程 Windows 默认用 `pwsh`，Linux 和 macOS 用 `sh` 或 `bash`。源码已检出，支持 LFS 选择、缓存、制品和日志脱敏。新执行器的 `setup-*` 校验已装工具和指定的数字版本，工具链随模板维护。

#### Cocoon 依赖和容量

[Cocoon 服务](../resources/systemd/forged-runner@cocoon.service) 使用独立账号 `forge-vm`、KVM、systemd 254+ 的 CPU 委派和独立挂载卷。每个实例 `forged-runner@名称.service` 从 `/etc/forged-runner/credentials/名称` 读取凭据，在 `/etc/forged-runner/名称.env` 中配置以下变量。按模板实际规格填写，两个并发槽位由所有实例共享。仓库自举见 [部署指南](deploy-01.md#用-forge-构建-forge)。

```ini
FORGED_RUNNER_OS=linux
FORGED_RUNNER_TEMPLATE=forge-debian13
FORGED_RUNNER_VM_CPUS=2
FORGED_RUNNER_VM_MEMORY_MIB=2048
FORGED_RUNNER_VM_DISK_MIB=10240
```

从本仓库推送 `git push forge HEAD:refs/heads/ci/cocoon` 可触发[虚拟机验收](../.forge/workflows/cocoon.yaml)。两个作业依次校验提交、作业内状态保留和新克隆的文件隔离。该分支不触发部署。

在 Linux CI 节点准备 Git、GNU Make、Rust、满足上游 go.mod 要求的 Go 工具链和 KVM。[依赖构建](../deps/cocoon/Makefile) 每次从 GitHub 获取对应仓库默认分支的最新提交，复用 Git 对象和 Go 缓存。拉取失败会停止构建。成功后可在 `deps/cocoon/.cache/bin/*.rev` 查看实际使用的提交。默认 Forge 构建不需要 Go。仅在专用构建机执行以下步骤。

```bash
make runner-cocoon
sudo make -C deps/cocoon install
cocoon-check
```

按 [Cocoon 宿主要求](https://github.com/cocoonstack/cocoon/blob/HEAD/docs/install.md) 准备虚拟化引擎、固件和网络。将 `/usr/local/lib/forge/guest` 中对应的 Agent 装到客户机并启动，确认有 vsock、tar、构建工具和到 Forge 的网络，再保存干净快照。快照应安排克隆后的网络和时间同步。Runner 账号需要对专用 Cocoon 实例的操作权限。模板中不要保留密钥或登录会话。

```bash
FORGED_RUNNER_OS=windows FORGED_RUNNER_ARCH=amd64 \
FORGED_RUNNER_TEMPLATE=win-build FORGED_RUNNER_VM_POOL=/var/lib/forged-runner/pool \
./forged-runner --executor cocoon --server "$FORGED" --token-file ./vm.token \
  --work-dir /var/lib/forged-runner/vm --job-api-url "$JOB_API"
```

工作流将上例的 `ssh` 换成 `cocoon`。Linux 快照使用 `FORGED_RUNNER_OS=linux` 和对应标签。macOS 仅在符合许可的 x86_64 Linux/KVM 节点另行使用 `make runner-cocoon-macos` 和 `sudo make -C deps/cocoon install-macos`，按 [上游要求](https://github.com/cocoonstack/cocoon-macos/blob/HEAD/docs/install.md) 准备固件、QEMU 和关机模板。设置 `FORGED_RUNNER_OS=macos`、`FORGED_RUNNER_SSH_HOST` 及专用的 `FORGED_RUNNER_MACOS_PORT`，主机固定为回环地址，须预先核验 SSH 主机公钥。此模式串行执行。

使用 `forge-windows`、`forge-macos` 标签注册专用 Runner，手动触发验收工作流或推送 `ci/windows`、`ci/macos` 分支。Windows Agent 需要 PowerShell 7.4+ 和 `tar.exe`。macOS 模板需安装完整 Xcode、iOS 和模拟器 SDK，完成首次初始化。构建前用干净克隆验证，切换时更新 `FORGED_RUNNER_TEMPLATE` 并重启对应服务。保留旧模板和配置供回滚，签名私钥不得写入模板。

两份工作流核验检出提交、跨步骤工作区和制品上传。Cocoon Windows 和 macOS 作业通过 `actions/upload-artifact@v4` 指定检出目录内的单个文件或目录。Runner 经虚拟机通道接收压缩包，使用当前作业令牌上传，单包上限 512 MiB。离线模板须预置构建依赖。

同机虚拟机 Runner 共用服务账号和私有目录 `FORGED_RUNNER_VM_POOL`，目录须与虚拟磁盘同卷。池内统一设置槽位数 `FORGED_RUNNER_VM_SLOTS`（默认 1）和总 CPU 预算 `FORGED_RUNNER_VM_POOL_CPUS`（默认取进程可用并行度）。总预算不得超过 CPU 亲和性范围。每个服务仍受自身 CPU 配额和 `--concurrency` 限制。

每台虚拟机使用 `FORGED_RUNNER_VM_CPUS`（默认 4）和 `FORGED_RUNNER_VM_MEMORY_MIB`（默认 8192）。macOS 克隆按这两个值启动，Windows 和 Linux 必须按快照实际规格填写。调度同时检查宿主总内存和当前可用内存，扣除 `FORGED_RUNNER_VM_RESERVE_MIB`（默认 4096）后才可接单。为虚拟化开销及其他服务留足空间。

磁盘默认按 `FORGED_RUNNER_VM_DISK_MIB`（默认 20480）预留。已确认写时复制的模板可用 `FORGED_RUNNER_VM_OVERLAY_MIB` 设置每个作业的预计新增占用，涵盖工作区、缓存和构建输出。用 `FORGED_RUNNER_VM_DISK_RESERVE_MIB`（默认 0）保留池内空闲空间。两项均以 MiB 计，只影响接单判断，不限制运行中写入。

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

相对路径从仓库根目录解析，`~/` 指作业的独立 home。缓存先查当前分支，再查默认分支。精确命中时 `steps.cargo-cache.outputs.cache-hit` 为 `true`，否则在作业成功后保存新键。独立 Runner 可在后台写入缓存，紧随其后的作业可能尚未命中。需要交给下游作业的文件应使用制品。推送、手动和定时的分支作业可用缓存，PR、合并队列和标签作业跳过缓存。

Kubernetes 缓存还需镜像提供 `uname -m`。Runner 从 Pod 读取执行架构，按实时工作区计算 `hashFiles`，在删除 Pod 前仅取回声明的缓存路径。每次快照最多 10 万个归档条目、1 GiB 内容，单个压缩缓存最多 512 MiB。缓存传输失败时跳过该次缓存。

## 构建产物与版本发布

1. 在仓库「构建产物」按分支、Tag、提交前缀或 Runner 的平台和架构标签筛选。点击名称下载原包，点击 `.sig` 下载配对的签名。作业链接可追溯构建日志。SHA-256 对应压缩包，签名覆盖包内 `SHA256SUMS`。旧包首次核验时计算摘要。
2. 受信 Runner 在指定仓库的 main 推送中为 `actions/upload-artifact@v4` 的 `sign: 'true'` 签名。上传目录须包含写有完整提交号的 `COMMIT` 和覆盖它及所有其他普通文件的 `SHA256SUMS`，清单不列自己。使用 UTF-8 相对路径、两空格分隔和小写十六进制摘要。示例见 [Web 构建](../.forge/workflows/web.yaml)。[公钥配置](deploy-01.md#用-forge-构建-forge) 仅验证 Forge 构建来源，应用的代码签名由构建步骤完成。
3. 推送 Git 标签后，在「版本发布 → 新建发布」选择同一提交的已签名制品，最多 16 个，名称不能重复。已有版本可用「编辑」追加制品，已关联的签名包不能同名覆盖。发布页直接下载原包和签名。普通手动附件独立列出。
4. 管理员可在「版本发布」填写必需制品名，开启 Tag 自动发布。仅处理开启后新推送的 `v` 前缀语义版本，等待同一提交的 main 构建成功且全部验签通过，最长 24 小时。主版本为 0 或带预发布标识时标为预发布。修改或关闭规则会取消尚未完成的请求，已有版本不会被覆盖。
5. 管理员在「部署」选择签名制品，受限环境要求匹配指定分支当前提交。在历史记录选择「回滚到此制品」可复用同环境曾成功部署的包。两种操作都重新验签并执行当前审批规则，须接入[部署执行器](api-04.md#制品和部署)。发布和部署记录引用期间，清理任务保留原包与签名。

## 包仓库

「版本发布」和「构建产物」中的压缩包不会自动成为容器镜像。通过「容器镜像」查看同名 OCI 包。推送后可按标签查看版本，部署建议复制带 `@sha256:` 摘要的拉取命令。

在「包仓库 → 注册令牌」填写镜像路径（如 `acme/myimage`），为部署节点选「读取」，为发布端选「读取与推送」。留空路径会授权账号可访问的全部包。令牌只展示一次。组织所有者和管理员可发布组织包，组织成员可拉取私有组织包。

先将令牌放入 `FORGED_REGISTRY_TOKEN` 环境变量，并替换下例的主机名、用户和命名空间。

```bash
printf '%s' "$FORGED_REGISTRY_TOKEN" | docker login forge.example.com -u alice --password-stdin
docker tag myimage forge.example.com/acme/myimage:v1
docker push forge.example.com/acme/myimage:v1
docker pull forge.example.com/acme/myimage:v1
```

- **npm**。对 `@acme/library`，在 `.npmrc` 设置 `@acme:registry=https://forge.example.com/api/registry/npm/` 和 `//forge.example.com/api/registry/npm/:_authToken=${FORGED_REGISTRY_TOKEN}`，再运行 `npm publish`。
- **Maven**。在 POM 的 `distributionManagement` 指向 `https://forge.example.com/api/registry/maven/acme/`。在 `settings.xml` 用同一仓库 ID 配置用户名和令牌，再运行 `mvn deploy`。
- **PyPI**。设置 `TWINE_USERNAME` 和 `TWINE_PASSWORD` 后运行 `twine upload --repository-url https://forge.example.com/api/registry/pypi/acme/ dist/*`。个人发布用 `/api/registry/pypi/`，组织安装索引用 `/api/registry/pypi/simple/acme/`。

## 游戏素材与 Git LFS

在素材首次提交前安装 Git LFS，并在仓库根目录登记需要单独存储的二进制文件类型。以下示例适用于 Unreal 资源和美术源文件。

```bash
git lfs install
git lfs track "*.uasset" "*.umap" "*.psd" "*.fbx"
git add .gitattributes
git commit -m "Track binary assets with Git LFS"
```

再按常规流程提交素材，用 `git lfs ls-files` 核对跟踪结果。已有历史中的二进制内容不会自动迁移。单个对象上限为 5 GiB。服务端校验 SHA-256，同一仓库中已存储的相同对象会跳过上传。上传接收阶段最多 2 小时，连续 60 秒未收到数据会超时。反向代理也要允许相应的请求大小和传输时长。

只需部分素材时，可在克隆时跳过自动下载，再按路径拉取。以下命令只取指定分支最近的一次提交，初始工作区只展开顶层文件。`--sparse` 控制工作区范围，历史深度由 `--depth` 控制。后续 Git 命令使用本机 Git 凭据。

```bash
forge repo clone acme/game --branch main --depth 1 --sparse --skip-lfs
cd game
GIT_LFS_SKIP_SMUDGE=1 git sparse-checkout set Content/Characters
git lfs pull --include="Content/Characters/**"
```

下载中断时重新运行同一条拉取命令。保留了部分文件的客户端可用 HTTP Range 从断点继续读取，本地存储和 S3 均支持单段请求。

## 存储与协作

- 顶层组织与子组共用 Git、LFS、附件、制品、缓存和包的存储配额。配额不足或误删仓库时联系管理员，在配额页或回收站处理。[运维](operate-02.md)
- 在「设置 → 推送镜像」可同步分支和标签到站点允许的 HTTPS 目标。Git LFS、发布附件、包和 CI 制品有各自的存储与备份流程。
- 用 Issue 跟踪问题，用 Watch 订阅仓库动态。订阅设置可在「账户 → 通知偏好」调整。实例启用 AI 后，可在 PR 和流水线页发起评审或失败诊断。
