import { GrpcError, getLoadRun, listLoadRuns, startLoadRun } from "@/lib/grpc";
import { snapshotFromLoadRun } from "@/lib/load";
import { ulid } from "@/lib/ulid";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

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
    const started = await startLoadRun({ runId: `run_${ulid()}`, seed, runs, agent });
    return Response.json({ runId: started.runId, accepted: started.accepted, runs, agent });
  } catch (err) {
    if (err instanceof GrpcError) return Response.json({ error: "unavailable" }, { status: 503 });
    return Response.json({ error: "unavailable" }, { status: 503 });
  }
}
