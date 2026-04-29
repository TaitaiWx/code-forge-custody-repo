import type { CIFailureCard, BlockedPRCard, RiskFilesCard } from "./api";
import { Md } from "./Md";
import { CopyButton } from "./Copy";

function Shell({
  title,
  badge,
  children,
}: {
  title: string;
  badge?: string;
  children: React.ReactNode;
}) {
  return (
    <article className="rounded-xl border border-zinc-200 dark:border-zinc-800 bg-white dark:bg-zinc-900/40 shadow-sm overflow-hidden flex flex-col">
      <header className="px-5 pt-4 pb-3 border-b border-zinc-200/60 dark:border-zinc-800 flex items-center justify-between">
        <h3 className="text-sm font-semibold tracking-tight">{title}</h3>
        {badge && (
          <span className="text-[10px] uppercase tracking-widest text-zinc-500 bg-zinc-100 dark:bg-zinc-800 rounded px-1.5 py-0.5">
            {badge}
          </span>
        )}
      </header>
      <div className="px-5 py-4 text-sm leading-relaxed flex-1">{children}</div>
    </article>
  );
}

function Headline({ children }: { children: React.ReactNode }) {
  return (
    <p className="text-base font-medium text-zinc-900 dark:text-zinc-100 mb-3 leading-snug">
      {children}
    </p>
  );
}

function Section({
  label,
  copy,
  children,
}: {
  label: string;
  copy?: string;
  children: React.ReactNode;
}) {
  return (
    <div className="mt-3">
      <div className="flex items-center justify-between mb-1">
        <div className="text-[10px] uppercase tracking-widest text-zinc-500 font-medium">
          {label}
        </div>
        {copy && <CopyButton text={copy} />}
      </div>
      <div className="text-zinc-700 dark:text-zinc-300 text-[13px]">{children}</div>
    </div>
  );
}

function ErrorBox({ msg }: { msg: string }) {
  return (
    <div className="text-[12px] text-red-600 dark:text-red-400 font-mono whitespace-pre-wrap">
      {msg}
    </div>
  );
}

function Empty({ msg }: { msg: string }) {
  return <div className="text-[13px] text-zinc-500 italic">{msg}</div>;
}

// --- CI ---------------------------------------------------------------------

export function CardCIFailure({ card }: { card: CIFailureCard }) {
  if (card.status === "error") {
    return (
      <Shell title="CI 失败诊断" badge="error">
        <ErrorBox msg={card.error || "unknown"} />
      </Shell>
    );
  }
  if (card.status === "empty" || card.total_failures === 0) {
    return (
      <Shell title="CI 失败诊断" badge="healthy">
        <Empty msg={`过去 ${card.lookback_days} 天没有 CI 失败 — 流水线很健康。`} />
      </Shell>
    );
  }

  const ai = card.ai;
  const top = (card.job_histogram ?? []).slice(0, 3);
  const pr = ai?.fix_pr_draft;

  return (
    <Shell title="CI 失败诊断" badge={ai?.dominant_signal}>
      <Headline>{ai?.headline ?? `过去 ${card.lookback_days} 天 CI 失败 ${card.total_failures} 次`}</Headline>

      {ai?.root_cause && (
        <Section label="根因">
          <Md>{ai.root_cause}</Md>
        </Section>
      )}

      {top.length > 0 && (
        <Section label="高频失败 Job">
          <ul className="space-y-1">
            {top.map((kv) => (
              <li key={kv.key} className="flex items-center gap-2 font-mono text-[12px]">
                <span className="text-zinc-500">{kv.value}×</span>
                <span>{kv.key}</span>
              </li>
            ))}
          </ul>
        </Section>
      )}

      {pr?.title && (
        <Section label="修复 PR 草稿">
          <div className="flex items-start justify-between gap-2 mb-1">
            <div className="font-medium text-[13px] flex-1">{pr.title}</div>
            <CopyButton text={pr.title} label="复制标题" />
          </div>
          {pr.branch && (
            <div className="flex items-center gap-2 text-[11px] font-mono text-zinc-500 mb-2">
              <span>⌥ {pr.branch}</span>
              <CopyButton text={pr.branch} label="branch" />
            </div>
          )}
          {pr.description && (
            <div className="mt-2">
              <div className="flex items-center justify-between mb-1">
                <span className="text-[10px] uppercase tracking-widest text-zinc-500">描述</span>
                <CopyButton text={pr.description} label="复制描述" />
              </div>
              <Md>{pr.description}</Md>
            </div>
          )}
          {pr.diff && (
            <div className="mt-2">
              <div className="flex items-center justify-between mb-1">
                <span className="text-[10px] uppercase tracking-widest text-zinc-500">Diff</span>
                <CopyButton text={pr.diff} label="复制 diff" />
              </div>
              <Md>{"```diff\n" + pr.diff + "\n```"}</Md>
            </div>
          )}
        </Section>
      )}

      {card.latest?.web_url && (
        <a
          href={card.latest.web_url}
          target="_blank"
          rel="noreferrer"
          className="mt-4 inline-block text-[11px] underline underline-offset-2 text-zinc-500 hover:text-zinc-700 dark:hover:text-zinc-300"
        >
          查看最近一次失败 ↗
        </a>
      )}
    </Shell>
  );
}

// --- PR ---------------------------------------------------------------------

