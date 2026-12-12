import { useCallback, useEffect, useRef, useState } from "react";
import { inTauri, workbuddyCheckinStatus, workbuddyUsage, type WorkBuddyCheckinStatus } from "./bindings";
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

export function useWorkbuddyCredits(visible: boolean) {
  const balance = useUsage("workbuddy", workbuddyUsage, visible);
  const [checkin, setCheckin] = useState<WorkBuddyCheckinStatus | null>(null);
  const previous = useRef<boolean | undefined>(undefined);
  const nextSync = useRef(0);
  const generation = useRef(0);
  const sync = useCallback(async (claimed = false) => {
    const id = ++generation.current;
    const remote = claimed || Date.now() >= nextSync.current;
    if (remote) nextSync.current = Date.now() + TTL;
    if (claimed) void balance.refresh();
    try {
      const result = await workbuddyCheckinStatus(remote);
      if (id !== generation.current) return;
      if (!claimed && previous.current === false && result.checkedIn) void balance.refresh();
      if (previous.current === true && !result.checkedIn) nextSync.current = 0;
      if (!remote && result.checkedIn && !previous.current && !result.outcome?.credit) {
        nextSync.current = 0;
      }
      previous.current = result.checkedIn;
      setCheckin(result);
    } catch {
      // Preserve the last confirmed result during transient IPC failures.
    }
  }, [balance.refresh]);

  useEffect(() => {
    if (!visible || !inTauri()) return;
    let live = true;
    let timer: number;
    const poll = async () => {
      await sync();
      if (live) timer = window.setTimeout(poll, 3000);
    };
    timer = window.setTimeout(poll, 0);
    return () => { live = false; window.clearTimeout(timer); };
  }, [visible, sync]);

  const reset = useCallback(() => {
    generation.current++;
    previous.current = undefined;
    nextSync.current = 0;
    setCheckin(null);
    balance.reset();
  }, [balance.reset]);
  return { usage: balance.usage, checkin, sync, reset };
}
