import type { Arm } from "./events";

type Dot = "a" | "g" | "r" | "gray";

export type PurchaseCard = {
  id: string;
  title: string;
  amount: string;
  status: string;
  tone: Dot;
  outline?: "blk" | "bad";
};

type CartLine = { label: string; amount: string };

export type ChatNode =
  | { kind: "user"; text: string }
  | { kind: "bub"; text: string }
  | { kind: "pill"; tone: "dark" | "amb" | "plain" | "gray"; text: string; dot?: Dot; busy?: boolean }
  | {
      kind: "cart";
      merchant: string;
      signed: boolean;
      lines: CartLine[];
      total: string;
      approve: boolean;
    }
  | {
      kind: "card";
      tone: "amb" | "red" | "grn" | "gray";
      title: string;
      tag?: string;
      sub?: { text: string; dot?: Dot };
    };

export type ScenarioRow = {
  id: string;
  name: string;
  unprotected: string;
  protected: string;
};

export type LoadSnapshot = {
  phase: "idle" | "running" | "done";
  unprotectedBad: string;
  protectedBad: string;
  unprotectedMeta: string;
  protectedMeta: string;
  rows: ScenarioRow[];
  runsLabel?: string;
  runId?: string;
  /** Runs finished so far and the run total; set for live runs only. */
  completed?: number;
  total?: number;
  /** Live failures keyed by UI scenario id (promo, wrong, …). */
  failuresByScenario?: Record<string, FailureLog[]>;
  live?: boolean;
};

export type FailureLog = {
  time: string;
  summary: string;
  armLabel: string;
  run: string;
  simulated: boolean;
  prompt: string;
  explanation: string;
  approved?: string;
  blocked?: string;
  irreversible?: boolean;
  scenario?: string;
};

export type ScreenModel = {
  arm: Arm;
  purchasesOpen: boolean;
  infoOpen: boolean;
  view: "chat" | "load";
  phone: boolean;
  showExample: boolean;
  purchases: PurchaseCard[];
  chat: ChatNode[];
  load: LoadSnapshot;
  logScenario: string | null;
  openFailure: number | null;
  challenge: string | null;
  mandateId: string | null;
  signedCartId: string | null;
  purchaseId: string | null;
  notice: string | null;
  loadNotice: string | null;
};
