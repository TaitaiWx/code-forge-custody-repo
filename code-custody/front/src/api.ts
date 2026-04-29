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

// --- streaming ------------------------------------------------------------

export type CardEvent =
  | { kind: "ci_failure"; data: CIFailureCard }
  | { kind: "blocked_pr"; data: BlockedPRCard }
  | { kind: "risk_files"; data: RiskFilesCard };

export type Stream = {
  onProject?: (p: Project) => void;
  onCard?: (e: CardEvent) => void;
  onDone?: (info: { generated_at: string }) => void;
  onError?: (msg: string) => void;
};

export async function streamInsights(
  input: { gitlab_url: string; token: string; project: string },
  s: Stream,
  signal?: AbortSignal,
): Promise<void> {
  const res = await fetch("/api/insights/stream", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
    signal,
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
  await consumeNDJSON(res.body!, s);
}

export async function streamSample(s: Stream, signal?: AbortSignal): Promise<void> {
  const res = await fetch("/api/insights/sample", { signal });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  await consumeNDJSON(res.body!, s);
}

async function consumeNDJSON(
  body: ReadableStream<Uint8Array>,
  s: Stream,
): Promise<void> {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buf = "";

  while (true) {
    const { value, done } = await reader.read();
    if (done) break;
    buf += decoder.decode(value, { stream: true });
    let nl: number;
    while ((nl = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, nl).trim();
      buf = buf.slice(nl + 1);
      if (!line) continue;
      try {
        const evt = JSON.parse(line);
        dispatchEvent(evt, s);
      } catch (e) {
        s.onError?.(`malformed stream event: ${e instanceof Error ? e.message : e}`);
      }
    }
  }
  const tail = buf.trim();
  if (tail) {
    try {
      dispatchEvent(JSON.parse(tail), s);
    } catch {
      /* ignore */
    }
  }
}

type RawEvent = { event: string; data: unknown };

function dispatchEvent(evt: RawEvent, s: Stream): void {
  switch (evt.event) {
    case "project":
      s.onProject?.(evt.data as Project);
      break;
    case "card": {
      const d = evt.data as { kind: CardEvent["kind"]; data: unknown };
      s.onCard?.({ kind: d.kind, data: d.data } as CardEvent);
      break;
    }
    case "done":
      s.onDone?.(evt.data as { generated_at: string });
      break;
    case "error":
      s.onError?.((evt.data as { error: string }).error ?? "unknown");
      break;
    default:
      break;
  }
}
