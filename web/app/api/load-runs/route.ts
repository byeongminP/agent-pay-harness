import { GrpcError, getLoadRun, listLoadRuns, startLoadRun, type LoadRunView } from "@/lib/grpc";
import { snapshotFromLoadRun } from "@/lib/load";
import { ulid } from "@/lib/ulid";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

function doneCount(run: LoadRunView): number {
  try {
    const rows = JSON.parse(run.perScenarioJson) as Array<{ total?: number }>;
    return rows.reduce((n, r) => n + Number(r.total ?? 0), 0);
  } catch {
    return 0;
  }
}

// A run is in progress if it is unfinished and its completed count is still moving.
// (No wall-clock comparison: the database clock may differ from this server's.)
async function inProgress(run: LoadRunView | undefined): Promise<boolean> {
  if (!run || run.finished) return false;
  const before = doneCount(run);
  await new Promise((resolve) => setTimeout(resolve, 900));
  const again = await getLoadRun(run.runId);
  return again.finished || doneCount(again) !== before;
}

async function findLive(runs: LoadRunView[]): Promise<LoadRunView | undefined> {
  const unfinished = runs.filter((r) => !r.finished);
  const checks = await Promise.all(unfinished.map((r) => inProgress(r)));
  return unfinished.find((_, i) => checks[i]);
}

export async function GET(request: Request) {
  const url = new URL(request.url);
  const runId = url.searchParams.get("runId");
  try {
    if (runId) {
      const run = await getLoadRun(runId);
      return Response.json({ run, snapshot: snapshotFromLoadRun(run) });
    }
    const runs = await listLoadRuns(5);
    const latest = runs[0];
    if (url.searchParams.get("resume")) {
      // Opening the screen / reload mid-run: the run in progress, else the latest run.
      const live = await findLive(runs);
      if (live) return Response.json({ snapshot: snapshotFromLoadRun(live) });
      // Otherwise the latest run; an abandoned unfinished one shows as done.
      return Response.json({ snapshot: latest ? { ...snapshotFromLoadRun(latest), phase: "done" } : null });
    }
    return Response.json({
      runs,
      snapshot: latest ? snapshotFromLoadRun(latest) : null,
    });
  } catch (err) {
    if (err instanceof GrpcError) return Response.json({ error: "unavailable" }, { status: 503 });
    return Response.json({ error: "unavailable" }, { status: 503 });
  }
}

export async function POST(request: Request) {
  let body: { runs?: number; seed?: number | string; agent?: string } = {};
  try {
    body = (await request.json()) as typeof body;
  } catch {
    body = {};
  }
  const runs = body.runs === 100 || body.runs === 1000 || body.runs === 10000 ? body.runs : 100;
  const seed = String(body.seed ?? 1);
  const agent = body.agent === "llm" ? "llm" : "scripted";
  try {
    // Run pressed twice (or from two tabs): join the run already in progress.
    const live = await findLive(
      (await listLoadRuns(5)).filter((r) => r.runs === runs && String(r.seed) === seed),
    );
    if (live) return Response.json({ runId: live.runId, accepted: true, runs, agent, joined: true });
    const started = await startLoadRun({ runId: `run_${ulid()}`, seed, runs, agent });
    return Response.json({ runId: started.runId, accepted: started.accepted, runs, agent });
  } catch (err) {
    if (err instanceof GrpcError) return Response.json({ error: "unavailable" }, { status: 503 });
    return Response.json({ error: "unavailable" }, { status: 503 });
  }
}
