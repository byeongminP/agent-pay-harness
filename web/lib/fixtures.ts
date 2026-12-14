import {
  CANNED_CART_ID,
  CANNED_CHALLENGE,
  CANNED_MANDATE_ID,
  CANNED_PROMPT,
  CANNED_PURCHASE_ID,
} from "./canned.mjs";
import { emptyLoadSnapshot } from "./load";
import type { PurchaseCard, ScreenModel } from "./model";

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
    load: emptyLoadSnapshot(),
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
      return base({ view: "load", challenge: null, showExample: false });
    case "08":
      return base({ view: "load", challenge: null, showExample: false });
    case "09":
      return base({ view: "load", challenge: null, showExample: false });
    case "01":
    default:
      return base({});
  }
}
