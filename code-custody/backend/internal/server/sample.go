package server

import (
	"time"

	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/ai"
	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/gitlab"
	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/insights"
)

// Canned data for /api/insights/sample. Every value is fictional but
// representative of what a real 50-dev customer would see — the UI must look
// good against this without an LLM key or a GitLab token.

var sampleProject = &gitlab.Project{
	ID:          12345,
	PathWithNs:  "acme/payments-api",
	Name:        "payments-api",
	WebURL:      "https://gitlab.example.com/acme/payments-api",
	DefaultRef:  "main",
	Description: "支付域核心 API,Go + PostgreSQL",
}

var sampleCIFailureCard = insights.CIFailureCard{
	Status:        "ok",
	LookbackDays:  90,
	TotalFailures: 47,
	JobHistogram: []insights.KeyVal{
		{Key: "test:integration", Value: 28},
		{Key: "test:unit", Value: 11},
		{Key: "build", Value: 5},
		{Key: "lint", Value: 3},
	},
	Latest: &gitlab.FailedPipeline{
		ID:        2387412,
		Ref:       "feature/refund-webhook",
		SHA:       "9f3c1a8e",
		WebURL:    "https://gitlab.example.com/acme/payments-api/-/pipelines/2387412",
		CreatedAt: time.Now().Add(-2 * time.Hour),
		FailedJobs: []gitlab.FailedJob{
			{
				ID: 9912, Name: "test:integration", Stage: "test",
				WebURL:    "https://gitlab.example.com/acme/payments-api/-/jobs/9912",
				TraceTail: "FAIL: TestRefundWebhook_ConcurrentRetry (12.43s)\n    refund_test.go:217: race detected during concurrent webhook delivery\n=== Tests passed: 184/185\nDONE 1 tests, 1 failure in 12.512s",
			},
		},
	},
	AI: &ai.CIFailureResponse{
		Headline:       "过去 90 天 CI 失败 47 次,60% 集中在 test:integration 的并发竞态",
		DominantSignal: "race-condition",
		RootCause:      "`TestRefundWebhook_ConcurrentRetry` 在并发投递重试时出现 race。日志显示 `refund_test.go:217` 触发数据竞争,问题在于 `webhookDispatcher.retries` 被多个 goroutine 同时读写,缺少互斥锁保护。这是过去 90 天该 job 失败的主要模式。",
		FixPRDraft: ai.PRDraftDoc{
			Title:  "fix(webhook): 用 sync.Mutex 保护 retries map 防止 race",
			Branch: "fix/webhook-retries-race",
			Description: "## 问题\n\n`TestRefundWebhook_ConcurrentRetry` 在 CI 上间歇性失败,`go test -race` 报告 `webhookDispatcher.retries` 存在 data race。\n\n## 修复\n\n- 给 `retries` 字段加 `sync.Mutex`\n- 把 `Increment` / `Get` / `Reset` 三个方法改为通过锁访问\n- 测试中改用 `dispatcher.WithMutex()` 构造器\n\n## 验证\n\n本地 `go test -race -count=20 ./webhook/...` 全过。",
			Diff: "diff --git a/webhook/dispatcher.go b/webhook/dispatcher.go\n@@ -12,6 +12,7 @@ type Dispatcher struct {\n     client  *http.Client\n+    mu      sync.Mutex\n     retries map[string]int\n }\n@@ -34,7 +35,9 @@ func (d *Dispatcher) Increment(id string) int {\n+    d.mu.Lock()\n+    defer d.mu.Unlock()\n     d.retries[id]++\n     return d.retries[id]\n }",
		},
	},
}

