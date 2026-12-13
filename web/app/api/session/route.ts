import { finishRegistration, GrpcError } from "@/lib/grpc";
import { ensureSession, readSession, sessionCookie } from "@/lib/session";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

function ceremonyNeedsBrowser(json: string): { required: boolean; ceremony: unknown } {
  try {
    const value = JSON.parse(json) as {
      challenge?: unknown;
      pubKeyCredParams?: unknown;
      publicKey?: { challenge?: unknown; pubKeyCredParams?: unknown };
    };
    const options = value.publicKey ?? value;
    const required = typeof options.challenge === "string" && Array.isArray(options.pubKeyCredParams);
    return { required, ceremony: options };
  } catch {
    return { required: false, ceremony: null };
  }
}

export async function GET(request: Request) {
  const existing = readSession(request.headers.get("cookie"));
  if (existing) return Response.json({ userId: existing.userId });
  try {
    const { session, ceremonyJson } = await ensureSession(request.headers.get("cookie"));
    if (ceremonyJson) {
      const ceremony = ceremonyNeedsBrowser(ceremonyJson);
      if (ceremony.required) {
        return Response.json({
          userId: session.userId,
          registrationRequired: true,
          ceremony: ceremony.ceremony,
        });
      }
    }
    return new Response(JSON.stringify({ userId: session.userId }), {
      status: 200,
      headers: { "content-type": "application/json", "set-cookie": sessionCookie(session) },
    });
  } catch (err) {
    if (err instanceof GrpcError) return Response.json({ error: "unavailable" }, { status: 503 });
    return Response.json({ error: "unavailable" }, { status: 503 });
  }
}

export async function POST(request: Request) {
  let body: { userId?: string; credential?: unknown };
  try {
    body = (await request.json()) as typeof body;
  } catch {
    return Response.json({ error: "bad_request" }, { status: 400 });
  }
  if (!body.userId || !body.credential) return Response.json({ error: "bad_request" }, { status: 400 });
  try {
    const finished = await finishRegistration(body.userId, JSON.stringify(body.credential));
    const session = { userId: finished.userId || body.userId, purchaseIds: readSession(request.headers.get("cookie"))?.purchaseIds ?? [] };
    return new Response(JSON.stringify({ userId: session.userId, credentialId: finished.credentialId }), {
      status: 200,
      headers: { "content-type": "application/json", "set-cookie": sessionCookie(session) },
    });
  } catch (err) {
    if (err instanceof GrpcError) return Response.json({ error: "unavailable" }, { status: 503 });
    return Response.json({ error: "unavailable" }, { status: 503 });
  }
}
