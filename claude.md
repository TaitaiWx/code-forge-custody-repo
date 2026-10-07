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

1. **SAML ACS 完整往返**：metadata 阶段已测，登录回调流没跑通端到端
2. **Litestream HA**：只测了 `file://` backend，S3/SFTP 没验证
3. **Postgres 支持**：`store/dialect` 脚手架已落地，但 31 个 store 文件还硬编码 SQLite 语法（这是规划的 Phase 2 — 30-200 人团队 SQLite WAL 完全够用）
4. **代码内还有 1.6% 的 cmd/forged 覆盖率**（subprocess fork，通过 -cover 工具能测到 33.4%）
