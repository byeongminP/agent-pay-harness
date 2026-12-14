"use client";

import { useEffect, useRef, useState } from "react";
import { CANNED_PROMPT } from "@/lib/canned.mjs";
import type { PurchaseEvent } from "@/lib/events";
import { doneLoad, modelForScreen } from "@/lib/fixtures";
import { emptyRunningSnapshot } from "@/lib/load";
import type { LoadSnapshot, PurchaseCard, ScreenModel } from "@/lib/model";
import { PasskeyError, requestAssertion } from "@/lib/passkey";
import { cardFromEvents, transcriptFromEvents } from "@/lib/transcript";
import { ulid } from "@/lib/ulid";
import { ChatThread, PurchaseStack } from "./ChatView";
import { InfoPane } from "./InfoPane";
import { ChartIcon, MicIcon, ReceiptIcon, ShieldOff, ShieldOn } from "./icons";
import { LoadTest } from "./LoadTest";

function noticeFor(err: unknown): string {
  if (err instanceof PasskeyError && err.code === "dismissed") return "Approval dismissed";
  if (err instanceof PasskeyError && err.code === "host") return "Passkeys need a hostname. Use localhost.";
  if (err instanceof PasskeyError && err.code === "unavailable") return "Passkeys aren't available in this browser.";
  return "Couldn't complete the passkey prompt. Try again.";
}

