import "server-only";

import { lookup } from "dns/promises";
import * as grpc from "@grpc/grpc-js";
import * as protoLoader from "@grpc/proto-loader";
import fs from "fs";
import path from "path";
import type { Arm, PurchaseEvent, UiPayload } from "./events";

// The proto lives at the repo root. Docker copies it to ./proto next to the app;
// host runs start from web/, so fall back to ../proto. HARNESS_PROTO_PATH overrides.
function protoPath(): string {
  const candidates = [
    process.env.HARNESS_PROTO_PATH,
    path.join(process.cwd(), "proto/harness.proto"),
    path.join(process.cwd(), "../proto/harness.proto"),
  ].filter((p): p is string => Boolean(p));
  const found = candidates.find((p) => fs.existsSync(p));
  if (!found) throw new Error(`harness.proto not found; tried ${candidates.join(", ")}`);
  return found;
}

const definition = protoLoader.loadSync(protoPath(), {
  keepCase: false,
  longs: String,
  enums: String,
  defaults: true,
  oneofs: true,
});

const proto = grpc.loadPackageDefinition(definition) as unknown as {
  harness: {
    v1: {
      IntentService: new (
        address: string,
        credentials: grpc.ChannelCredentials,
      ) => IntentClient;
      RunnerService: new (
        address: string,
        credentials: grpc.ChannelCredentials,
      ) => RunnerClient;
    };
  };
};

type IntentClient = {
  createPurchase: Unary<
    { requestId: string; arm: string; userId: string; prompt: string; simulated: boolean; deferRunner?: boolean },
    RawCreate
  >;
  signMandate: Unary<RawSignRequest, RawSign>;
  getPurchase: Unary<{ purchaseId: string }, RawPurchase>;
  listPurchases: Unary<{ userId: string; limit: number }, RawListPurchases>;
  watchPurchase: (request: { purchaseId: string; afterSeq: string }) => GrpcStream;
  beginRegistration: Unary<{ displayName: string }, { userId: string; ceremonyJson: string }>;
  finishRegistration: Unary<{ userId: string; credentialJson: string }, { userId: string; credentialId: string }>;
};

type RunnerClient = {
  startLoadRun: Unary<
    { runId: string; seed: string; agent: string; issuer: string; runs: number },
    { runId: string; accepted: boolean }
  >;
  getLoadRun: Unary<{ runId: string }, RawLoadRun>;
  listLoadRuns: Unary<{ limit: number }, { runs?: RawLoadRun[] }>;
};

type Unary<Req, Res> = (
  request: Req,
  callback: (err: grpc.ServiceError | null, res: Res) => void,
) => void;

type GrpcStream = {
  on(event: "data", cb: (raw: RawEvent) => void): void;
  on(event: "end", cb: () => void): void;
  on(event: "error", cb: (err: Error) => void): void;
  cancel: () => void;
};

type RawPurchase = {
  purchaseId?: string;
  userId?: string;
  requestId?: string;
  arm?: string | number;
  state?: string | number;
  attemptNo?: number | string;
  simulated?: boolean;
  agentCartTotalCents?: string | number | null;
};

type RawCreate = { purchase?: RawPurchase; idempotentReplay?: boolean };
type RawSign = { purchase?: RawPurchase; idempotentReplay?: boolean; errorCode?: string };
type RawSignRequest = {
  purchaseId: string;
  signedCartId: string;
  mandateId: string;
  assertion: {
    credentialId: string;
    authenticatorData: Buffer;
    clientDataJson: Buffer;
    signature: Buffer;
  };
};

type RawEvent = {
  purchaseId?: string;
  seq?: string | number;
  eventType?: string;
  idemKey?: string;
  payloadJson?: string;
  at?: string;
  state?: string | number;
};

type RawPurchaseSummary = {
  purchase?: RawPurchase;
  title?: string;
  amountLabel?: string;
  statusLabel?: string;
  tone?: string;
  payloadJson?: string;
};

type RawListPurchases = { purchases?: RawPurchaseSummary[] };

