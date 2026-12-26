import { useCallback, useEffect, useRef, useState } from "react";
import { inTauri } from "./bindings";
import { demoUsage } from "./demo";
import type { UsageView } from "./App";

import { useCompletedRequests } from "./components/ProviderActivity";

const TTL = 5 * 60_000;
const SETTLE_MS = 3000;

// Lives in App, so navigation does not discard a result or start a second request.
export function useUsage(provider: "trae" | "workbuddy", fetchUsage: () => Promise<UsageView>, visible: boolean) {
  const [usage, setUsage] = useState<UsageView | null>(inTauri() ? null : demoUsage);
  const [next, setNext] = useState(0);
  const revision = useRef(0);
  const completed = useCompletedRequests(provider);
  const previousCount = useRef<number>();
  const [settleAt, setSettleAt] = useState<number | null>(null);

  useEffect(() => {
    if (completed == null) return;
    // The initial snapshot can include requests completed before the UI opened.
    if (previousCount.current != null && completed > previousCount.current) {
      setSettleAt(Date.now() + SETTLE_MS);
    }
    previousCount.current = completed;
  }, [completed]);
  const refresh = useCallback(async () => {
    if (!inTauri()) return;
    const id = ++revision.current;
    setSettleAt(null);
    setNext(Infinity);
    try {
      const data = await fetchUsage();
      if (id !== revision.current) return;
      if (data.balance == null || !Number.isFinite(data.balance)) throw Error("余额不可用");
      setUsage({ ...data, updatedAt: Date.now() });
    } catch {
      if (id === revision.current) setUsage(old => old && { ...old, stale: true });
    } finally {
      if (id === revision.current) setNext(Date.now() + TTL);
    }
  }, [fetchUsage]);

  const reset = useCallback(() => {
    revision.current++;
    setUsage(null);
    setSettleAt(null);
    setNext(0);
  }, []);

  useEffect(() => {
    // A completed chat also updates the cache while another page is visible.
    const due = settleAt ?? (visible ? next : Infinity);
    if (!inTauri() || !Number.isFinite(due)) return;
    const timer = window.setTimeout(() => void refresh(), Math.max(0, due - Date.now()));
    return () => window.clearTimeout(timer);
  }, [visible, next, refresh, settleAt]);
  return { usage, refresh, reset };
}
