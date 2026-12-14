import { GrpcError, getLoadRun, listLoadRuns, startLoadRun, type LoadRunView } from "@/lib/grpc";
import { snapshotFromLoadRun } from "@/lib/load";
import { ulid } from "@/lib/ulid";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

// An unfinished run younger than this is still considered in progress.
const LIVE_MS = 10 * 60_000;

function inProgress(run: LoadRunView | undefined): run is LoadRunView {
  if (!run || run.finished) return false;
  const started = Date.parse(run.startedAt);
  return Number.isFinite(started) && Date.now() - started < LIVE_MS;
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
      // Page reload mid-run: hand back the run still in progress, if any.
      const live = runs.find(inProgress);
      return Response.json({ snapshot: live ? snapshotFromLoadRun(live) : null });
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
    const live = (await listLoadRuns(5)).find((r) => inProgress(r) && r.runs === runs && String(r.seed) === seed);
    if (live) return Response.json({ runId: live.runId, accepted: true, runs, agent, joined: true });
    const started = await startLoadRun({ runId: `run_${ulid()}`, seed, runs, agent });
    return Response.json({ runId: started.runId, accepted: started.accepted, runs, agent });
  } catch (err) {
    if (err instanceof GrpcError) return Response.json({ error: "unavailable" }, { status: 503 });
    return Response.json({ error: "unavailable" }, { status: 503 });
  }
}