type RawLoadFailure = {
  purchaseId?: string;
  scenario?: string;
  arm?: string;
  time?: string;
  summary?: string;
  explanation?: string;
  approved?: string;
  blocked?: string;
  runIndex?: number | string;
  irreversible?: boolean;
  prompt?: string;
};

type RawLoadRun = {
  runId?: string;
  seed?: string | number;
  agent?: string;
  issuer?: string;
  runs?: number | string;
  scenarioMixJson?: string;
  armABadThrough?: string | number;
  armAFalseBlocks?: string | number;
  armBBadThrough?: string | number;
  armBFalseBlocks?: string | number;
  incompleteRuns?: string | number;
  perScenarioJson?: string;
  lastFailures?: RawLoadFailure[];
  startedAt?: string;
  finishedAt?: string;
  finished?: boolean;
  faultProfile?: string;
};

const STATE_BY_NAME: Record<string, string> = {
  PURCHASE_STATE_CREATED: "created",
  PURCHASE_STATE_AGENT_RUNNING: "agent_running",
  PURCHASE_STATE_AWAITING_SIGNATURE: "awaiting_signature",
  PURCHASE_STATE_LOCKING_CART: "locking_cart",
  PURCHASE_STATE_ISSUING_CARD: "issuing_card",
  PURCHASE_STATE_CARD_ISSUED: "card_issued",
  PURCHASE_STATE_CHECKING_OUT: "checking_out",
  PURCHASE_STATE_RETRYING: "retrying",
  PURCHASE_STATE_AWAITING_RECEIPT: "awaiting_receipt",
  PURCHASE_STATE_CANCELING_CARD: "canceling_card",
  PURCHASE_STATE_CONFIRMED: "confirmed",
  PURCHASE_STATE_BAD_BUY: "bad_buy",
  PURCHASE_STATE_EXPIRED: "expired",
  PURCHASE_STATE_AGENT_FAILED: "agent_failed",
};

const STATE_BY_NUMBER: Record<string, string> = {
  "1": "created",
  "2": "agent_running",
  "3": "awaiting_signature",
  "4": "locking_cart",
  "5": "issuing_card",
  "6": "card_issued",
  "7": "checking_out",
  "8": "retrying",
  "9": "awaiting_receipt",
  "10": "canceling_card",
  "11": "confirmed",
  "12": "bad_buy",
  "13": "expired",
  "14": "agent_failed",
};

export class GrpcError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "GrpcError";
  }
}

function unary<Req, Res>(fn: Unary<Req, Res>, request: Req, address: string): Promise<Res> {
  return new Promise((resolve, reject) => {
    fn(request, (err, res) => {
      if (err) reject(new GrpcError(`${err.message} @ ${address}`));
      else resolve(res);
    });
  });
}

let intentClient: Promise<{ client: IntentClient; address: string }> | undefined;
let runnerClient: Promise<{ client: RunnerClient; address: string }> | undefined;

/** Compose resolves intent and runner by service name. */
async function resolveAddr(envName: string, host: string, port: string): Promise<string> {
  if (process.env[envName]) return process.env[envName] as string;
  try {
    await lookup(host);
    return `${host}:${port}`;
  } catch {
    return `127.0.0.1:${port}`;
  }
}

function intent(): Promise<{ client: IntentClient; address: string }> {
  if (!intentClient) {
    intentClient = resolveAddr("INTENT_GRPC_ADDR", "intent", "50051").then((address) => ({
      client: new proto.harness.v1.IntentService(address, grpc.credentials.createInsecure()),
      address,
    }));
  }
  return intentClient;
}

function runner(): Promise<{ client: RunnerClient; address: string }> {
  if (!runnerClient) {
    runnerClient = resolveAddr("RUNNER_GRPC_ADDR", "runner", "50053").then((address) => ({
      client: new proto.harness.v1.RunnerService(address, grpc.credentials.createInsecure()),
      address,
    }));
  }
  return runnerClient;
}

function parseArm(value: unknown): Arm | null {
  if (value === "ARM_A" || value === 1 || value === "1") return "A";
  if (value === "ARM_B" || value === 2 || value === "2") return "B";
  return null;
}

