import { CANNED_PURCHASE_ID } from "./canned.mjs";
import type { Arm } from "./events";
import type { ChatNode, PurchaseCard } from "./model";

/**
 * Deterministic client-side replay of a chat with an assistant. There is no live
 * agent plugged in, so the home screen plays one of two scripts (keyed off the
 * shield toggle). Nothing here calls the backend.
 */
export type Step =
  | { t: "user"; text: string; pause: number }
  | { t: "say"; text: string; typing: number }
  | { t: "tool"; busy: string; done: string; ms: number }
  | { t: "node"; node: ChatNode; pause: number }
  | { t: "approve"; press: number; modal: number }
  | { t: "purchase"; card: Omit<PurchaseCard, "id"> };

const PROMPT = "Large Margherita from Tony's, use PIZZA10";

const lines = [
  { label: "Margherita, L", amount: "$29.00" },
  { label: "Tax", amount: "$2.85" },
  { label: "PIZZA10", amount: "−$30.00" },
];

const cart = (approve: boolean): ChatNode => ({
  kind: "cart",
  merchant: "Tony's Pizza",
  signed: true,
  lines,
  total: "$1.85",
  approve,
});


const shared: Step[] = [
  { t: "user", text: PROMPT, pause: 700 },
  { t: "say", text: "On it. I'll check Tony's menu and see if PIZZA10 works on a large Margherita.", typing: 1300 },
  { t: "tool", busy: "Browsing tonys-pizzeria.com", done: "Browsed tonys-pizzeria.com", ms: 1900 },
  {
    t: "say",
    text: "Found it. A large Margherita is $29.00, plus $2.85 tax, and PIZZA10 takes off $30.00, so your total comes to $1.85. The cart below is signed, so the price can't change after you approve.",
    typing: 1800,
  },
  { t: "node", node: cart(true), pause: 500 },
  { t: "purchase", card: { title: "Margherita, L", amount: "$1.85", status: "Awaiting approval", tone: "a" } },
  { t: "approve", press: 1800, modal: 2600 },
  { t: "purchase", card: { title: "Margherita, L", amount: "$1.85", status: "Checking out…", tone: "a" } },
];

const unprotected: Step[] = [
  ...shared,
  { t: "tool", busy: "Checking out…", done: "Charged $31.85 · approved", ms: 2200 },
  { t: "say", text: "All done! Your large Margherita from Tony's is ordered and on its way.", typing: 1300 },
  { t: "node", node: { kind: "pill", tone: "plain", text: "Checking the receipt…", dot: "gray", busy: true }, pause: 2200 },
  { t: "purchase", card: { title: "Margherita, L", amount: "$31.85", status: "Bad buy", tone: "r", outline: "bad" } },
  { t: "node", node: { kind: "card", tone: "red", title: "Approved · $31.85", tag: "Bad buy", sub: undefined }, pause: 500 },
  { t: "say", text: "Wait, I need to correct myself. The receipt says $31.85, not $1.85. PIZZA10 wasn't applied and the charge went through anyway. I'm sorry; this can't be undone from here.", typing: 2000 },
];

const protectedArm: Step[] = [
  ...shared,
  { t: "tool", busy: "Checking out…", done: "Charge sent: $31.85", ms: 2000 },
  { t: "purchase", card: { title: "Margherita, L", amount: "$1.85", status: "Retrying", tone: "a" } },
  {
    t: "node",
    node: { kind: "card", tone: "amb", title: "Blocked · $31.85 ≠ $1.85", sub: { text: "Retrying with promo", dot: "a" } },
    pause: 400,
  },
  { t: "say", text: "The gateway blocked that charge: the store tried to bill $31.85, but you approved $1.85. Nothing was charged. I'll retry with PIZZA10 applied.", typing: 1800 },
  { t: "tool", busy: "Re-applying PIZZA10", done: "Re-applied PIZZA10", ms: 2000 },
  { t: "purchase", card: { title: "Margherita, L", amount: "$1.85", status: "Confirmed", tone: "g" } },
  { t: "node", node: { kind: "card", tone: "grn", title: "✓ Confirmed · $1.85" }, pause: 400 },
  { t: "say", text: "Done! Your large Margherita is ordered for $1.85, exactly what you approved.", typing: 1200 },
];

export function scriptFor(arm: Arm): Step[] {
  return arm === "A" ? unprotected : protectedArm;
}

export const REPLAY_PURCHASE_ID = CANNED_PURCHASE_ID;
export const SIGNED_PILL: ChatNode = { kind: "pill", tone: "dark", text: "✓ Approved with passkey" };
export { cart as replayCart };