var sampleBlockedPRCard = insights.BlockedPRCard{
	Status: "ok",
	MR: &gitlab.BlockedMR{
		IID:            312,
		Title:          "feat(billing): 接入新版发票服务并迁移历史数据",
		WebURL:         "https://gitlab.example.com/acme/payments-api/-/merge_requests/312",
		Author:         "li.wei",
		AssigneeNames:  []string{"zhang.tao", "chen.ming"},
		CreatedAt:      time.Now().Add(-21 * 24 * time.Hour),
		UpdatedAt:      time.Now().Add(-3 * 24 * time.Hour),
		DaysOpen:       21,
		Description:    "## 背景\n\n旧版发票服务已下线,需要迁移过去 18 个月的发票数据并接入新版 API。\n\n## 改动\n\n- billing/invoice_v2.go: 新增 V2 客户端\n- migrations/0042_invoice_backfill.sql: 历史数据迁移\n- 调用方改造\n\n## 风险\n\n迁移涉及 ~40 万条历史发票,需要分批跑。",
		SourceBranch:   "feat/invoice-v2-migration",
		TargetBranch:   "main",
		ChangesSummary: "+847 / -312 across 23 files",
		FilesChanged: []string{
			"billing/invoice_v2.go", "billing/invoice_v2_test.go",
			"migrations/0042_invoice_backfill.sql", "billing/legacy_adapter.go",
			"webhook/handlers.go", "internal/api/invoice.go",
		},
	},
	AI: &ai.BlockedPRResponse{
		Headline:       "MR !312 卡 21 天 — 等 zhang.tao 走 review,已经过了 3 个工作日",
		ReviewComment:  "MR 已经卡了 21 天,主要风险点要先处理:\n\n1. **迁移脚本 `0042_invoice_backfill.sql`** 一次性跑 40 万条历史数据,生产环境会锁表 —— 建议拆成分批 + 加 `LIMIT 5000` 循环。\n2. **`billing/legacy_adapter.go`** 没看到对旧版超时的兜底,新旧切换期间 timeout 会让用户看到错误页。建议增加 fallback 到旧版 + 30s 超时。\n3. 新增 23 个文件,但只有 `invoice_v2_test.go` 一份测试。covered cases ≈ 30%,迁移正确性需要更多测试,尤其是字段映射的边界情况。\n\n建议先解决 1、2,3 可以另起 PR 跟进。",
		DingTalkDraft:  "@张涛 li.wei 的 !312 已经在你这卡了 21 天,主要风险点我已经在 MR 留了 review 意见(分批迁移 + 超时兜底)。明天能不能优先看下,这个 PR 阻塞了 Q2 发票合规。需要的话我们下午一起过一遍?",
		NextActionHint: "把 review 评论同步到 MR,在群里 @ 张涛 + 抄送 li.wei,排进明天上午会议。",
	},
}

var sampleRiskFilesCard = insights.RiskFilesCard{
	Status:       "ok",
	LookbackDays: 90,
	TopFiles: []gitlab.FileChurn{
		{Path: "billing/invoice_v2.go", CommitCount: 47, HasTestPair: true, LastModified: time.Now().Add(-2 * 24 * time.Hour)},
		{Path: "auth/middleware.go", CommitCount: 34, HasTestPair: false, LastModified: time.Now().Add(-5 * 24 * time.Hour)},
		{Path: "webhook/dispatcher.go", CommitCount: 29, HasTestPair: true, LastModified: time.Now().Add(-1 * 24 * time.Hour)},
		{Path: "internal/api/refund.go", CommitCount: 22, HasTestPair: false, LastModified: time.Now().Add(-7 * 24 * time.Hour)},
		{Path: "migrations/schema.sql", CommitCount: 18, HasTestPair: false, LastModified: time.Now().Add(-3 * 24 * time.Hour)},
	},
	AI: &ai.RiskFilesResponse{
		Headline: "过去 90 天高 churn + 无测试组合,3 个文件该立刻补测试",
		Picks: []ai.RiskFileVerdict{
			{
				Path:               "auth/middleware.go",
				WhyRisky:           "90 天内被改了 34 次但没有对应的测试文件。鉴权是安全关键路径,改动这么频繁却没回归保障,任何一次改动都可能引入未捕获的鉴权 bypass。",
				RefactorSuggestion: "**立刻补 `auth/middleware_test.go`**,至少覆盖:JWT 过期、签名错误、role 越权、context 无 user 这四类。然后把中间件拆成 `parseToken` + `enforcePolicy` 两个纯函数,各自加单测,主流程改成 orchestration。",
			},
			{
				Path:               "internal/api/refund.go",
				WhyRisky:           "退款是钱直接出去的链路,90 天 22 次改动 + 无配对测试 = 高金融风险。一次 bug 就是真实赔付。",
				RefactorSuggestion: "把幂等 key 校验、金额上限、风控调用三块抽出来当独立函数,每块写表驱动单测。再加一个 integration test 跑完整 happy path + 一个 invariant test 跑 N=1000 随机金额验证幂等。",
			},
			{
				Path:               "migrations/schema.sql",
				WhyRisky:           "schema 90 天改了 18 次说明 schema 还没稳。没有 migration 测试意味着回滚一次出错就是整库灾难。",
				RefactorSuggestion: "引入 `sqlfluff` + 在 CI 里跑 `migrate up && migrate down && diff`,确保每个迁移脚本可逆。短期内冻结 schema 改动,把高频改动归档成 `variant table` 模式。",
			},
		},
	},
}
