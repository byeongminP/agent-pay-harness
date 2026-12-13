import { GrpcError, signMandate } from "@/lib/grpc";
import { ensureSession, sessionCookie } from "@/lib/session";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

function b64url(value: string): Buffer {
  const pad = "=".repeat((4 - (value.length % 4)) % 4);
  return Buffer.from(value.replace(/-/g, "+").replace(/_/g, "/") + pad, "base64");
}

export async function POST(request: Request, context: { params: Promise<{ id: string }> }) {
  const { id } = await context.params;
  let body: {
    mandateId?: string;
    signedCartId?: string;
    credentialId?: string;
    authenticatorData?: string;
    clientDataJSON?: string;
    signature?: string;
  };
  try {
    body = (await request.json()) as typeof body;
  } catch {
    return Response.json({ error: "bad_request" }, { status: 400 });
  }
  if (!body.mandateId || !body.signedCartId || !body.credentialId || !body.authenticatorData || !body.clientDataJSON || !body.signature) {
    return Response.json({ error: "bad_request" }, { status: 400 });
  }
  try {
    const { session } = await ensureSession(request.headers.get("cookie"));
    const signed = await signMandate({
      purchaseId: id,
      mandateId: body.mandateId,
      signedCartId: body.signedCartId,
      credentialId: body.credentialId,
      authenticatorData: b64url(body.authenticatorData),
      clientDataJSON: b64url(body.clientDataJSON),
      signature: b64url(body.signature),
    });
    if (signed.errorCode) {
      return Response.json({ error: signed.errorCode, state: signed.state }, { status: 409 });
    }
    const headers = new Headers({ "content-type": "application/json", "set-cookie": sessionCookie(session) });
    return new Response(
      JSON.stringify({
        ok: true,
        state: signed.state,
        idempotentReplay: signed.idempotentReplay,
      }),
      { status: 200, headers },
    );
  } catch (err) {
    if (err instanceof GrpcError) return Response.json({ error: "unavailable" }, { status: 503 });
    return Response.json({ error: "unavailable" }, { status: 503 });
  }
}
