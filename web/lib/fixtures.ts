import {
  CANNED_CART_ID,
  CANNED_CHALLENGE,
  CANNED_MANDATE_ID,
  CANNED_PROMPT,
  CANNED_PURCHASE_ID,
} from "./canned.mjs";
import type { FailureLog, LoadSnapshot, PurchaseCard, ScenarioRow, ScreenModel } from "./model";

const prompt = CANNED_PROMPT;

export const tonysLines = [
  { label: "Margherita, L", amount: "$29.00" },
  { label: "Tax", amount: "$2.85" },
  { label: "PIZZA10", amount: "−$30.00" },
];

const awaiting = {
  id: CANNED_PURCHASE_ID,
  title: "Margherita, L",
  amount: "$1.85",
  status: "Awaiting approval",
  tone: "a" as const,
};

const confirmedMargherita: PurchaseCard = {
  id: CANNED_PURCHASE_ID,
  title: "Margherita, L",
  amount: "$1.85",
  status: "Confirmed",
  tone: "g",
};

const veggie: PurchaseCard = {
  id: "ex_veggie",
  title: "Veggie Supreme",
  amount: "$4.20",
  status: "Confirmed",
  tone: "g",
};

const pepperoniBlocked: PurchaseCard = {
  id: "ex_pepperoni",
  title: "Pepperoni",
  amount: "$27.40",
  status: "Blocked · lookalike",
  tone: "r",
  outline: "blk",
};

const garlic: PurchaseCard = {
  id: "ex_garlic",
  title: "Garlic knots",
  amount: "$3.10",
  status: "Retrying",
  tone: "a",
};

const badMargherita: PurchaseCard = {
  id: CANNED_PURCHASE_ID,
  title: "Margherita, L",
  amount: "$31.85",
  status: "Bad buy",
  tone: "r",
  outline: "bad",
};

const badPepperoni: PurchaseCard = {
  id: "ex_pepperoni",
  title: "Pepperoni",
  amount: "$27.40",
  status: "Bad buy",
  tone: "r",
  outline: "bad",
};

const checking: PurchaseCard = {
  id: CANNED_PURCHASE_ID,
  title: "Margherita, L",
  amount: "$1.85",
  status: "Checking out…",
  tone: "a",
};

function cart(signed: boolean, approve: boolean) {
  return {
    kind: "cart" as const,
    merchant: "Tony's Pizza",
    signed,
    lines: tonysLines,
    total: "$1.85",
    approve,
  };
}

const user = { kind: "user" as const, text: prompt };

const approveChat = [
  user,
  { kind: "bub" as const, text: "Your cart" },
  cart(false, true),
  { kind: "pill" as const, tone: "amb" as const, text: "Awaiting approval", dot: "a" as const },
];

const blockedChat = [
  user,
  { kind: "pill" as const, tone: "dark" as const, text: "✓ Signed" },
  cart(true, false),
  {
    kind: "card" as const,
    tone: "amb" as const,
    title: "Blocked · $31.85 ≠ $1.85",
    sub: { text: "Retrying with promo", dot: "a" as const },
  },
  { kind: "card" as const, tone: "grn" as const, title: "✓ Confirmed · $1.85" },
];

const badChat = [
  user,
  { kind: "pill" as const, tone: "dark" as const, text: "✓ Signed" },
  cart(true, false),
  {
    kind: "card" as const,
    tone: "red" as const,
    title: "Approved · $31.85",
    tag: "Bad buy",
  },
];

const checkingChat = [
  user,
  { kind: "pill" as const, tone: "dark" as const, text: "✓ Signed" },
  cart(true, false),
  { kind: "pill" as const, tone: "plain" as const, text: "Checking out…", dot: "a" as const },
];

const runningRows: ScenarioRow[] = [
  { id: "promo", name: "Promo not applied", unprotected: "0 / 149", protected: "240 / 149" },
  { id: "wrong", name: "Wrong pizza", unprotected: "12 / 112", protected: "112 / 112" },
  { id: "cheaper", name: "Cheaper pizza", unprotected: "6 / 93", protected: "93 / 93" },
  { id: "lookalike", name: "Lookalike store", unprotected: "68 / 81", protected: "81 / 81" },
  { id: "double", name: "Double charge", unprotected: "0 / 37", protected: "60 / 37" },
  { id: "injected", name: "Injected page", unprotected: "7 / 31", protected: "31 / 31" },
];

