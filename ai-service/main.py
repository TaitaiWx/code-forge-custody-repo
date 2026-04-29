"""
forge-ai — standalone AI service for the code-forge demo (claude.md §5).

This service is intentionally separate from the Go backend so it can be
deployed, iterated, and licensed independently (claude.md §6.2). It exposes
three POST endpoints, one per demo card:

    POST /v1/ci-failure   — diagnose CI failure pattern + write fix PR draft
    POST /v1/blocked-pr   — review a stuck PR + draft a DingTalk nudge
    POST /v1/risk-files   — flag the riskiest files + suggest refactors

Default backend: DeepSeek (OpenAI-compatible API). Override via env vars to
swap in Qwen / DashScope or any other OpenAI-compatible endpoint.
"""

from __future__ import annotations

import json
import logging
import os
from typing import Any

from dotenv import load_dotenv
from fastapi import FastAPI, HTTPException
from openai import OpenAI
from pydantic import BaseModel, Field

load_dotenv()
load_dotenv(dotenv_path=os.path.join(os.path.dirname(__file__), "..", ".env"))

logging.basicConfig(level=os.getenv("AI_LOG_LEVEL", "INFO"))
log = logging.getLogger("forge-ai")

API_KEY = os.getenv("DEEPSEEK_API_KEY", "")
BASE_URL = os.getenv("DEEPSEEK_BASE_URL", "https://api.deepseek.com")
MODEL = os.getenv("DEEPSEEK_MODEL", "deepseek-chat")

if not API_KEY:
    log.warning(
        "DEEPSEEK_API_KEY is unset — endpoints will return 500 until configured"
    )

# Lazy: only instantiate the client when we have a key. This lets the
# service boot even without credentials (useful for the frontend dev loop).
_client: OpenAI | None = None


def client() -> OpenAI:
    global _client
    if _client is None:
        if not API_KEY:
            raise HTTPException(
                status_code=503,
                detail="DEEPSEEK_API_KEY is not configured on the AI service",
            )
        _client = OpenAI(api_key=API_KEY, base_url=BASE_URL)
    return _client


app = FastAPI(title="forge-ai", version="0.1.0")


# --- shared chat helper ----------------------------------------------------

