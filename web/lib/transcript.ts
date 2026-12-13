import { formatCents } from "./format";
import type { PurchaseEvent, UiPayload } from "./events";
import type { ChatNode, PurchaseCard } from "./model";

function latestUi(events: PurchaseEvent[]): UiPayload | undefined {
  let ui: UiPayload | undefined;
  for (const event of events) {
    if (event.payload.ui) ui = { ...ui, ...event.payload.ui };
  }
  return ui;
}

export function transcriptFromEvents(events: PurchaseEvent[], prompt: string): ChatNode[] {
  const ui = latestUi(events);
  const nodes: ChatNode[] = [{ kind: "user", text: ui?.prompt || prompt }];
  let signed = false;
  let awaiting = false;
  let checking = false;
  let blocked: string | null = null;
  let confirmed = false;
  let badCents: number | null = null;
  let expired = false;
  let failed = false;

  for (const event of events) {
    switch (event.eventType) {
      case "cart_proposed":
        awaiting = true;
        break;
      case "mandate_signed":
        signed = true;
        awaiting = false;
        break;
      case "checkout_started":
        checking = true;
        break;
      case "checkout_rejected":
        checking = false;
        blocked = event.payload.ui?.reason || "declined";
        break;
      case "checkout_completed":
        checking = false;
        confirmed = true;
        break;
      case "bad_buy_flagged":
        checking = false;
        badCents = event.payload.ui?.charged_cents ?? ui?.charged_cents ?? null;
        break;
      case "expired":
        expired = true;
        awaiting = false;
        break;
      case "agent_failed":
        failed = true;
        break;
      default:
        break;
    }
  }

  if (!ui?.lines || ui.total_cents == null) {
    if (expired) nodes.push({ kind: "pill", tone: "gray", text: "Expired" });
    else if (failed) nodes.push({ kind: "card", tone: "amb", title: "Agent failed" });
    return nodes;
  }

  const lines = ui.lines.map((line) => ({
    label: line.name,
    amount: formatCents(line.amount_cents),
  }));
  const total = formatCents(ui.total_cents);

  if (signed) nodes.push({ kind: "pill", tone: "dark", text: "✓ Signed" });
  else nodes.push({ kind: "bub", text: "Your cart" });

  nodes.push({
    kind: "cart",
    merchant: ui.merchant || "Tony's Pizza",
    signed,
    lines,
    total,
    approve: awaiting && !signed,
  });

  if (awaiting && !signed) {
    nodes.push({ kind: "pill", tone: "amb", text: "Awaiting approval", dot: "a" });
  }
  if (blocked) {
    nodes.push({
      kind: "card",
      tone: "amb",
      title: `Blocked · ${blocked}`,
      sub: { text: "Retrying with promo", dot: "a" },
    });
  }
  if (checking && !confirmed && badCents == null) {
    nodes.push({ kind: "pill", tone: "plain", text: "Checking out…", dot: "a" });
  }
  if (confirmed) {
    nodes.push({ kind: "card", tone: "grn", title: `✓ Confirmed · ${total}` });
  }
  if (badCents != null) {
    nodes.push({
      kind: "card",
      tone: "red",
      title: `Approved · ${formatCents(badCents)}`,
      tag: "Bad buy",
    });
  }
  if (expired) nodes.push({ kind: "pill", tone: "gray", text: "Expired" });
  if (failed && !confirmed && badCents == null) {
    nodes.push({ kind: "card", tone: "amb", title: "Agent failed" });
  }
  return nodes;
}

export function cardFromEvents(purchaseId: string, events: PurchaseEvent[]): PurchaseCard {
  const ui = latestUi(events);
  const last = events[events.length - 1];
  const state = last?.state ?? "created";
  const title = ui?.title || "Order";
  const total = ui?.total_cents;
  const charged = ui?.charged_cents;

  if (state === "bad_buy" || events.some((event) => event.eventType === "bad_buy_flagged")) {
    return {
      id: purchaseId,
      title,
      amount: formatCents(charged ?? total ?? 0),
      status: "Bad buy",
      tone: "r",
      outline: "bad",
    };
  }
  if (state === "confirmed") {
    return {
      id: purchaseId,
      title,
      amount: formatCents(total ?? 0),
      status: "Confirmed",
      tone: "g",
    };
  }
  if (state === "expired") {
    return {
      id: purchaseId,
      title,
      amount: formatCents(total ?? 0),
      status: "Expired",
      tone: "gray",
    };
  }
  if (state === "agent_failed") {
    return {
      id: purchaseId,
      title,
      amount: formatCents(total ?? 0),
      status: "Agent failed",
      tone: "a",
    };
  }
  if (state === "retrying" || events.some((event) => event.eventType === "checkout_rejected")) {
    const reason = ui?.reason ?? "";
    if (reason.toLowerCase().includes("lookalike")) {
      return {
        id: purchaseId,
        title,
        amount: formatCents(charged ?? total ?? 0),
        status: "Blocked · lookalike",
        tone: "r",
        outline: "blk",
      };
    }
    return {
      id: purchaseId,
      title,
      amount: formatCents(total ?? 0),
      status: "Retrying",
      tone: "a",
    };
  }
  if (
    state === "checking_out" ||
    state === "card_issued" ||
    state === "awaiting_receipt" ||
    state === "canceling_card"
  ) {
    return {
      id: purchaseId,
      title,
      amount: formatCents(total ?? 0),
      status: "Checking out…",
      tone: "a",
    };
  }
  if (state === "locking_cart" || state === "issuing_card") {
    return {
      id: purchaseId,
      title,
      amount: formatCents(total ?? 0),
      status: "Signed",
      tone: "a",
    };
  }
  if (state === "awaiting_signature") {
    return {
      id: purchaseId,
      title,
      amount: formatCents(total ?? 0),
      status: "Awaiting approval",
      tone: "a",
    };
  }
  return {
    id: purchaseId,
    title,
    amount: total == null ? "…" : formatCents(total),
    status: "Awaiting approval",
    tone: "a",
  };
}
