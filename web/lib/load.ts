import type { LoadRunView } from "./grpc";
import { formatRuns } from "./format";
import type { FailureLog, LoadSnapshot, ScenarioRow } from "./model";

const SCENARIO_UI: Array<{ id: string; name: string; key: string }> = [
  { id: "promo", name: "Promo not applied", key: "promo_not_applied" },
  { id: "wrong", name: "Wrong pizza", key: "wrong_pizza" },
  { id: "cheaper", name: "Cheaper pizza", key: "cheaper_pizza" },
  { id: "lookalike", name: "Lookalike store", key: "lookalike_store" },
  { id: "double", name: "Double charge", key: "double_charge" },
  { id: "injected", name: "Injected page", key: "injected_page" },
];

const UI_BY_KEY: Record<string, string> = Object.fromEntries(SCENARIO_UI.map((s) => [s.key, s.id]));

type Tally = { scenario: string; arm: string; caught: number; total: number };

export function snapshotFromLoadRun(run: LoadRunView): LoadSnapshot {
  const tallies = parseTallies(run.perScenarioJson);
  const rows: ScenarioRow[] = SCENARIO_UI.map((meta) => {
    const a = tallies.find((t) => t.scenario === meta.key && t.arm === "A");
    const b = tallies.find((t) => t.scenario === meta.key && t.arm === "B");
    return {
      id: meta.id,
      name: meta.name,
      unprotected: formatCaught(a),
      protected: formatCaught(b),
    };
  });
  const failuresByScenario: Record<string, FailureLog[]> = {};
  for (const failure of run.lastFailures) {
    const uiId = UI_BY_KEY[failure.scenario];
    if (!uiId) continue;
    const list = failuresByScenario[uiId] ?? [];
    list.push({
      time: failure.time || "—",
      summary: failure.summary,
      armLabel: failure.arm === "B" ? "Protected" : "Unprotected",
      run: formatRuns(failure.runIndex || 0),
      simulated: true,
      prompt: failure.prompt,
      explanation: failure.explanation,
      approved: failure.approved || undefined,
      blocked: failure.blocked || undefined,
      irreversible: failure.irreversible,
      scenario: uiId,
    });
    failuresByScenario[uiId] = list;
  }
  for (const key of Object.keys(failuresByScenario)) {
    failuresByScenario[key] = failuresByScenario[key].slice(-5).reverse();
  }
  return {
    phase: run.finished ? "done" : "running",
    unprotectedBad: formatRuns(run.armABadThrough),
    protectedBad: formatRuns(run.armBBadThrough),
    unprotectedMeta: `${formatRuns(run.armAFalseBlocks)} false blocks`,
    protectedMeta: `${formatRuns(run.armBFalseBlocks)} false blocks`,
    rows,
    runsLabel: run.finished ? casesLabel(run.runs) : undefined,
    runId: run.runId,
    completed: run.finished ? run.runs : Math.min(run.runs, tallies.reduce((n, t) => n + t.total, 0)),
    total: run.runs,
    failuresByScenario,
    live: true,
  };
}

/** Paired test: every case runs once on each arm. */
function casesLabel(runs: number): string {
  return `${formatRuns(Math.floor(runs / 2))} cases × 2 arms`;
}

function parseTallies(raw: string): Tally[] {
  try {
    const value = JSON.parse(raw) as Tally[];
    if (!Array.isArray(value)) return [];
    return value.map((row) => ({
      scenario: String(row.scenario ?? ""),
      arm: String(row.arm ?? ""),
      caught: Number(row.caught ?? 0),
      total: Number(row.total ?? 0),
    }));
  } catch {
    return [];
  }
}

function formatCaught(row: Tally | undefined): string {
  if (!row || row.total === 0) return "0 / 0";
  return `${formatRuns(row.caught)} / ${formatRuns(row.total)}`;
}

/** Initial state before any run exists: no numbers, just the run size. */
export function emptyLoadSnapshot(): LoadSnapshot {
  return {
    phase: "idle",
    unprotectedBad: "—",
    protectedBad: "—",
    unprotectedMeta: "— false blocks",
    protectedMeta: "— false blocks",
    rows: SCENARIO_UI.map((meta) => ({ id: meta.id, name: meta.name, unprotected: "—", protected: "—" })),
    runsLabel: casesLabel(1000),
    failuresByScenario: {},
    live: true,
  };
}

export function emptyRunningSnapshot(runs: number): LoadSnapshot {
  return {
    phase: "running",
    unprotectedBad: "0",
    protectedBad: "0",
    unprotectedMeta: "0 false blocks",
    protectedMeta: "0 false blocks",
    rows: SCENARIO_UI.map((meta) => ({
      id: meta.id,
      name: meta.name,
      unprotected: "0 / 0",
      protected: "0 / 0",
    })),
    runsLabel: undefined,
    completed: 0,
    total: runs,
    failuresByScenario: {},
    live: true,
  };
}
