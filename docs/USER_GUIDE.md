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

页面里点「**创建 README 并初始化**」,自动建一个空 commit + README。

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

合并按钮旁有下拉切换。也可以开启「流水线通过后自动合并」,源分支有新 push 时自动取消。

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

支持 `if:` 条件:

```yaml
- name: only-on-push
  if: github.event_name == 'push'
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

其它常用能力:

- 原生路径 `.forge/workflow.yaml` 优先于 `.github/workflows/*.yml`。
- job 级 `timeout-minutes:`(默认 60,上限 24h)、`needs:` 依赖、`services:` sidecar 容器(Docker 模式)。
- `when: manual` 的 job 会暂停,在流水线页点「触发」后继续;`environment:` 会生成部署记录并支持审批门。
- `runs-on: [self-hosted, linux]` 的 job 派发给已注册的外部 runner。
- 失败的 job 可一键 AI 诊断(管理员开启 `FORGED_AI_AUTO_DIAGNOSE_FAILURES` 后自动诊断)。

---

## 7. 包仓库(Docker / npm / Maven / PyPI)

forged **每个用户**有自己的命名空间。先在 **设置(账号)→ Packages → 新建注册令牌** 创建一个 token(只显示一次,立刻保存)。

### Docker

```bash
docker login your-forge.example.com -u alice -p fpr_xxx
docker tag myimage your-forge.example.com/alice/myimage:v1
docker push your-forge.example.com/alice/myimage:v1
docker pull your-forge.example.com/alice/myimage:v1
```

### npm

```bash
# 写到 .npmrc
echo "//your-forge.example.com/api/registry/npm/:_authToken=fpr_xxx" >> ~/.npmrc

# package.json publishConfig:
# "publishConfig": { "registry": "https://your-forge.example.com/api/registry/npm/alice/" }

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
