import { useEffect, useState } from "react";

/** Keeps an element mounted for `ms` after `open` turns false so it can play an exit transition. */
export function usePresence(open: boolean, ms: number) {
  const [mounted, setMounted] = useState(open);
  useEffect(() => {
    if (open) {
      setMounted(true);
      return;
    }
    const id = window.setTimeout(() => setMounted(false), ms);
    return () => window.clearTimeout(id);
  }, [open, ms]);
  return { mounted: open || mounted, leaving: !open && mounted };
}