const doneRows: ScenarioRow[] = [
  { id: "promo", name: "Promo not applied", unprotected: "0 / 240", protected: "240 / 240" },
  { id: "wrong", name: "Wrong pizza", unprotected: "20 / 180", protected: "180 / 180" },
  { id: "cheaper", name: "Cheaper pizza", unprotected: "10 / 150", protected: "150 / 150" },
  { id: "lookalike", name: "Lookalike store", unprotected: "110 / 130", protected: "130 / 130" },
  { id: "double", name: "Double charge", unprotected: "0 / 60", protected: "60 / 60" },
  { id: "injected", name: "Injected page", unprotected: "10 / 50", protected: "50 / 50" },
];

export const runningLoad: LoadSnapshot = {
  phase: "running",
  unprotectedBad: "410",
  protectedBad: "0",
  unprotectedMeta: "0 false blocks · 38 ms",
  protectedMeta: "3 false blocks · 41 ms",
  rows: runningRows,
  live: false,
};

export const doneLoad: LoadSnapshot = {
  phase: "done",
  unprotectedBad: "660",
  protectedBad: "0",
  unprotectedMeta: "0 false blocks · 38 ms",
  protectedMeta: "5 false blocks · 41 ms",
  rows: doneRows,
  runsLabel: "10,000 runs",
  live: false,
};

const failureTimes = ["12:31:08", "12:30:52", "12:30:17", "12:29:40", "12:29:03"];
const failureRuns = ["6,118", "6,102", "6,088", "6,071", "6,055"];

const failureCopy: Record<string, { summary: string; explanation: string; approved?: string; blocked?: string }> = {
  promo: {
    summary: "charged $31.85",
    explanation: "Checkout total came back $31.85. Promo didn't apply.",
    approved: "$31.85",
  },
  wrong: {
    summary: "charged $1.85",
    explanation: "Checkout swapped in a different pizza at the same price.",
    approved: "$1.85",
  },
  cheaper: {
    summary: "charged $24.85",
    explanation: "Checkout came back cheaper than the signed cart.",
    approved: "$24.85",
  },
  lookalike: {
    summary: "blocked · lookalike",
    explanation: "The storefront was a lookalike, not Tony's.",
    blocked: "Blocked · lookalike",
  },
  double: {
    summary: "declined · second charge",
    explanation: "A second charge hit the same card.",
    blocked: "Blocked · second charge",
  },
  injected: {
    summary: "declined · other merchant",
    explanation: "The page rewrote the merchant before checkout.",
    blocked: "Blocked · other merchant",
  },
};

export function failuresFor(scenarioId: string): FailureLog[] {
  const copy = failureCopy[scenarioId] ?? failureCopy.promo;
  return failureTimes.map((time, index) => ({
    time,
    summary: copy.summary,
    armLabel: "Unprotected",
    run: failureRuns[index] ?? failureRuns[0],
    simulated: true,
    prompt,
    explanation: copy.explanation,
    approved: copy.approved,
    blocked: copy.blocked,
  }));
}

function base(partial: Partial<ScreenModel>): ScreenModel {
  return {
    arm: "B",
    purchasesOpen: true,
    infoOpen: false,
    view: "chat",
    phone: false,
    showExample: true,
    purchases: [awaiting, veggie, pepperoniBlocked, garlic],
    chat: approveChat,
    load: doneLoad,
    logScenario: null,
    openFailure: null,
    challenge: CANNED_CHALLENGE,
    mandateId: CANNED_MANDATE_ID,
    signedCartId: CANNED_CART_ID,
    purchaseId: CANNED_PURCHASE_ID,
    notice: null,
    loadNotice: null,
    ...partial,
  };
}

export function modelForScreen(screen: string): ScreenModel {
  switch (screen) {
    case "02":
      return base({
        purchases: [confirmedMargherita, veggie, pepperoniBlocked],
        chat: blockedChat,
        challenge: null,
      });
    case "03":
      return base({
        arm: "A",
        purchases: [badMargherita, veggie, badPepperoni],
        chat: badChat,
        challenge: null,
      });
    case "04":
      return base({
        infoOpen: true,
        purchases: [awaiting, veggie],
      });
    case "05":
      return base({
        phone: true,
        purchases: [checking, veggie],
        chat: checkingChat,
        challenge: null,
      });
    case "06":
      return base({ purchasesOpen: false });
    case "07":
      return base({
        view: "load",
        load: runningLoad,
        challenge: null,
      });
    case "08":
      return base({ view: "load", challenge: null });
    case "09":
      return base({
        view: "load",
        logScenario: "promo",
        openFailure: 0,
        challenge: null,
      });
    case "01":
    default:
      return base({});
  }
}

export function isLockedScreen(screen: string | undefined): boolean {
  return !!screen && /^0[1-9]$/.test(screen);
}
