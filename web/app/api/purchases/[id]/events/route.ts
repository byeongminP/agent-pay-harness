import { appendEvent } from "@/lib/cache";
import { GrpcError, watchPurchase } from "@/lib/grpc";
import type { PurchaseEvent } from "@/lib/events";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, ms);
    signal.addEventListener(
      "abort",
      () => {
        clearTimeout(timer);
        resolve();
      },
      { once: true },
    );
  });
}

export async function GET(request: Request, context: { params: Promise<{ id: string }> }) {
  const { id } = await context.params;
  const last = request.headers.get("last-event-id");
  let after = last && /^\d+$/.test(last) ? Number(last) : 0;
  const encoder = new TextEncoder();
  // Reconnect delay hint, sent once with the first frame (never as its own frame).
  let preamble = "retry: 1000\n";

  const stream = new ReadableStream({
    async start(controller) {
      let closed = false;
      const send = (chunk: string) => {
        if (closed) return;
        try {
          controller.enqueue(encoder.encode(preamble + chunk));
          preamble = "";
        } catch {
          closed = true;
        }
      };
      const heartbeat = setInterval(() => send(`: ping\n\n`), 15_000);
      const close = () => {
        if (closed) return;
        closed = true;
        clearInterval(heartbeat);
        try {
          controller.close();
        } catch {
          /* already closed */
        }
      };
      request.signal.addEventListener("abort", close, { once: true });
      try {
        while (!closed && !request.signal.aborted) {
          const result = await watchPurchase(id, after, request.signal, (event: PurchaseEvent) => {
            if (event.seq <= after) return;
            after = event.seq;
            appendEvent(event);
            send(`id: ${event.seq}\ndata: ${JSON.stringify(event)}\n\n`);
          });
          if (result === "aborted" || request.signal.aborted) break;
          await sleep(1000, request.signal);
        }
      } catch (err) {
        if (!(err instanceof GrpcError)) {
          /* keep the stream quiet; the browser reconnects with Last-Event-ID */
        }
      } finally {
        close();
      }
    },
  });

  return new Response(stream, {
    headers: {
      "Content-Type": "text/event-stream; charset=utf-8",
      "Cache-Control": "no-cache, no-transform",
      Connection: "keep-alive",
      "X-Accel-Buffering": "no",
    },
  });
}
