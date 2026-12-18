---
name: forge
description: 使用自托管 Forge 配置仓库、提交 PR、管理 Git LFS 素材、排查 Runner 和流水线、核对部署版本。适用于 forge CLI、.forge 工作流和 Forge 与 GitHub 双远端同步。
---

# 使用 Forge

先用 `git status -sb`、`git remote` 和 `git remote get-url --push --all origin` 确认工作区、实例和推送范围。输出中隐藏 URL 凭据。下文的 `$repo` 取自 Forge 克隆地址，去掉 `.git`，保留子组，例如 `acme/game`。

## 连接与建仓

- 用户 CLI 是 `forge`。在源码根目录用 `make forge` 生成 `./forge`。用 `forge auth login --host "$url" --user "$user"` 交互输入个人令牌，再用 `forge auth whoami` 确认账号。不要把令牌写入命令、Git URL 或工作流。
- 在工作台创建仓库。新项目可初始化 README，用 `forge repo clone "$repo" --ssh` 克隆。已有项目选择空仓库，在本地用 `git remote add forge "$clone_url"` 添加远端。SSH 需先登记公钥并核对主机指纹，HTTPS 使用用户名和个人令牌。

## 分支与评审

1. 从目标分支创建工作分支。确认差异、提交范围和目标远端，获准推送后用 `git push -u "$remote" "HEAD:refs/heads/$branch"`。多地址远端会逐个推送，可能只有部分成功。
2. 用 `forge pr list "$repo"` 查重，再用 `forge pr create "$repo" --head "$branch" --base "$base" --title "$title"` 创建 PR。查看详情和检查结果用 `forge pr view "$repo" "$pr"`、`forge pr checks "$repo" "$pr"`。
3. 用 `forge pr queue list "$repo"` 查分支策略。获准合并且要求排队时，执行 `forge pr queue add "$repo" "$pr"`，用 `forge pr queue list "$repo" --branch "$base"` 跟踪。队列从目标分支读取验证工作流。源分支更新后重新确认候选提交。失败时检查作业原因，保留分支保护。

## CI 与素材

- 原生配置放在 `.forge/workflow.yaml` 或 `.forge/workflows/*.yaml`。核对事件、分支、路径过滤和 Runner 标签。手动运行需声明 `workflow_dispatch`，执行 `forge ci run "$repo" --branch "$branch"`。
- 用 `forge ci status "$repo" --ref "$sha"` 查流水线，`forge ci jobs "$repo" "$pipeline"` 查作业，`forge ci logs "$repo" "$job" --follow` 看日志。历史日志可用 `--search error`。等待 Runner 时检查在线状态、标签、并发和配额。用 `forge ci artifacts "$repo" "$pipeline"` 查制品，下载使用制品 ID。
- 大型仓库用 `forge repo clone "$repo" --sparse --skip-lfs`。在克隆目录用 `GIT_LFS_SKIP_SMUDGE=1 git sparse-checkout set Content` 和 `git lfs pull --include="Content/**"` 控制范围。编辑独占素材先 `git lfs lock "$path"`，推送成功后 `git lfs unlock "$path"`。独立 Runner 作业用 `lfs: ["Content/**"]` 按需下载。

## 本仓库自举发布

当任务要求同步两个 main 时，先核对 Forge 与 GitHub 分支历史。通过 Forge 合并队列后获取实际合并提交，确认包含预期变更，再将该提交快进到 GitHub。遇到分叉先查明差异，不强推。逐端执行 `git ls-remote "$remote" refs/heads/main`，多推送地址的 `origin` 只查询其读取地址。

分别报告远端 SHA、工作流结果和运行版本。核对服务端 `/api/health` 的 `version`、Web 当前目录、宿主 Agent 与各 Runner 的实际版本。数据库迁移或宿主程序切换按维护授权执行，先核对备份和回滚路径。详见 [部署](../../../docs/deploy-01.md)、[操作指南](../../../docs/user-guide-03.md) 和 [运维](../../../docs/operate-02.md)。