function parseState(value: unknown): string {
  const key = String(value ?? "");
  return STATE_BY_NAME[key] ?? STATE_BY_NUMBER[key] ?? "created";
}

function armEnum(arm: Arm): string {
  return arm === "A" ? "ARM_A" : "ARM_B";
}

type CreatedPurchase = {
  purchaseId: string;
  userId: string;
  arm: Arm;
  state: string;
  idempotentReplay: boolean;
};

function readPurchase(raw: RawPurchase | undefined, fallbackArm: Arm): CreatedPurchase {
  const arm = parseArm(raw?.arm) ?? fallbackArm;
  return {
    purchaseId: raw?.purchaseId ?? "",
    userId: raw?.userId ?? "",
    arm,
    state: parseState(raw?.state),
    idempotentReplay: false,
  };
}

export async function createPurchase(input: {
  requestId: string;
  arm: Arm;
  userId: string;
  prompt: string;
}): Promise<CreatedPurchase> {
  const { client, address } = await intent();
  const res = await unary(
    client.createPurchase.bind(client),
    {
      requestId: input.requestId,
      arm: armEnum(input.arm),
      userId: input.userId,
      prompt: input.prompt,
      simulated: false,
    },
    address,
  );
  const purchase = readPurchase(res.purchase, input.arm);
  purchase.idempotentReplay = Boolean(res.idempotentReplay);
  return purchase;
}

export async function signMandate(input: {
  purchaseId: string;
  signedCartId: string;
  mandateId: string;
  credentialId: string;
  authenticatorData: Buffer;
  clientDataJSON: Buffer;
  signature: Buffer;
}): Promise<{ state: string; idempotentReplay: boolean; errorCode: string }> {
  const { client, address } = await intent();
  const res = await unary(
    client.signMandate.bind(client),
    {
      purchaseId: input.purchaseId,
      signedCartId: input.signedCartId,
      mandateId: input.mandateId,
      assertion: {
        credentialId: input.credentialId,
        authenticatorData: input.authenticatorData,
        clientDataJson: input.clientDataJSON,
        signature: input.signature,
      },
    },
    address,
  );
  return {
    state: parseState(res.purchase?.state),
    idempotentReplay: Boolean(res.idempotentReplay),
    errorCode: res.errorCode ?? "",
  };
}

export async function beginRegistration(displayName: string): Promise<{ userId: string; ceremonyJson: string }> {
  const { client, address } = await intent();
  return unary(client.beginRegistration.bind(client), { displayName }, address);
}

export async function finishRegistration(userId: string, credentialJson: string): Promise<{ userId: string; credentialId: string }> {
  const { client, address } = await intent();
  return unary(client.finishRegistration.bind(client), { userId, credentialJson }, address);
}

export async function startLoadRun(input: {
  runId: string;
  seed: string;
  runs: number;
  agent?: "scripted" | "llm";
}): Promise<{ runId: string; accepted: boolean }> {
  const { client, address } = await runner();
  return unary(
    client.startLoadRun.bind(client),
    {
      runId: input.runId,
      seed: input.seed,
      agent: input.agent === "llm" ? "llm" : "scripted",
      issuer: "sim",
      runs: input.runs,
    },
    address,
  );
}

type ListedPurchase = {
  purchaseId: string;
  title: string;
  amountLabel: string;
  statusLabel: string;
  tone: string;
};

export async function listPurchases(userId: string, limit = 40): Promise<ListedPurchase[]> {
  const { client, address } = await intent();
  const res = await unary(client.listPurchases.bind(client), { userId, limit }, address);
  return (res.purchases ?? []).map((row) => ({
    purchaseId: row.purchase?.purchaseId ?? "",
    title: row.title || "Purchase",
    amountLabel: row.amountLabel || "—",
    statusLabel: row.statusLabel || "",
    tone: row.tone || "a",
  }));
}