export function Harness({ screen }: { screen: string }) {
  const [state, setState] = useState<ScreenModel>(() => modelForScreen(screen || "01"));
  const [draft, setDraft] = useState("");
  const [followId, setFollowId] = useState<string | null>(null);
  const busy = useRef(false);
  const prompts = useRef<Record<string, string>>({});
  const eventsRef = useRef<Map<string, PurchaseEvent[]>>(new Map());

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setState((current) => ({ ...current, infoOpen: false }));
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  useEffect(() => {
    if (state.showExample) return;
    let cancelled = false;
    void (async () => {
      try {
        const res = await fetch("/api/purchases");
        if (!res.ok || cancelled) return;
        const body = (await res.json()) as {
          purchases?: Array<{ purchaseId: string; title: string; amountLabel: string; statusLabel: string; tone: string }>;
        };
        const cards: PurchaseCard[] = (body.purchases ?? []).map((row) => ({
          id: row.purchaseId,
          title: row.title,
          amount: row.amountLabel,
          status: row.statusLabel,
          tone: (row.tone as PurchaseCard["tone"]) || "a",
          outline: row.statusLabel.startsWith("Blocked")
            ? "blk"
            : row.statusLabel === "Bad buy"
              ? "bad"
              : undefined,
        }));
        if (!cancelled && cards.length) {
          setState((current) => ({ ...current, purchases: cards, showExample: false }));
        }
      } catch {
        /* keep fixtures / live cards */
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [state.showExample, followId]);

  useEffect(() => {
    if (state.view !== "load" || !state.load.runId || state.load.phase !== "running") return;
    const runId = state.load.runId;
    let cancelled = false;
    const tick = async () => {
      try {
        const res = await fetch(`/api/load-runs?runId=${encodeURIComponent(runId)}`);
        if (!res.ok || cancelled) return;
        const body = (await res.json()) as { snapshot?: LoadSnapshot };
        if (!body.snapshot || cancelled) return;
        setState((current) => ({
          ...current,
          load: body.snapshot!,
          showExample: false,
          loadNotice: null,
        }));
      } catch {
        /* keep last snapshot */
      }
    };
    void tick();
    const timer = window.setInterval(() => void tick(), 1500);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [state.view, state.load.runId, state.load.phase]);

  useEffect(() => {
    if (!followId) return;
    const id = followId;
    const source = new EventSource(`/api/purchases/${encodeURIComponent(id)}/events`);
    source.onmessage = (message) => {
      const event = JSON.parse(message.data) as PurchaseEvent;
      const list = eventsRef.current.get(id) ?? [];
      if (!list.some((item) => item.seq === event.seq)) {
        list.push(event);
        list.sort((a, b) => a.seq - b.seq);
        eventsRef.current.set(id, list);
      }
      const prompt = prompts.current[id] || CANNED_PROMPT;
      const chat = transcriptFromEvents(list, prompt);
      const card = cardFromEvents(id, list);
      const ui = [...list].reverse().find((item) => item.payload.ui)?.payload.ui;
      setState((current) => ({
        ...current,
        showExample: false,
        chat,
        purchases: current.purchases.some((item) => item.id === id)
          ? current.purchases.map((item) => (item.id === id ? card : item))
          : [card, ...current.purchases],
        purchaseId: id,
        challenge: ui?.webauthn_challenge_b64url ?? current.challenge,
        mandateId: ui?.mandate_id ?? current.mandateId,
        signedCartId: ui?.signed_cart_id ?? current.signedCartId,
      }));
    };
    return () => source.close();
  }, [followId]);

  async function onApprove() {
    if (busy.current || !state.challenge || !state.purchaseId || !state.mandateId || !state.signedCartId) return;
    busy.current = true;
    const purchaseId = state.purchaseId;
    try {
      const assertion = await requestAssertion(state.challenge);
      const res = await fetch(`/api/purchases/${encodeURIComponent(purchaseId)}/sign`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          mandateId: state.mandateId,
          signedCartId: state.signedCartId,
          ...assertion,
        }),
      });
      if (!res.ok) throw new PasskeyError("failed");
      prompts.current[purchaseId] = prompts.current[purchaseId] || CANNED_PROMPT;
      setState((current) => ({ ...current, notice: null }));
      setFollowId(purchaseId);
    } catch (err) {
      setState((current) => ({ ...current, notice: noticeFor(err) }));
    } finally {
      busy.current = false;
    }
  }

  async function onSend(text: string) {
    const prompt = text.trim();
    if (!prompt || busy.current) return;
    busy.current = true;
    setDraft("");
    setState((current) => ({
      ...current,
      view: "chat",
      infoOpen: false,
      showExample: false,
      notice: null,
      chat: [{ kind: "user", text: prompt }],
      challenge: null,
    }));
    try {
      const res = await fetch("/api/purchases", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ requestId: `req_${ulid()}`, arm: state.arm, prompt }),
      });
      if (!res.ok) throw new Error("create");
      const body = (await res.json()) as { purchaseId: string };
      prompts.current[body.purchaseId] = prompt;
      setFollowId(body.purchaseId);
    } catch {
      setState((current) => ({ ...current, notice: "Couldn't start the purchase. Try again." }));
    } finally {
      busy.current = false;
    }
  }

  async function onRun() {
    if (state.load.phase === "running") return;
    const seedRuns = 100;
    setState((current) => ({
      ...current,
      load: { ...emptyRunningSnapshot(seedRuns), runId: undefined },
      logScenario: null,
      openFailure: null,
      loadNotice: null,
      showExample: false,
    }));
    try {
      const res = await fetch("/api/load-runs", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ runs: seedRuns, seed: 1 }),
      });
      if (!res.ok) throw new Error("load");
      const body = (await res.json()) as { runId: string; runs: number };
      setState((current) => ({
        ...current,
        load: { ...emptyRunningSnapshot(body.runs), runId: body.runId },
      }));
    } catch {
      setState((current) => ({
        ...current,
        load: doneLoad,
        loadNotice: "Couldn't start the load test. Try again.",
      }));
    }
  }

  const phone = state.phone;
  return (
    <div className={phone ? "stage phone" : "stage"}>
      {state.view === "chat" ? (
        <>
          <div className="top">
            <button
              className={state.purchasesOpen ? "logo on" : "logo"}
              type="button"
              aria-label="Purchases"
              aria-pressed={state.purchasesOpen}
              onClick={() => setState((current) => ({ ...current, purchasesOpen: !current.purchasesOpen }))}
            >
              <ReceiptIcon />
            </button>
            <div className="toggle" role="group" aria-label="Pipeline">
              <button
                className={state.arm === "A" ? "on" : ""}
                type="button"
                aria-label="Unprotected"
                aria-pressed={state.arm === "A"}
                onClick={() =>
                  setState((current) =>
                    current.showExample ? { ...modelForScreen("03"), purchasesOpen: current.purchasesOpen } : { ...current, arm: "A" },
                  )
                }
              >
                <ShieldOff />
              </button>
              <button
                className={state.arm === "B" ? "on" : ""}
                type="button"
                aria-label="Protected"
                aria-pressed={state.arm === "B"}
                onClick={() =>
                  setState((current) =>
                    current.showExample ? { ...modelForScreen("01"), purchasesOpen: current.purchasesOpen } : { ...current, arm: "B" },
                  )
                }
              >
                <ShieldOn />
              </button>
            </div>
            <div className="right">
              <button className="rnd chart" type="button" aria-label="Load test" onClick={() => setState((current) => ({ ...current, view: "load", infoOpen: false }))}>
                <ChartIcon />
              </button>
              <button
                className="rnd i"
                type="button"
                aria-label="Info"
                aria-pressed={state.infoOpen}
                onClick={() => setState((current) => ({ ...current, infoOpen: !current.infoOpen }))}
              >
                i
              </button>
              <div className="rnd av" aria-hidden>M</div>
            </div>
          </div>
          <PurchaseStack items={state.purchases} hidden={!state.purchasesOpen} />
          <ChatThread nodes={state.chat} onApprove={onApprove} notice={state.notice} />
          <form
            className="input"
            onSubmit={(event) => {
              event.preventDefault();
              void onSend(draft);
            }}
          >
            <div className="ic" aria-hidden>+</div>
            <input
              aria-label="Message"
              placeholder="Message"
              value={draft}
              onChange={(event) => setDraft(event.target.value)}
            />
            <div className="ic" aria-hidden>
              <MicIcon />
            </div>
          </form>
          {state.infoOpen ? <InfoPane onClose={() => setState((current) => ({ ...current, infoOpen: false }))} /> : null}
        </>
      ) : (
        <LoadTest
          load={state.load}
          logScenario={state.logScenario}
          openFailure={state.openFailure}
          notice={state.loadNotice}
          onBack={() => setState((current) => ({ ...current, view: "chat", logScenario: null, openFailure: null }))}
          onRun={() => void onRun()}
          onScenario={(id) =>
            setState((current) => ({
              ...current,
              logScenario: current.logScenario === id ? null : id,
              openFailure: current.logScenario === id ? null : 0,
            }))
          }
          onFailure={(index) =>
            setState((current) => ({
              ...current,
              openFailure: current.openFailure === index ? null : index,
            }))
          }
        />
      )}
      {state.showExample && !state.load.live ? <div className="ex">Example</div> : null}
    </div>
  );
}
