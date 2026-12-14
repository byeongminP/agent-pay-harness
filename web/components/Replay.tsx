"use client";

import { useEffect, useState } from "react";
import type { Arm } from "@/lib/events";
import type { ChatNode, PurchaseCard } from "@/lib/model";
import { replayCart, scriptFor, SIGNED_PILL } from "@/lib/replay";
import { ChatThread } from "./ChatView";
import { usePresence } from "./presence";
import { Fingerprint } from "./icons";

/**
 * Plays the scripted chat for the selected arm. Remount (key by arm) to restart.
 * Messages arrive one at a time behind a typing indicator.
 */
export function ChatReplay({ arm, onPurchase }: { arm: Arm; onPurchase: (card: Omit<PurchaseCard, "id"> | null) => void }) {
  const [nodes, setNodes] = useState<ChatNode[]>([]);
  const [typing, setTyping] = useState(false);
  const [pressing, setPressing] = useState(false);
  const [passkey, setPasskey] = useState<"off" | "prompt" | "ok">("off");

  useEffect(() => {
    let alive = true;
    const timers = new Set<number>();
    const wait = (ms: number) =>
      new Promise<void>((resolve) => {
        const id = window.setTimeout(() => {
          timers.delete(id);
          resolve();
        }, ms);
        timers.add(id);
      });
    const push = (node: ChatNode) => setNodes((list) => [...list, node]);
    const patchLast = (fn: (node: ChatNode) => ChatNode) =>
      setNodes((list) => (list.length ? [...list.slice(0, -1), fn(list[list.length - 1])] : list));

    setNodes([]);
    setTyping(false);
    setPressing(false);
    setPasskey("off");
    onPurchase(null);

    void (async () => {
      for (const step of scriptFor(arm)) {
        if (!alive) return;
        switch (step.t) {
          case "user":
            await wait(step.pause);
            if (alive) push({ kind: "user", text: step.text });
            await wait(500);
            break;
          case "say":
            setTyping(true);
            await wait(step.typing);
            if (!alive) return;
            setTyping(false);
            push({ kind: "bub", text: step.text });
            await wait(700);
            break;
          case "tool":
            push({ kind: "pill", tone: "plain", text: step.busy, dot: "gray", busy: true });
            await wait(step.ms);
            if (!alive) return;
            patchLast((node) => (node.kind === "pill" ? { ...node, text: step.done, dot: step.done.startsWith("Charge") ? "a" : "g", busy: false } : node));
            await wait(600);
            break;
          case "node":
            await wait(step.pause);
            if (alive) push(step.node);
            await wait(500);
            break;
          case "approve":
            await wait(step.press);
            if (!alive) return;
            setPressing(true);
            await wait(350);
            setPasskey("prompt");
            await wait(step.modal * 0.7);
            if (!alive) return;
            setPasskey("ok");
            await wait(step.modal * 0.3);
            if (!alive) return;
            setPasskey("off");
            setPressing(false);
            setNodes((list) => list.map((node) => (node.kind === "cart" ? replayCart(false) : node)));
            push(SIGNED_PILL);
            await wait(700);
            break;
          case "purchase":
            onPurchase(step.card);
            break;
        }
      }
    })();

    return () => {
      alive = false;
      timers.forEach((id) => window.clearTimeout(id));
    };
    // onPurchase is a stable setter wrapper in Harness
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [arm]);

  return (
    <>
      <ChatThread nodes={nodes} typing={typing} pressing={pressing} />
      <PasskeyPrompt state={passkey} />
    </>
  );
}

function PasskeyPrompt({ state }: { state: "off" | "prompt" | "ok" }) {
  const { mounted, leaving } = usePresence(state !== "off", 200);
  if (!mounted) return null;
  return (
    <div className={leaving ? "modal leaving" : "modal"}>
      <div className="mscrim" />
      <div className="msheet" role="dialog" aria-label="Approve with passkey">
        <div className={state === "ok" ? "fp ok" : "fp"}>
          <Fingerprint />
        </div>
        <div className="mt">{state === "ok" ? "Approved" : "Approve with passkey"}</div>
        <div className="ms">Tony&apos;s Pizza · $1.85</div>
      </div>
    </div>
  );
}