export type LoadRunView = {
  runId: string;
  seed: number;
  runs: number;
  finished: boolean;
  startedAt: string;
  armABadThrough: number;
  armAFalseBlocks: number;
  armBBadThrough: number;
  armBFalseBlocks: number;
  incompleteRuns: number;
  perScenarioJson: string;
  lastFailures: Array<{
    purchaseId: string;
    scenario: string;
    arm: string;
    time: string;
    summary: string;
    explanation: string;
    approved: string;
    blocked: string;
    runIndex: number;
    irreversible: boolean;
    prompt: string;
  }>;
};

function num(value: string | number | undefined): number {
  if (typeof value === "number") return value;
  if (typeof value === "string" && value !== "") return Number(value);
  return 0;
}

function mapLoadRun(raw: RawLoadRun): LoadRunView {
  return {
    runId: raw.runId ?? "",
    seed: num(raw.seed),
    runs: num(raw.runs),
    finished: Boolean(raw.finished),
    startedAt: raw.startedAt ?? "",
    armABadThrough: num(raw.armABadThrough),
    armAFalseBlocks: num(raw.armAFalseBlocks),
    armBBadThrough: num(raw.armBBadThrough),
    armBFalseBlocks: num(raw.armBFalseBlocks),
    incompleteRuns: num(raw.incompleteRuns),
    perScenarioJson: raw.perScenarioJson ?? "[]",
    lastFailures: (raw.lastFailures ?? []).map((f) => ({
      purchaseId: f.purchaseId ?? "",
      scenario: f.scenario ?? "",
      arm: f.arm ?? "",
      time: f.time ?? "",
      summary: f.summary ?? "",
      explanation: f.explanation ?? "",
      approved: f.approved ?? "",
      blocked: f.blocked ?? "",
      runIndex: num(f.runIndex),
      irreversible: Boolean(f.irreversible),
      prompt: f.prompt || "Large Margherita, Tony's, PIZZA10",
    })),
  };
}

export async function getLoadRun(runId: string): Promise<LoadRunView> {
  const { client, address } = await runner();
  const res = await unary(client.getLoadRun.bind(client), { runId }, address);
  return mapLoadRun(res);
}

export async function listLoadRuns(limit = 5): Promise<LoadRunView[]> {
  const { client, address } = await runner();
  const res = await unary(client.listLoadRuns.bind(client), { limit }, address);
  return (res.runs ?? []).map(mapLoadRun);
}

function parsePayload(json: string | undefined): { ui?: UiPayload } {
  if (!json) return {};
  try {
    const value = JSON.parse(json) as { ui?: UiPayload };
    if (value && typeof value === "object") return value;
  } catch {
    return {};
  }
  return {};
}

function normalizeEvent(raw: RawEvent): PurchaseEvent {
  return {
    purchaseId: raw.purchaseId ?? "",
    seq: Number(raw.seq ?? 0),
    eventType: raw.eventType ?? "",
    idemKey: raw.idemKey ?? "",
    payload: parsePayload(raw.payloadJson),
    at: raw.at ?? "",
    state: parseState(raw.state),
  };
}

export function watchPurchase(
  purchaseId: string,
  afterSeq: number,
  signal: AbortSignal,
  onEvent: (event: PurchaseEvent) => void,
): Promise<"ended" | "aborted"> {
  return intent().then(
    ({ client }) =>
      new Promise((resolve) => {
        const call = client.watchPurchase({ purchaseId, afterSeq: String(afterSeq) });
    let settled = false;
    const finish = (result: "ended" | "aborted") => {
      if (settled) return;
      settled = true;
      signal.removeEventListener("abort", onAbort);
      resolve(result);
    };
    const onAbort = () => {
      call.cancel();
      finish("aborted");
    };
    if (signal.aborted) {
      call.cancel();
      finish("aborted");
      return;
    }
    signal.addEventListener("abort", onAbort, { once: true });
        call.on("data", (raw) => {
          const event = normalizeEvent(raw);
          if (event.seq > afterSeq) onEvent(event);
        });
        call.on("end", () => finish("ended"));
        call.on("error", () => finish("ended"));
      }),
  );
}
