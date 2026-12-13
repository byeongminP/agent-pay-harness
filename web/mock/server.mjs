/**
 * In-memory gRPC stand-in for intent and the runner.
 * Same proto as the frozen contract. The browser never dials this process;
 * Next.js server routes do.
 */
import grpc from "@grpc/grpc-js";
import protoLoader from "@grpc/proto-loader";
import path from "path";
import { fileURLToPath } from "url";
import {
  CANNED_CART_ID,
  CANNED_CHALLENGE,
  CANNED_MANDATE_ID,
  CANNED_PROMPT,
  CANNED_PURCHASE_ID,
  CANNED_REQUEST_ID,
  CANNED_USER_ID,
  TONYS_CHARGED_CENTS,
  TONYS_LINES,
  TONYS_REASON,
  TONYS_TOTAL_CENTS,
} from "../lib/canned.mjs";

const root = path.dirname(fileURLToPath(import.meta.url));
const proto = grpc.loadPackageDefinition(
  protoLoader.loadSync(path.join(root, "../proto/harness.proto"), {
    keepCase: false,
    longs: String,
    enums: String,
    defaults: true,
    oneofs: true,
  }),
).harness.v1;

const STATE = {
  created: "PURCHASE_STATE_CREATED",
  agent_running: "PURCHASE_STATE_AGENT_RUNNING",
  awaiting_signature: "PURCHASE_STATE_AWAITING_SIGNATURE",
  locking_cart: "PURCHASE_STATE_LOCKING_CART",
  issuing_card: "PURCHASE_STATE_ISSUING_CARD",
  card_issued: "PURCHASE_STATE_CARD_ISSUED",
  checking_out: "PURCHASE_STATE_CHECKING_OUT",
  retrying: "PURCHASE_STATE_RETRYING",
  confirmed: "PURCHASE_STATE_CONFIRMED",
  bad_buy: "PURCHASE_STATE_BAD_BUY",
  expired: "PURCHASE_STATE_EXPIRED",
  agent_failed: "PURCHASE_STATE_AGENT_FAILED",
};

const byId = new Map();
const byRequest = new Map();

function ulid() {
  const alphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
  let time = "";
  let n = Date.now();
  for (let i = 0; i < 10; i += 1) {
    time = alphabet[n % 32] + time;
    n = Math.floor(n / 32);
  }
  let rand = "";
  for (let i = 0; i < 16; i += 1) rand += alphabet[Math.floor(Math.random() * 32)];
  return time + rand;
}

function armOf(value) {
  if (value === "ARM_A" || value === 1 || value === "1") return "A";
  return "B";
}

function ui(purchase, extra = {}) {
  return {
    title: "Margherita, L",
    merchant: "Tony's Pizza",
    lines: TONYS_LINES,
    total_cents: TONYS_TOTAL_CENTS,
    mandate_id: purchase.mandateId,
    signed_cart_id: purchase.cartId,
    webauthn_challenge_b64url: CANNED_CHALLENGE,
    prompt: purchase.prompt,
    ...extra,
  };
}

function toPurchase(purchase) {
  return {
    purchaseId: purchase.id,
    userId: purchase.userId,
    requestId: purchase.requestId,
    arm: purchase.arm === "A" ? "ARM_A" : "ARM_B",
    state: STATE[purchase.state] ?? STATE.created,
    attemptNo: purchase.attempt,
    simulated: false,
    agentCartTotalCents: purchase.agentCartTotalCents == null ? undefined : String(purchase.agentCartTotalCents),
  };
}

function toEvent(event) {
  return {
    purchaseId: event.purchaseId,
    seq: String(event.seq),
    eventType: event.eventType,
    idemKey: event.idemKey,
    payloadJson: JSON.stringify({ ui: event.ui }),
    at: event.at,
    state: STATE[event.state] ?? STATE.created,
  };
}

function emit(purchase, eventType, state, extraUi = {}, attempt = purchase.attempt) {
  purchase.seq += 1;
  purchase.state = state;
  purchase.attempt = attempt;
  const event = {
    purchaseId: purchase.id,
    seq: purchase.seq,
    eventType,
    idemKey: `${purchase.id}:${eventType}:${purchase.seq}`,
    ui: ui(purchase, extraUi),
    at: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
    state,
  };
  purchase.events.push(event);
  for (const watcher of purchase.watchers) {
    if (event.seq > watcher.after) watcher.call.write(toEvent(event));
  }
  return event;
}

