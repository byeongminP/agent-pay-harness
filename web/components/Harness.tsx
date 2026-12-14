"use client";

import { useCallback, useEffect, useState } from "react";
import { CANNED_PURCHASE_ID } from "@/lib/canned.mjs";
import { doneLoad, modelForScreen } from "@/lib/fixtures";
import { emptyRunningSnapshot } from "@/lib/load";
import type { LoadSnapshot, PurchaseCard, ScreenModel } from "@/lib/model";
import { PurchaseStack } from "./ChatView";
import { ChatReplay } from "./Replay";
import { InfoPane } from "./InfoPane";
import { ChartIcon, MicIcon, ReceiptIcon, ShieldOff, ShieldOn } from "./icons";
import { LoadTest } from "./LoadTest";

export function Harness({ screen }: { screen: string }) {
  const [state, setState] = useState<ScreenModel>(() => modelForScreen(screen || "01"));
  const [replayCard, setReplayCard] = useState<PurchaseCard | null>(null);
  const onPurchase = useCallback(
    (card: Omit<PurchaseCard, "id"> | null) => setReplayCard(card ? { ...card, id: CANNED_PURCHASE_ID } : null),
    [],
  );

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
  }, [state.showExample]);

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
  const stack = [
    ...(replayCard ? [replayCard] : []),
    ...state.purchases.filter((item) => item.id !== CANNED_PURCHASE_ID),
  ];
  return (
    <div className={phone ? "stage phone" : "stage"}>
      {state.view === "chat" ? (
        <div className="view" key="chat">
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
                onClick={() => setState((current) => ({ ...current, arm: "A" }))}
              >
                <ShieldOff />
              </button>
              <button
                className={state.arm === "B" ? "on" : ""}
                type="button"
                aria-label="Protected"
                aria-pressed={state.arm === "B"}
                onClick={() => setState((current) => ({ ...current, arm: "B" }))}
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
          <PurchaseStack items={stack} hidden={!state.purchasesOpen} />
          <ChatReplay key={state.arm} arm={state.arm} onPurchase={onPurchase} />
          <form className="input disabled" onSubmit={(event) => event.preventDefault()} aria-disabled>
            <div className="ic" aria-hidden>+</div>
            <input aria-label="Message" placeholder="Replay only: live requests are disabled" disabled />
            <div className="ic" aria-hidden>
              <MicIcon />
            </div>
          </form>
          <InfoPane open={state.infoOpen} onClose={() => setState((current) => ({ ...current, infoOpen: false }))} />
        </div>
      ) : (
        <div className="view" key="load">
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
        </div>
      )}
      {state.showExample && !state.load.live ? <div className="ex">Example</div> : null}
    </div>
  );
}
