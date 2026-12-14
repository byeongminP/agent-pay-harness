import "server-only";

import { createHmac, timingSafeEqual } from "crypto";
import { beginRegistration } from "./grpc";

export type Session = { userId: string; purchaseIds: string[] };

const COOKIE = "harness_session";

function secret(): string {
  return process.env.SESSION_SECRET || "dev-session-secret";
}

function sign(body: string): string {
  return createHmac("sha256", secret()).update(body).digest("base64url");
}

export function encodeSession(session: Session): string {
  const ids = session.purchaseIds.slice(-30).join(",");
  const body = `${session.userId}|${ids}`;
  return `${body}.${sign(body)}`;
}

export function readSession(header: string | null): Session | null {
  if (!header) return null;
  const pair = header
    .split(";")
    .map((part) => part.trim())
    .find((part) => part.startsWith(`${COOKIE}=`));
  if (!pair) return null;
  const raw = decodeURIComponent(pair.slice(COOKIE.length + 1));
  const dot = raw.lastIndexOf(".");
  if (dot <= 0) return null;
  const body = raw.slice(0, dot);
  const mac = raw.slice(dot + 1);
  const expected = sign(body);
  const a = Buffer.from(mac);
  const b = Buffer.from(expected);
  if (a.length !== b.length || !timingSafeEqual(a, b)) return null;
  const [userId, ids] = body.split("|");
  if (!userId) return null;
  return { userId, purchaseIds: ids ? ids.split(",").filter(Boolean) : [] };
}

export function sessionCookie(session: Session): string {
  const value = encodeURIComponent(encodeSession(session));
  return `${COOKIE}=${value}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000`;
}

export async function ensureSession(
  header: string | null,
): Promise<{ session: Session; fresh: boolean; ceremonyJson: string | null }> {
  const existing = readSession(header);
  if (existing) return { session: existing, fresh: false, ceremonyJson: null };
  const begun = await beginRegistration("Demo");
  return {
    session: { userId: begun.userId, purchaseIds: [] },
    fresh: true,
    ceremonyJson: begun.ceremonyJson,
  };
}
