# 规则

## 开发规范

1. 禁止随意创建 md 文档

### 前端

1. 必须用 TS 开发，禁止出现 any 类型
2. 样式禁止用单边 border 的设计 

## 项目要求

1. 这不是开源项目，是私人的企业项目，目前不需要任何的 LICENSE


## 尚且需要完善的内容

1. 看下 code-forge-custody-repo 这个项目，和gitlab或者 github 相比有什么差距
2. github/gitlab 是用 SQLite 实现的？这肯定不对吧？
3. 要实际实现功能，支持 PR 审阅，流水线等等，要求是和业界现在成熟的设计要一样
4. 我要的就是开箱即用，直接部署使用，实现AI-native + 30-200 人团队 + 单二进制开箱即用；现在是对公司内用户，未来可能会提供 SaaS 服务，但现在不会
5. 展开讲解和说明下，然后进行实现和优化


1. 还有什么没实现？现在 code-forge 能直接使用了吗？

还没实现 / 限制

1. **远程 Runner 客户端**：服务端 runner 注册/领取/心跳/日志 API 已有，但没有独立 runner 程序，CI 只能在 forged 本机执行
2. **受保护 Tag、推送镜像（push mirror）、Merge Queue、按路径/组的审批规则、WebAuthn/Passkey** 未实现
3. **安全扫描**：Secret 扫描、依赖漏洞扫描、SAST 未实现
4. **SSO 账号绑定入口**：OIDC 未验证邮箱冲突时提示"去账户设置绑定"，但账户设置里还没有绑定外部身份的入口
5. **Postgres 模式的限制**：`forged replicate`（Litestream）只支持 SQLite；无 SQLite → Postgres 自动迁移工具；`internal/http` 测试只在 SQLite 上跑
6. **Litestream**：S3/SFTP 只用 fake server 验证过，未在真实 AWS S3 / NAS 上验证；生成的配置要求 Litestream ≥ 0.5
7. **SAML 防重放状态在内存**：重启会让进行中的登录失效（单实例部署可接受）
