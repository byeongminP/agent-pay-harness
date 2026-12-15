#!/usr/bin/env bash
# Seeded scripted + sim-issuer baseline. Writes baselines/load-seed1.json.
# Spec §11. Committed size is the seed run we can finish in CI (default 1000 runs = 500 paired cases, ~1 min).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

SEED="${LOAD_SEED:-1}"
# RUNS counts runs: each case runs once on arm A and once on arm B, so it must be even.
RUNS="${LOAD_RUNS:-1000}"
WEB="${WEB_BASE_URL:-http://127.0.0.1:3000}"
OUT="${1:-$ROOT/baselines/load-seed1.json}"
TMP="$(mktemp)"

mkdir -p "$(dirname "$OUT")"
trap 'rm -f "$TMP"' EXIT

echo "baseline: starting seed=$SEED runs=$RUNS"
curl -fsS -X POST "$WEB/api/load-runs" \
  -H 'content-type: application/json' \
  -d "{\"runs\":$RUNS,\"seed\":$SEED,\"agent\":\"scripted\"}" >"$TMP"
echo "baseline: $(cat "$TMP")"
RUN_ID="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["runId"])' "$TMP")"

for _ in $(seq 1 720); do
  curl -fsS "$WEB/api/load-runs?runId=$RUN_ID" >"$TMP"
  finished="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("run",{}).get("finished", False))' "$TMP")"
  if [[ "$finished" == "True" ]]; then
    BASELINE_TMP="$TMP" BASELINE_OUT="$OUT" BASELINE_SEED="$SEED" BASELINE_RUNS="$RUNS" python3 <<'PY'
import json, os, pathlib, sys
raw = json.load(open(os.environ["BASELINE_TMP"]))
run = raw["run"]
incomplete = int(run.get("incompleteRuns") or 0)
if incomplete:
  print(f"baseline: FAILED, {incomplete} incomplete runs (infrastructure errors); not writing", file=sys.stderr)
  sys.exit(3)
out = {
  "seed": int(os.environ["BASELINE_SEED"]),
  "runs": int(os.environ["BASELINE_RUNS"]),
  "agent": "scripted",
  "issuer": "sim",
  "run_id": run["runId"],
  "arm_a_bad_through": run["armABadThrough"],
  "arm_a_false_blocks": run["armAFalseBlocks"],
  "arm_b_bad_through": run["armBBadThrough"],
  "arm_b_false_blocks": run["armBFalseBlocks"],
  "per_scenario": json.loads(run.get("perScenarioJson") or "[]"),
  "gate": {"arm_b_bad_through_must_be_zero": run["armBBadThrough"] == 0},
}
path = pathlib.Path(os.environ["BASELINE_OUT"])
path.write_text(json.dumps(out, indent=2) + "\n")
print("baseline: wrote", path)
sys.exit(0 if run["armBBadThrough"] == 0 else 2)
PY
    exit $?
  fi
  sleep 2
done

echo "baseline: timed out waiting for $RUN_ID" >&2
exit 1
