import { useCallback, useEffect, useRef, useState } from "react";
import { inTauri } from "./bindings";
import { demoUsage } from "./demo";
import type { UsageView } from "./App";

import { useCompletedRequests } from "./components/ProviderActivity";

const TTL = 5 * 60_000;
const SETTLE_MS = 3000;
const CACHE_KEY = "a3switch.provider-usage.v1";

type UsageProvider = "trae" | "workbuddy";

function finite(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function loadUsageCache(): Partial<Record<UsageProvider, UsageView>> {
  try {
    const raw = window.localStorage.getItem(CACHE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as Record<string, unknown> | null;
    const result: Partial<Record<UsageProvider, UsageView>> = {};
    for (const provider of ["trae", "workbuddy"] as const) {
      const entry = parsed?.[provider] as Record<string, unknown> | undefined;
      if (!entry) continue;
      const balance = finite(entry.balance);
      if (balance == null) continue;
      const updatedAt = finite(entry.updatedAt);
      result[provider] = {
        balance,
        quota: finite(entry.quota),
        updatedAt: updatedAt == null ? undefined : updatedAt,
      };
    }
    return result;
  } catch {
    return {};
  }
}

// Module-level cache: the last confirmed quota survives restarts and is shown
// immediately on the next launch while the official value is fetched in the
// background. Kept in sync by every successful fetch.
const cachedUsage: Partial<Record<UsageProvider, UsageView>> = loadUsageCache();
const usageListeners = new Set<() => void>();
const refreshRequests: Record<UsageProvider, Set<() => void>> = {
  trae: new Set(),
  workbuddy: new Set(),
};

/** Ask the mounted provider-page quota hook to re-fetch now (e.g. after a check-in). */
export function requestProviderUsageRefresh(provider: UsageProvider) {
  for (const listener of [...refreshRequests[provider]]) listener();
}

function persistUsageCache() {
  try {
    window.localStorage.setItem(CACHE_KEY, JSON.stringify(cachedUsage));
  } catch {
    // Keep the in-memory cache when storage is unavailable.
  }
}

function notifyUsage() {
  for (const listener of [...usageListeners]) listener();
}

/** Store a freshly fetched provider quota and wake every visible consumer. */
export function primeProviderUsage(provider: UsageProvider, usage: UsageView) {
  if (usage.balance == null || !Number.isFinite(usage.balance)) return;
  cachedUsage[provider] = { ...usage, updatedAt: usage.updatedAt ?? Date.now(), stale: false };
  persistUsageCache();
  notifyUsage();
}

function clearProviderUsage(provider: UsageProvider) {
  if (!(provider in cachedUsage)) return;
  delete cachedUsage[provider];
  persistUsageCache();
  notifyUsage();
}

export function getCachedProviderUsage(provider: UsageProvider): UsageView | null {
  return cachedUsage[provider] ?? null;
}

// Lives in App, so navigation does not discard a result or start a second request.
export function useUsage(provider: UsageProvider, fetchUsage: () => Promise<UsageView>, visible: boolean) {
  const initial = inTauri() ? getCachedProviderUsage(provider) : null;
  const [usage, setUsage] = useState<UsageView | null>(inTauri() ? initial : demoUsage);
  // A cached value that is still inside the TTL avoids a pointless refetch when
  // the provider page opens; a stale cache refreshes in the background.
  const [next, setNext] = useState(() => {
    const updatedAt = initial?.updatedAt;
    if (!inTauri() || updatedAt == null) return 0;
    return Date.now() - updatedAt < TTL ? updatedAt + TTL : 0;
  });
  const revision = useRef(0);
  const completed = useCompletedRequests(provider);
  const previousCount = useRef<number>();
  const [settleAt, setSettleAt] = useState<number | null>(null);

  // Keep this hook in step with background prefetches for the same provider.
  useEffect(() => {
    const sync = () => {
      const cached = getCachedProviderUsage(provider);
      if (cached) setUsage((current) => (current && current.updatedAt && cached.updatedAt && current.updatedAt > cached.updatedAt ? current : cached));
    };
    usageListeners.add(sync);
    return () => {
      usageListeners.delete(sync);
    };
  }, [provider]);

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
      const fresh: UsageView = { ...data, updatedAt: Date.now(), stale: false };
      primeProviderUsage(provider, fresh);
      setUsage(fresh);
    } catch {
      if (id === revision.current) setUsage(old => old && { ...old, stale: true });
    } finally {
      if (id === revision.current) setNext(Date.now() + TTL);
    }
  }, [fetchUsage, provider]);

  const reset = useCallback(() => {
    revision.current++;
    clearProviderUsage(provider);
    setUsage(null);
    setSettleAt(null);
    setNext(0);
  }, [provider]);

  // A check-in elsewhere (or another page) can ask mounted hooks to refresh
  // the official value right away.
  useEffect(() => {
    const listener = () => void refresh();
    refreshRequests[provider].add(listener);
    return () => {
      refreshRequests[provider].delete(listener);
    };
  }, [provider, refresh]);

  useEffect(() => {
    // A completed chat also updates the cache while another page is visible.
    const due = settleAt ?? (visible ? next : Infinity);
    if (!inTauri() || !Number.isFinite(due)) return;
    const timer = window.setTimeout(() => void refresh(), Math.max(0, due - Date.now()));
    return () => window.clearTimeout(timer);
  }, [visible, next, refresh, settleAt]);
  return { usage, refresh, reset };
}
