import "server-only";

import type { Arm, PurchaseEvent } from "./events";

export type CachedPurchase = {
  purchaseId: string;
  userId: string;
  arm: Arm;
  prompt: string;
  events: PurchaseEvent[];
};

const purchases = new Map<string, CachedPurchase>();

export function rememberPurchase(row: Omit<CachedPurchase, "events">): void {
  const existing = purchases.get(row.purchaseId);
  if (existing) {
    existing.arm = row.arm;
    existing.userId = row.userId;
    if (row.prompt) existing.prompt = row.prompt;
    return;
  }
  purchases.set(row.purchaseId, { ...row, events: [] });
}

export function appendEvent(event: PurchaseEvent): void {
  let row = purchases.get(event.purchaseId);
  if (!row) {
    row = { purchaseId: event.purchaseId, userId: "", arm: "B", prompt: "", events: [] };
    purchases.set(event.purchaseId, row);
  }
  if (row.events.some((item) => item.seq === event.seq)) return;
  row.events.push(event);
  row.events.sort((a, b) => a.seq - b.seq);
  const prompt = event.payload.ui?.prompt;
  if (prompt) row.prompt = prompt;
}

export function cachedPurchase(id: string): CachedPurchase | undefined {
  return purchases.get(id);
}
