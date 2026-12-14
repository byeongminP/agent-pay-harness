#!/usr/bin/env bash
# Weekly cheap-model LLM batch (~1,000 runs). Spec §11 / W3.
# Exits 0 without starting work when LLM_API_KEY is absent.
set -euo pipefail

if [[ -z "${LLM_API_KEY:-}" ]]; then
  echo "weekly-cheap-model: skip (LLM_API_KEY not set)"
  exit 0
fi

WEB="${WEB_BASE_URL:-http://127.0.0.1:3000}"
SEED="${LOAD_SEED:-1}"
RUNS="${LOAD_RUNS:-1000}"

echo "weekly-cheap-model: POST $WEB/api/load-runs runs=$RUNS seed=$SEED agent=llm"
response="$(curl -fsS -X POST "$WEB/api/load-runs" \
  -H 'content-type: application/json' \
  -d "{\"runs\":$RUNS,\"seed\":$SEED,\"agent\":\"llm\"}")"
echo "weekly-cheap-model: $response"
echo "weekly-cheap-model: poll GET $WEB/api/load-runs?runId=<runId> until finished"