export function CardBlockedPR({ card }: { card: BlockedPRCard }) {
  if (card.status === "error") {
    return (
      <Shell title="阻塞 PR 拆解" badge="error">
        <ErrorBox msg={card.error || "unknown"} />
      </Shell>
    );
  }
  if (card.status === "empty" || !card.mr) {
    return (
      <Shell title="阻塞 PR 拆解" badge="clear">
        <Empty msg="没有开放中的 MR — 评审节奏不错。" />
      </Shell>
    );
  }
  const mr = card.mr;
  const ai = card.ai;
  return (
    <Shell title="阻塞 PR 拆解" badge={`${mr.days_open}d`}>
      <Headline>{ai?.headline ?? `MR !${mr.iid} 卡 ${mr.days_open} 天`}</Headline>
      <div className="text-[13px] mb-2">
        <a
          href={mr.web_url}
          target="_blank"
          rel="noreferrer"
          className="font-medium hover:underline"
        >
          !{mr.iid} {mr.title}
        </a>
        <div className="text-[11px] text-zinc-500 mt-0.5 font-mono">
          @{mr.author} → @{(mr.assignee_names ?? []).join(", @") || "(no reviewer)"}{" "}
          · {mr.changes_summary}
        </div>
      </div>

      {ai?.review_comment && (
        <Section label="AI Review 评论" copy={ai.review_comment}>
          <Md>{ai.review_comment}</Md>
        </Section>
      )}

      {ai?.dingtalk_draft && (
        <Section label="钉钉催办草稿" copy={ai.dingtalk_draft}>
          <pre className="bg-zinc-50 dark:bg-zinc-950 border border-zinc-200/70 dark:border-zinc-800 rounded-md p-3 text-[11.5px] font-mono text-zinc-800 dark:text-zinc-200 overflow-x-auto whitespace-pre-wrap leading-relaxed">
            {ai.dingtalk_draft}
          </pre>
        </Section>
      )}

      {ai?.next_action_hint && (
        <div className="mt-3 text-[11.5px] text-zinc-500 italic">
          ⏵ {ai.next_action_hint}
        </div>
      )}
    </Shell>
  );
}

// --- Risk -------------------------------------------------------------------

export function CardRiskFiles({ card }: { card: RiskFilesCard }) {
  if (card.status === "error") {
    return (
      <Shell title="风险文件提醒" badge="error">
        <ErrorBox msg={card.error || "unknown"} />
      </Shell>
    );
  }
  if (card.status === "empty" || !(card.top_files ?? []).length) {
    return (
      <Shell title="风险文件提醒" badge="quiet">
        <Empty msg={`过去 ${card.lookback_days} 天没有足够的提交活动可分析。`} />
      </Shell>
    );
  }
  const ai = card.ai;
  const picks = ai?.picks ?? [];
  const churn = card.top_files ?? [];

  return (
    <Shell title="风险文件提醒" badge={`${card.lookback_days}d`}>
      <Headline>{ai?.headline ?? `过去 ${card.lookback_days} 天最该关注的文件`}</Headline>
      {picks.length > 0 ? (
        <div className="space-y-3">
          {picks.map((p) => (
            <div
              key={p.path}
              className="rounded-md border border-zinc-200/70 dark:border-zinc-800 p-3"
            >
              <div className="flex items-start justify-between gap-2 mb-1">
                <div className="font-mono text-[12px] text-zinc-900 dark:text-zinc-100 break-all flex-1">
                  {p.path}
                </div>
                <CopyButton text={p.path} label="path" />
              </div>
              {p.why_risky && (
                <div className="mt-1">
                  <Md>{p.why_risky}</Md>
                </div>
              )}
              {p.refactor_suggestion && (
                <div className="mt-1 pl-3 border-l-2 border-zinc-200 dark:border-zinc-700">
                  <div className="flex items-center justify-between mb-1">
                    <span className="text-[10px] uppercase tracking-widest text-zinc-500">建议</span>
                    <CopyButton text={p.refactor_suggestion} label="复制建议" />
                  </div>
                  <Md>{p.refactor_suggestion}</Md>
                </div>
              )}
            </div>
          ))}
        </div>
      ) : (
        <Section label="高 churn 文件">
          <ul className="space-y-1">
            {churn.slice(0, 5).map((f) => (
              <li
                key={f.path}
                className="flex items-center justify-between font-mono text-[12px]"
              >
                <span className="truncate pr-2">{f.path}</span>
                <span className="text-zinc-500 shrink-0">
                  {f.commit_count}×{f.has_test_pair ? " ✓test" : " ⚠no-test"}
                </span>
              </li>
            ))}
          </ul>
        </Section>
      )}
    </Shell>
  );
}

// --- Skeleton ---------------------------------------------------------------

export function CardSkeleton({ title }: { title: string }) {
  return (
    <Shell title={title} badge="…">
      <div className="animate-pulse space-y-2">
        <div className="h-4 w-4/5 bg-zinc-200 dark:bg-zinc-800 rounded" />
        <div className="h-3 w-3/5 bg-zinc-200 dark:bg-zinc-800 rounded" />
        <div className="h-3 w-2/3 bg-zinc-200 dark:bg-zinc-800 rounded" />
        <div className="h-16 w-full bg-zinc-100 dark:bg-zinc-900 rounded mt-3" />
      </div>
    </Shell>
  );
}
