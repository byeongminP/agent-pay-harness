import { rememberPurchase } from "@/lib/cache";
import { createPurchase, GrpcError, listPurchases } from "@/lib/grpc";
import { ensureSession, sessionCookie } from "@/lib/session";
import type { Arm } from "@/lib/events";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

function json(body: unknown, status: number, cookie?: string) {
  const headers = new Headers({ "content-type": "application/json" });
  if (cookie) headers.set("set-cookie", cookie);
  return new Response(JSON.stringify(body), { status, headers });
}

export async function GET(request: Request) {
  try {
    const { session } = await ensureSession(request.headers.get("cookie"));
    const purchases = await listPurchases(session.userId, 40);
    return json({ purchases }, 200, sessionCookie(session));
  } catch (err) {
    const message = err instanceof GrpcError ? "unavailable" : "unavailable";
    return json({ error: message }, 503);
  }
}

export async function POST(request: Request) {
  let body: { requestId?: string; arm?: string; prompt?: string };
  try {
    body = (await request.json()) as { requestId?: string; arm?: string; prompt?: string };
  } catch {
    return json({ error: "bad_request" }, 400);
  }
  const prompt = body.prompt?.trim() ?? "";
  if (!body.requestId || !prompt || (body.arm !== "A" && body.arm !== "B")) {
    return json({ error: "bad_request" }, 400);
  }
  const arm = body.arm as Arm;
  try {
    const { session } = await ensureSession(request.headers.get("cookie"));
    const created = await createPurchase({
      requestId: body.requestId,
      arm,
      userId: session.userId,
      prompt,
    });
    if (created.purchaseId && !session.purchaseIds.includes(created.purchaseId)) {
      session.purchaseIds.push(created.purchaseId);
    }
    rememberPurchase({
      purchaseId: created.purchaseId,
      userId: session.userId,
      arm: created.arm,
      prompt,
    });
    return json(
      {
        purchaseId: created.purchaseId,
        state: created.state,
        arm: created.arm,
        idempotentReplay: created.idempotentReplay,
      },
      200,
      sessionCookie(session),
    );
  } catch (err) {
    const message = err instanceof GrpcError ? "unavailable" : "unavailable";
    return json({ error: message }, 503);
  }
}