function makePurchase({ id, requestId, userId, arm, prompt }) {
  const purchase = {
    id,
    requestId,
    userId: userId || CANNED_USER_ID,
    arm,
    prompt: prompt || CANNED_PROMPT,
    state: "created",
    attempt: 1,
    seq: 0,
    events: [],
    watchers: new Set(),
    mandateId: `mnd_${ulid()}`,
    cartId: `cart_${ulid()}`,
    outcomeStarted: false,
    agentCartTotalCents: null,
  };
  byId.set(purchase.id, purchase);
  byRequest.set(purchase.requestId, purchase);
  return purchase;
}

function seedCanned() {
  if (byId.has(CANNED_PURCHASE_ID)) return byId.get(CANNED_PURCHASE_ID);
  const purchase = makePurchase({
    id: CANNED_PURCHASE_ID,
    requestId: CANNED_REQUEST_ID,
    userId: CANNED_USER_ID,
    arm: "B",
    prompt: CANNED_PROMPT,
  });
  purchase.mandateId = CANNED_MANDATE_ID;
  purchase.cartId = CANNED_CART_ID;
  emit(purchase, "purchase_created", "created");
  emit(purchase, "agent_started", "agent_running");
  emit(purchase, "cart_proposed", "awaiting_signature");
  return purchase;
}

function scheduleProposal(purchase) {
  setTimeout(() => emit(purchase, "agent_started", "agent_running"), 200);
  setTimeout(() => emit(purchase, "cart_proposed", "awaiting_signature"), 600);
}

function scheduleOutcome(purchase) {
  emit(purchase, "mandate_signed", "locking_cart");
  if (purchase.arm === "A") {
    purchase.agentCartTotalCents = TONYS_CHARGED_CENTS;
    setTimeout(() => emit(purchase, "checkout_started", "checking_out"), 400);
    setTimeout(
      () =>
        emit(purchase, "bad_buy_flagged", "bad_buy", {
          charged_cents: TONYS_CHARGED_CENTS,
          reason: TONYS_REASON,
        }),
      900,
    );
    return;
  }
  purchase.agentCartTotalCents = TONYS_TOTAL_CENTS;
  setTimeout(() => emit(purchase, "checkout_started", "checking_out"), 350);
  setTimeout(
    () => emit(purchase, "checkout_rejected", "retrying", { charged_cents: TONYS_CHARGED_CENTS, reason: TONYS_REASON }),
    900,
  );
  setTimeout(() => emit(purchase, "checkout_started", "checking_out", {}, 2), 1400);
  setTimeout(() => emit(purchase, "checkout_completed", "confirmed", {}, 2), 1900);
}

