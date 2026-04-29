# forge-ai

Standalone AI service for the code-forge demo. Runs as its own process per
claude.md §6.2 (license + iteration isolation), even though it lives in the
monorepo. Three POST endpoints:

- `/v1/ci-failure` — diagnose CI failure pattern + draft fix PR
- `/v1/blocked-pr` — review the stuck PR + draft a DingTalk nudge
- `/v1/risk-files` — flag risky files + suggest refactors

## Run

```bash
python3 -m venv .venv && source .venv/bin/activate
pip install -r requirements.txt
# .env at repo root works (loaded by main.py); or copy locally:
# cp ../.env.example .env  (then fill in DEEPSEEK_API_KEY)
uvicorn main:app --host 0.0.0.0 --port 8081 --reload
```

## Swap models

The service uses any OpenAI-compatible endpoint. To use Qwen via DashScope,
override these in the repo-root `.env`:

```bash
DEEPSEEK_BASE_URL=https://dashscope.aliyuncs.com/compatible-mode/v1
DEEPSEEK_MODEL=qwen-plus
DEEPSEEK_API_KEY=$DASHSCOPE_API_KEY
```

The env vars are named `DEEPSEEK_*` because DeepSeek is the default; the
service does not hardcode the provider.

## Endpoints

```
GET  /health           -> {status, model, base_url, key_configured}
POST /v1/ci-failure    -> {headline, root_cause, dominant_signal, fix_pr_draft}
POST /v1/blocked-pr    -> {headline, review_comment, dingtalk_draft, next_action_hint}
POST /v1/risk-files    -> {headline, picks: [{path, why_risky, refactor_suggestion}]}
```

All responses are strict JSON via the model's `response_format=json_object`
mode. Request schemas: see `main.py` Pydantic models.
