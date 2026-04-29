// Types mirror internal/server.insightsResponse + insights.*Card.

export type Project = {
  id: number;
  path_with_ns: string;
  name: string;
  web_url: string;
  default_ref: string;
  description: string;
};

export type CIFailureCard = {
  status: "ok" | "empty" | "error";
  error?: string;
  total_failures: number;
  lookback_days: number;
  job_histogram?: { key: string; value: number }[];
  latest?: {
    id: number;
    ref: string;
    sha: string;
    web_url: string;
    created_at: string;
    failed_jobs: { id: number; name: string; stage: string; web_url: string; trace_tail: string }[];
  };
  ai?: {
    headline: string;
    root_cause: string;
    dominant_signal: string;
    fix_pr_draft: { title: string; branch: string; description: string; diff: string };
  };
};

export type BlockedPRCard = {
  status: "ok" | "empty" | "error";
  error?: string;
  mr?: {
    iid: number;
    title: string;
    web_url: string;
    author: string;
    assignee_names: string[] | null;
    days_open: number;
    description: string;
    source_branch: string;
    target_branch: string;
    changes_summary: string;
    files_changed: string[] | null;
  };
  ai?: {
    headline: string;
    review_comment: string;
    dingtalk_draft: string;
    next_action_hint: string;
  };
};

export type RiskFilesCard = {
  status: "ok" | "empty" | "error";
  error?: string;
  lookback_days: number;
  top_files?: {
    path: string;
    commit_count: number;
    last_modified: string;
    has_test_pair: boolean;
  }[];
  ai?: {
    headline: string;
    picks: { path: string; why_risky: string; refactor_suggestion: string }[];
  };
};

export type InsightsResponse = {
  project?: Project;
  generated_at: string;
  ci_failure: CIFailureCard;
  blocked_pr: BlockedPRCard;
  risk_files: RiskFilesCard;
};

export async function fetchInsights(input: {
  gitlab_url: string;
  token: string;
  project: string;
}): Promise<InsightsResponse> {
  const res = await fetch("/api/insights", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  if (!res.ok) {
    let detail = `HTTP ${res.status}`;
    try {
      const j = await res.json();
      if (j.error) detail = j.error;
    } catch {
      /* ignore */
    }
    throw new Error(detail);
  }
  return (await res.json()) as InsightsResponse;
}