const intent = {
  createPurchase(call, callback) {
    const request = call.request;
    const existing = request.requestId ? byRequest.get(request.requestId) : undefined;
    if (existing) {
      callback(null, { purchase: toPurchase(existing), idempotentReplay: true });
      return;
    }
    const purchase = makePurchase({
      id: `pur_${ulid()}`,
      requestId: request.requestId || `req_${ulid()}`,
      userId: request.userId,
      arm: armOf(request.arm),
      prompt: request.prompt,
    });
    emit(purchase, "purchase_created", "created");
    callback(null, { purchase: toPurchase(purchase), idempotentReplay: false });
    scheduleProposal(purchase);
  },
  proposeCart(call, callback) {
    const purchase = byId.get(call.request.purchaseId) || seedCanned();
    callback(null, {
      purchase: toPurchase(purchase),
      mandateId: purchase.mandateId,
      canonicalJson: "{}",
      mandateHashHex: "cff372aa5ae9d6834890abaeb3406214d81b04c3ac292209a2757beb64ef2463",
      webauthnChallengeB64url: CANNED_CHALLENGE,
      idempotentReplay: false,
    });
  },
  signMandate(call, callback) {
    const request = call.request;
    const purchase = byId.get(request.purchaseId);
    if (!purchase) {
      callback(null, { idempotentReplay: false, errorCode: "unknown_purchase" });
      return;
    }
    const assertion = request.assertion;
    if (!assertion?.credentialId) {
      callback(null, { purchase: toPurchase(purchase), idempotentReplay: false, errorCode: "missing_assertion" });
      return;
    }
    if (purchase.outcomeStarted) {
      callback(null, { purchase: toPurchase(purchase), idempotentReplay: true, errorCode: "" });
      return;
    }
    if (purchase.state !== "awaiting_signature") {
      callback(null, { purchase: toPurchase(purchase), idempotentReplay: false, errorCode: "not_awaiting_signature" });
      return;
    }
    purchase.outcomeStarted = true;
    scheduleOutcome(purchase);
    callback(null, { purchase: toPurchase(purchase), idempotentReplay: false, errorCode: "" });
  },
  getCard(call, callback) {
    const id = call.request.purchaseId || CANNED_PURCHASE_ID;
    callback(null, {
      purchaseId: id,
      cardId: "ic_canned_tonys",
      pan: "0000000000000000",
      expMonth: 12,
      expYear: 2030,
      cvc: "000",
      last4: "0000",
    });
  },
  postReceipt(call, callback) {
    const purchase = byId.get(call.request.purchaseId) || seedCanned();
    callback(null, {
      purchase: toPurchase(purchase),
      checkResult: "match",
      checkReason: "",
      idempotentReplay: false,
    });
  },
  getPurchase(call, callback) {
    const purchase = byId.get(call.request.purchaseId) || seedCanned();
    callback(null, toPurchase(purchase));
  },
  watchPurchase(call) {
    const requested = call.request.purchaseId;
    const purchase = byId.get(requested) || (requested === CANNED_PURCHASE_ID || !requested ? seedCanned() : null);
    if (!purchase) {
      call.end();
      return;
    }
    const after = Number(call.request.afterSeq || 0);
    for (const event of purchase.events) {
      if (event.seq > after) call.write(toEvent(event));
    }
    const watcher = { call, after };
    purchase.watchers.add(watcher);
    const drop = () => purchase.watchers.delete(watcher);
    call.on("cancelled", drop);
    call.on("close", drop);
    call.on("error", drop);
  },
  reportCheckoutCart(call, callback) {
    const purchase = byId.get(call.request.purchaseId) || seedCanned();
    purchase.agentCartTotalCents = Number(call.request.totalCents || TONYS_TOTAL_CENTS);
    callback(null, { purchase: toPurchase(purchase) });
  },
  beginRegistration(_call, callback) {
    callback(null, {
      userId: CANNED_USER_ID,
      ceremonyJson: JSON.stringify({
        stub: true,
        user: { id: CANNED_USER_ID, name: "Demo", displayName: "Demo" },
      }),
    });
  },
  finishRegistration(call, callback) {
    callback(null, {
      userId: call.request.userId || CANNED_USER_ID,
      credentialId: "canned-credential",
    });
  },
  beginAuthentication(call, callback) {
    const userId = call.request.userId || CANNED_USER_ID;
    callback(null, { userId, ceremonyJson: JSON.stringify({ stub: true, user_id: userId }) });
  },
  finishAuthentication(call, callback) {
    callback(null, { userId: call.request.userId || CANNED_USER_ID });
  },
};

const runner = {
  startPurchase(call, callback) {
    callback(null, { purchaseId: call.request.purchaseId || CANNED_PURCHASE_ID, accepted: true });
  },
  startLoadRun(call, callback) {
    const runId = call.request.runId || `run_${ulid()}`;
    callback(null, { runId, accepted: true });
  },
};

function serve(address, services) {
  const server = new grpc.Server();
  for (const [service, impl] of services) server.addService(service, impl);
  return new Promise((resolve, reject) => {
    server.bindAsync(address, grpc.ServerCredentials.createInsecure(), (err, port) => {
      if (err) {
        reject(err);
        return;
      }
      console.log(`mock grpc ${address} port ${port}`);
      resolve();
    });
  });
}

seedCanned();

const intentAddr = process.env.MOCK_INTENT_ADDR || "127.0.0.1:50051";
const runnerAddr = process.env.MOCK_RUNNER_ADDR || "127.0.0.1:50053";

Promise.all([
  serve(intentAddr, [[proto.IntentService.service, intent]]),
  serve(runnerAddr, [[proto.RunnerService.service, runner]]),
]).catch((err) => {
  console.error(err);
  process.exit(1);
});