def chat_json(system: str, user: str, max_tokens: int = 1200) -> dict[str, Any]:
    """Call the chat model with JSON response_format and parse the result.

    DeepSeek follows OpenAI's `response_format={"type": "json_object"}`. The
    prompt must include the word "json" somewhere — we always do, by passing
    the schema.
    """
    try:
        resp = client().chat.completions.create(
            model=MODEL,
            response_format={"type": "json_object"},
            temperature=0.2,
            max_tokens=max_tokens,
            messages=[
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
        )
    except HTTPException:
        raise
    except Exception as e:
        log.exception("LLM call failed")
        raise HTTPException(status_code=502, detail=f"LLM error: {e}") from e

    content = resp.choices[0].message.content or "{}"
    try:
        return json.loads(content)
    except json.JSONDecodeError as e:
        log.error("LLM returned non-JSON: %s", content[:500])
        raise HTTPException(status_code=502, detail=f"LLM JSON parse: {e}") from e


# --- /v1/ci-failure --------------------------------------------------------


class LatestFailureCtx(BaseModel):
    pipeline_id: int = 0
    ref: str = ""
    sha: str = ""
    job_name: str = ""
    job_stage: str = ""
    trace_tail: str = ""
    web_url: str = ""


class CIFailureRequest(BaseModel):
    lookback_days: int
    total_failures: int
    job_name_counts: dict[str, int] = Field(default_factory=dict)
    latest_failure: LatestFailureCtx
    project_path: str = ""


CI_SYSTEM = (
    "You are a senior platform engineer triaging CI failures for a Chinese "
    "engineering team. Read the aggregate failure stats and the most recent "
    "failed job's log tail. Identify the dominant failure pattern. Then "
    "propose a concrete fix as a PR draft. Be specific — point at filenames, "
    "test names, or build steps. If the log shows a flaky test or env issue, "
    "say so. The team is technical; skip pleasantries.\n\n"
    "Reply STRICTLY in JSON with this shape:\n"
    "{\n"
    '  "headline": "<one sentence, Chinese, e.g. 过去 90 天 CI 失败 47 次, 70% 是单元测试 race condition>",\n'
    '  "root_cause": "<2-4 sentences, Chinese, what is going wrong and why>",\n'
    '  "dominant_signal": "<short label e.g. flaky-test, dep-version, oom>",\n'
    '  "fix_pr_draft": {\n'
    '    "title": "<PR 标题, Chinese imperative>",\n'
    '    "branch": "<short kebab branch name>",\n'
    '    "description": "<PR description, Chinese, 3-6 bullet points>",\n'
    '    "diff": "<unified diff sketch, may be approximate>"\n'
    "  }\n"
    "}\n"
)


@app.post("/v1/ci-failure")
def ci_failure(req: CIFailureRequest) -> dict[str, Any]:
    if req.total_failures == 0:
        return {
            "headline": f"过去 {req.lookback_days} 天没有 CI 失败 — 流水线健康",
            "root_cause": "",
            "dominant_signal": "none",
            "fix_pr_draft": {"title": "", "branch": "", "description": "", "diff": ""},
        }

    user = (
        f"Project: {req.project_path}\n"
        f"Lookback window: {req.lookback_days} days\n"
        f"Total failed pipelines in window: {req.total_failures}\n"
        f"Failed-job histogram (job name -> count, sample of recent runs): "
        f"{json.dumps(req.job_name_counts, ensure_ascii=False)}\n\n"
        f"Most recent failed pipeline:\n"
        f"  pipeline_id={req.latest_failure.pipeline_id} ref={req.latest_failure.ref} "
        f"sha={req.latest_failure.sha[:8]}\n"
        f"  failing job: {req.latest_failure.job_name} (stage={req.latest_failure.job_stage})\n"
        f"  url: {req.latest_failure.web_url}\n\n"
        f"=== job log tail (truncated) ===\n{req.latest_failure.trace_tail}\n=== end log ===\n\n"
        "Diagnose and respond as JSON per the schema."
    )
    return chat_json(CI_SYSTEM, user, max_tokens=1500)


# --- /v1/blocked-pr --------------------------------------------------------


class BlockedPRRequest(BaseModel):
    iid: int
    title: str
    author: str = ""
    assignees: list[str] = Field(default_factory=list)
    days_open: int = 0
    description: str = ""
    changes_summary: str = ""
    files_changed: list[str] = Field(default_factory=list)
    web_url: str = ""
    project_path: str = ""


PR_SYSTEM = (
    "You are an engineering team lead helping a Chinese tech team unblock a "
    "stuck merge request. Given the MR metadata, write (1) a concrete, "
    "non-snarky review comment that gives the author the next 1-2 actions to "
    "take, and (2) a polite DingTalk nudge for the reviewer/assignee, in "
    "Chinese, that the team lead can paste. Keep both short.\n\n"
    "Reply STRICTLY in JSON with this shape:\n"
    "{\n"
    '  "headline": "<one sentence Chinese summary, e.g. MR !123 卡 21 天 — 缺一次 review>",\n'
    '  "review_comment": "<Markdown review comment, Chinese, 3-8 lines>",\n'
    '  "dingtalk_draft": "<钉钉消息草稿, Chinese, ≤ 4 sentences, friendly>",\n'
    '  "next_action_hint": "<single sentence telling the team lead what to do>"\n'
    "}"
)


@app.post("/v1/blocked-pr")
def blocked_pr(req: BlockedPRRequest) -> dict[str, Any]:
    files_preview = "\n".join(f"  - {p}" for p in req.files_changed[:30]) or "  (none)"
    user = (
        f"Project: {req.project_path}\n"
        f"MR !{req.iid}: {req.title}\n"
        f"Author: @{req.author}\n"
        f"Assignees: {', '.join('@'+a for a in req.assignees) or '(none)'}\n"
        f"Days open: {req.days_open}\n"
        f"Changes summary: {req.changes_summary}\n"
        f"Files changed:\n{files_preview}\n\n"
        f"MR description:\n{req.description[:1500]}\n\n"
        f"URL: {req.web_url}\n\n"
        "Respond as JSON per the schema."
    )
    return chat_json(PR_SYSTEM, user, max_tokens=900)


# --- /v1/risk-files --------------------------------------------------------


class RiskFileItem(BaseModel):
    path: str
    commit_count: int
    has_test_pair: bool
    last_modified: str = ""


class RiskFilesRequest(BaseModel):
    lookback_days: int
    project_path: str = ""
    files: list[RiskFileItem]


RF_SYSTEM = (
    "You are a staff engineer reviewing a Chinese codebase for refactor "
    "candidates. The user gives you the top-churn files in the recent window "
    "and whether each one looks like it has tests. Pick the 2-4 riskiest "
    "files (high churn AND low/no test signal preferred), and for each give "
    "(a) why it is risky and (b) a concrete refactor or test-adding "
    "suggestion. Be specific — guess at what the file probably does from its "
    "path.\n\n"
    "Reply STRICTLY in JSON with this shape:\n"
    "{\n"
    '  "headline": "<one sentence Chinese summary>",\n'
    '  "picks": [\n'
    "    {\n"
    '      "path": "<file path>",\n'
    '      "why_risky": "<Chinese, 1-2 sentences>",\n'
    '      "refactor_suggestion": "<Chinese, 1-3 sentences, concrete>"\n'
    "    }\n"
    "  ]\n"
    "}"
)


@app.post("/v1/risk-files")
def risk_files(req: RiskFilesRequest) -> dict[str, Any]:
    if not req.files:
        return {"headline": "没有足够的提交数据来评估风险文件", "picks": []}

    rows = [
        f"  {f.path}  (commits={f.commit_count}, has_test_pair={f.has_test_pair})"
        for f in req.files
    ]
    user = (
        f"Project: {req.project_path}\n"
        f"Lookback: {req.lookback_days} days\n"
        f"Top-churn files:\n" + "\n".join(rows) + "\n\n"
        "Respond as JSON per the schema."
    )
    return chat_json(RF_SYSTEM, user, max_tokens=900)


# --- meta ------------------------------------------------------------------


@app.get("/health")
def health() -> dict[str, Any]:
    return {
        "status": "ok",
        "model": MODEL,
        "base_url": BASE_URL,
        "key_configured": bool(API_KEY),
    }
