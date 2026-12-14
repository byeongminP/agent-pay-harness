"use client";

import { useEffect, type Dispatch, type SetStateAction } from "react";
import type { LoadSnapshot, ScreenModel } from "./model";

const POLL_MS = 400;
const STALL_MS = 60_000;
const MAX_ERRORS = 10;
const STOPPED = "The load test stopped. Try again.";

type SetState = Dispatch<SetStateAction<ScreenModel>>;

/**
 * Keeps the load-test screen live: resumes an unfinished run when the screen
 * opens (page reload mid-run), then polls the Next API route while a run is in
 * progress. Gives up with a notice if the run stops reporting.
 */
export function useLoadRun(view: ScreenModel["view"], load: LoadSnapshot, setState: SetState) {
  const runId = load.runId;
  const running = load.phase === "running";

  // Resume: opening the load screen with no run in hand picks up an unfinished one.
  useEffect(() => {
    if (view !== "load" || runId || running) return;
    let cancelled = false;
    void (async () => {
      try {
        const res = await fetch("/api/load-runs?resume=1");
        if (!res.ok || cancelled) return;
        const body = (await res.json()) as { snapshot?: LoadSnapshot | null };
        const snapshot = body.snapshot;
        if (!snapshot || snapshot.phase !== "running" || cancelled) return;
        setState((current) =>
          current.load.runId || current.load.phase === "running"
            ? current
            : { ...current, load: snapshot, showExample: false, loadNotice: null },
        );
      } catch {
        /* nothing to resume */
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [view, runId, running, setState]);

  // Poll while running.
  useEffect(() => {
    if (view !== "load" || !runId || !running) return;
    let cancelled = false;
    let errors = 0;
    let lastDone = -1;
    let lastChange = Date.now();
    const stop = (current: ScreenModel): ScreenModel => ({
      ...current,
      load: { ...current.load, phase: "done" },
      loadNotice: STOPPED,
    });
    const tick = async () => {
      try {
        const res = await fetch(`/api/load-runs?runId=${encodeURIComponent(runId)}`, { cache: "no-store" });
        if (cancelled) return;
        if (!res.ok) throw new Error("poll");
        const body = (await res.json()) as { snapshot?: LoadSnapshot };
        const snapshot = body.snapshot;
        if (!snapshot) throw new Error("poll");
        errors = 0;
        if ((snapshot.completed ?? 0) !== lastDone) {
          lastDone = snapshot.completed ?? 0;
          lastChange = Date.now();
        }
        if (snapshot.phase === "running" && Date.now() - lastChange > STALL_MS) {
          setState(stop);
          return;
        }
        setState((current) => ({ ...current, load: snapshot, showExample: false, loadNotice: null }));
      } catch {
        errors += 1;
        if (errors >= MAX_ERRORS && !cancelled) setState(stop);
      }
    };
    void tick();
    const timer = window.setInterval(() => void tick(), POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [view, runId, running, setState]);
}
