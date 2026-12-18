import { inTauri, traeCloudUsages, workbuddyCloudUsages } from "./bindings";

export type CloudQuotaUsage = {
  balance: number | null;
  quota: number | null;
};

export type CloudUsageProvider = "workbuddy" | "trae";

export type CloudUsageSnapshot = {
  workbuddy: Record<string, CloudQuotaUsage>;
  trae: Record<string, CloudQuotaUsage>;
};

type CloudUsageRow = {
  uid: string;
  balance: number | null;
  quota: number | null;
};

const USAGE_CACHE_KEY = "a3switch.cloud-quota-usage.v1";
const EMPTY_SNAPSHOT: CloudUsageSnapshot = { workbuddy: {}, trae: {} };

function finiteUsage(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function parseUsageEntry(value: unknown): CloudQuotaUsage | null {
  if (!value || typeof value !== "object") return null;
  const raw = value as Record<string, unknown>;
  const balance = finiteUsage(raw.balance);
  const quota = finiteUsage(raw.quota);
  if (balance == null && quota == null) return null;
  return { balance, quota };
}

function parseUsageMap(value: unknown): Record<string, CloudQuotaUsage> {
  const map: Record<string, CloudQuotaUsage> = {};
  if (!value || typeof value !== "object" || Array.isArray(value)) return map;
  for (const [uid, entry] of Object.entries(value as Record<string, unknown>)) {
    const usage = parseUsageEntry(entry);
    if (uid && usage) map[uid] = usage;
  }
  return map;
}

function loadUsageSnapshot(): CloudUsageSnapshot {
  try {
    const raw = window.localStorage.getItem(USAGE_CACHE_KEY);
    if (!raw) return EMPTY_SNAPSHOT;
    const parsed = JSON.parse(raw) as Record<string, unknown> | null;
    return {
      workbuddy: parseUsageMap(parsed?.workbuddy),
      trae: parseUsageMap(parsed?.trae),
    };
  } catch {
    return EMPTY_SNAPSHOT;
  }
}

let snapshot: CloudUsageSnapshot = loadUsageSnapshot();
const listeners = new Set<() => void>();
const revisions: Record<CloudUsageProvider, number> = { workbuddy: 0, trae: 0 };
const inflight: Record<CloudUsageProvider, Promise<void> | null> = {
  workbuddy: null,
  trae: null,
};

function emit() {
  for (const listener of [...listeners]) listener();
}

/** Keep the last confirmed quota for each account when a refresh fails. */
function mergeUsageRows(
  previous: Record<string, CloudQuotaUsage>,
  rows: CloudUsageRow[],
): Record<string, CloudQuotaUsage> {
  let changed = false;
  const next = { ...previous };
  for (const row of rows) {
    const balance = finiteUsage(row.balance);
    const quota = finiteUsage(row.quota);
    if (balance == null) continue;
    const existing = previous[row.uid];
    if (!existing || existing.balance !== balance || existing.quota !== quota) {
      next[row.uid] = { balance, quota };
      changed = true;
    }
  }
  return changed ? next : previous;
}

function persistUsageSnapshot() {
  try {
    window.localStorage.setItem(USAGE_CACHE_KEY, JSON.stringify(snapshot));
  } catch {
    // Ignore storage failures; the in-memory snapshot stays available.
  }
}

export function subscribeCloudUsage(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function getCloudUsage(provider: CloudUsageProvider): Record<string, CloudQuotaUsage> {
  return snapshot[provider];
}

/**
 * Refresh one provider's quota cache. Non-forced calls share an in-flight
 * request, and updates are pushed to every subscribed view immediately.
 */
export function refreshCloudUsage(provider: CloudUsageProvider, force = false): Promise<void> {
  if (!inTauri()) return Promise.resolve();
  const active = inflight[provider];
  if (!force && active) return active;
  const revision = ++revisions[provider];
  let request!: Promise<void>;
  request = (async () => {
    try {
      const rows: CloudUsageRow[] = provider === "trae"
        ? await traeCloudUsages(force)
        : await workbuddyCloudUsages(force);
      if (revision !== revisions[provider]) return;
      const previous = snapshot[provider];
      const next = mergeUsageRows(previous, rows);
      if (next !== previous) {
        snapshot = { ...snapshot, [provider]: next };
        persistUsageSnapshot();
        emit();
      }
    } catch {
      // Keep the last cached quotas when a refresh fails.
    } finally {
      if (inflight[provider] === request) inflight[provider] = null;
    }
  })();
  inflight[provider] = request;
  return request;
}

/** Warm the quota cache at startup so opening Cloud Accounts is instant. */
export function prefetchCloudUsage() {
  void refreshCloudUsage("workbuddy");
  void refreshCloudUsage("trae");
}
