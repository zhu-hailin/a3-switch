import { useFeedback } from "./Feedback";
import { Fragment, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  inTauri,
  poolCheck,
  type PoolHealth,
  type ProviderConfig,
  traeCloudAccounts,
  traeCloudCancelAdd,
  traeCloudImport,
  traeCloudPollAdd,
  traeCloudPrepareAdd,
  traeCloudRemove,
  traeCloudRename,
  traeCloudRenew,
  traeCloudSwitch,
  type TraeCloudRenewResult,
  virtualDevicesOverview,
  type DevicesOverview,
  workbuddyCloudAccounts,
  workbuddyCloudLogin,
  workbuddyCloudRemove,
  workbuddyCloudRename,
  workbuddyCloudRenew,
  workbuddyCloudSetAutoRenew,
  workbuddyCloudSwitch,
  type AccountLimit,
  type TraeCloudAccount,
  type TraeCloudAccounts,
  type WorkBuddyCloudAccount,
  type WorkBuddyCloudAccounts,
  type WorkBuddyCloudRenewResult,
} from "../bindings";
import {
  getCloudUsage,
  refreshCloudUsage,
  subscribeCloudUsage,
  type CloudQuotaUsage,
} from "../cloudUsageCache";
import { quotaSortValue } from "../quota";
import { ProviderMark } from "./icons";
import { ProviderTabs, useStoredTab } from "./ProviderTabs";
import { QuotaMeter } from "./QuotaMeter";
import { DeviceInfoDialog, NewDeviceDialog, TraeLoginMethodDialog, TraeVdevLoginDialog } from "./DeviceDialogs";
import { PlatformGlyph, platformLabel } from "./PlatformGlyph";

import { useAccountSwitches } from "./ProviderActivity";

type Props = {
  providers: ProviderConfig[];
  onToggleSwitch: (id: string, enabled: boolean) => Promise<void>;
  onWorkbuddyChanged: () => Promise<void> | void;
  onTraeChanged: () => Promise<void> | void;
};

function reason(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

function formatExpiry(value: string | null) {
  if (!value) return "有效期未知";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "有效期未知";
  const remaining = date.getTime() - Date.now();
  if (remaining <= 0) return "已过期";
  const days = Math.ceil(remaining / 86400000);
  if (days >= 2) return `剩余 ${days} 天`;
  const hours = Math.max(1, Math.ceil(remaining / 3600000));
  return `剩余 ${hours} 小时`;
}

function maskUid(uid: string) {
  if (uid.length <= 12) return uid;
  return uid.slice(0, 8) + "…" + uid.slice(-4);
}

function avatarLabel(account: { nickname: string; uid: string }) {
  const text = account.nickname.trim();
  if (!text) return "W";
  if (text.startsWith("账号 ") || text.startsWith("Trae 账号")) {
    const key = account.uid.replace(/[^a-zA-Z0-9]/g, "").slice(0, 2).toUpperCase();
    return key || "W";
  }
  if (/^\d/.test(text)) {
    const digits = text.replace(/\D/g, "");
    return digits.slice(-2) || text.slice(0, 1);
  }
  return Array.from(text)[0]?.toUpperCase() ?? "W";
}

/**
 * Active rate limits for one account, rendered as a standalone block below
 * the account's other information: one model per line, soonest reset first,
 * with the limit reason on hover.
 */
function LimitBadges({ limits }: { limits?: AccountLimit[] }) {
  const now = Date.now() / 1000;
  const active = (limits ?? [])
    .filter((limit) => limit.until > now)
    .sort((a, b) => a.until - b.until);
  if (!active.length) return null;
  return (
    <div className="cloud-account-limits" role="status" aria-label="限流状态">
      {active.map((limit) => {
        const date = new Date(limit.until * 1000);
        const time = date.toLocaleTimeString("zh-CN", { hour12: false, hour: "2-digit", minute: "2-digit" });
        const day = date.toDateString() === new Date().toDateString() ? "" : `${date.getMonth() + 1}-${date.getDate()} `;
        return (
          <span key={(limit.model ?? "*") + ":" + limit.until} className="cloud-limit" title={limit.reason || undefined}>
            {limit.model ? limit.model + " " : ""}限流至 {day}{time}
          </span>
        );
      })}
    </div>
  );
}

function QuotaBar({ usage, loading }: { usage?: CloudQuotaUsage; loading: boolean }) {
  const balance = usage?.balance;
  if (balance == null || !Number.isFinite(balance)) {
    return <span className="cloud-quota-empty">{loading ? "读取额度…" : "额度 —"}</span>;
  }
  return <QuotaMeter balance={balance} className="cloud-quota" />;
}

const healthLabels: Record<PoolHealth, string> = {
  ready: "当前可用", empty: "额度耗尽", invalid: "登录失效", unauthorized: "授权待确认",
  limited: "限流中", network: "网络异常", unknown: "暂无法确认", removed: "已清理",
  rejected: "会话被拒",
};

type AccountSort = "default" | "quota-desc" | "quota-asc" | "name-asc" | "name-desc";

const accountSorts: { value: AccountSort; label: string }[] = [
  { value: "default", label: "默认排序" },
  { value: "quota-desc", label: "额度从高到低" },
  { value: "quota-asc", label: "额度从低到高" },
  { value: "name-asc", label: "名称 A→Z" },
  { value: "name-desc", label: "名称 Z→A" },
];

function readAccountSort(provider: string): AccountSort {
  try {
    const value = window.localStorage.getItem(`a3switch.cloud-sort.${provider}`);
    if (accountSorts.some((option) => option.value === value)) return value as AccountSort;
  } catch {
    // Storage may be unavailable; fall back to the default order.
  }
  return "default";
}

function sortAccounts<T extends { uid: string; nickname: string; active: boolean }>(
  accounts: T[],
  sort: AccountSort,
  usages: Record<string, CloudQuotaUsage>,
): T[] {
  if (sort === "default") return accounts;
  const next = [...accounts];
  if (sort === "name-asc" || sort === "name-desc") {
    const sign = sort === "name-asc" ? 1 : -1;
    next.sort((a, b) =>
      a.nickname.localeCompare(b.nickname, "zh-CN") * sign || a.uid.localeCompare(b.uid)
    );
    return next;
  }
  const balance = (account: T) => quotaSortValue(usages[account.uid]?.balance);
  const sign = sort === "quota-desc" ? -1 : 1;
  next.sort((a, b) => {
    const av = balance(a);
    const bv = balance(b);
    if (av == null && bv == null) return a.nickname.localeCompare(b.nickname, "zh-CN");
    if (av == null) return 1;
    if (bv == null) return -1;
    if (av === bv) return a.nickname.localeCompare(b.nickname, "zh-CN");
    return (av - bv) * sign;
  });
  return next;
}

function usePool(
  id: "trae" | "workbuddy",
  accounts: { uid: string; nickname: string; active: boolean }[],
  props: Pick<Props, "providers" | "onToggleSwitch">,
  busy: string | null, setBusy: (v: string | null) => void,
  report: (v: string) => void, reload: () => Promise<void>, disabled: boolean,
  sort: AccountSort, onSortChange: (sort: AccountSort) => void,
) {
  const [states, setStates] = useState<Record<string, PoolHealth>>({});
  const { notify, confirmAction } = useFeedback();
  const providerName = id === "trae" ? "Trae" : "WorkBuddy";
  const switches = useAccountSwitches()[id];
  const last = useRef(switches);
  const enabled = props.providers.find(p => p.id === id)?.autoSwitch ?? false;
  const invalid = accounts.filter(a => !a.active && states[a.uid] === "invalid");
  const activeInvalid = accounts.some(a => a.active && states[a.uid] === "invalid");
  const reset = () => setStates({});
  useEffect(() => {
    if (last.current === switches) return;
    last.current = switches;
    reset();
    notify("info", providerName + " 已自动切换账号");
    void reload();
  }, [switches]);
  useEffect(() => {
    if (busy && !busy.startsWith("pool-") && busy !== "rename") reset();
  }, [busy]);

  const run = async (action: "check" | "clean" | "switch") => {
    const clean = action === "clean";
    if (clean) {
      const names = invalid.map(a => a.nickname + " · " + maskUid(a.uid)).join("\n");
      if (!invalid.length) return;
      const confirmed = await confirmAction({
        title: "清理 " + providerName + " 失效账号",
        text: `将复检以下 ${invalid.length} 个账号并移除失效凭据。当前账号和已恢复的账号会保留。\n\n${names}`,
        action: "确认清理",
        danger: true,
      });
      if (!confirmed) return;
    }
    setBusy("pool-" + action);
    try {
      if (action === "switch") {
        await props.onToggleSwitch(id, !enabled);
        return;
      }
      if (!clean) setStates({});
      const result = await poolCheck(id, clean ? invalid.map(a => a.uid) : undefined);
      const values = Object.values(result.states);
      setStates(previous => clean ? { ...previous, ...result.states } : result.states);
      const removed = values.filter(s => s === "removed").length;
      const ready = values.filter(s => s === "ready").length;
      const rejected = values.filter(s => s === "rejected").length;
      notify("info", providerName + (clean ? " 账号清理" : " 账号检测"), clean ? `已清理 ${removed} 个，保留 ${invalid.length - removed} 个`
        : `正常 ${ready} / ${accounts.length}${rejected ? `，会话被拒 ${rejected}` : ""}`);
      await reload();
      if (result.errors.length) report(result.errors.join("；"));
    } catch (e) {
      report(reason(e));
    } finally {
      setBusy(null);
    }
  };

  const locked = !!busy || disabled || !inTauri();
  return {
    reset,
    badge(uid: string) {
      const value = states[uid];
      return value && <span className="pool-health" data-health={value}>{healthLabels[value]}</span>;
    },
    controls: (
      <div className="pool-controls">
        <button className="button" disabled={locked || !accounts.length} onClick={() => void run("check")}
          title="检查登录和额度，并发送一条“你好”验证真实会话；每个账号会消耗少量积分">
          {busy === "pool-check" ? "检测中…" : "一键检测"}
        </button>
        <button className="button" disabled={locked || !invalid.length} onClick={() => void run("clean")}
          title="只清理已确认登录失效的非当前账号">
          {busy === "pool-clean" ? "复检中…" : `清理失效账号${invalid.length ? " (" + invalid.length + ")" : ""}`}
        </button>
        <label className="account-sort">
          <span>排序</span>
          <select
            aria-label={(id === "trae" ? "Trae" : "WorkBuddy") + " 账号排序"}
            title="按统一刻度排序：2,000 为满，超过部分计入溢出"
            value={sort}
            onChange={(event) => onSortChange(event.target.value as AccountSort)}
          >
            {accountSorts.map((option) => (
              <option key={option.value} value={option.value}>{option.label}</option>
            ))}
          </select>
        </label>
        <span className="cloud-account-meta" role="status">
          {activeInvalid && "当前账号失效，切换后可清理"}
        </span>
        <button className="button cloud-renew" aria-pressed={enabled} aria-label={(id === "trae" ? "Trae" : "WorkBuddy") + " 自动切号"}
          disabled={locked} onClick={() => void run("switch")}
          title="当前账号登录失效、额度耗尽或被限流时，自动切换到本供应商内可用的账号，并重试一次当前请求">
          自动切号：{enabled ? "开" : "关"}
        </button>
      </div>
    ),
  };
}

export function CloudAccounts({ onWorkbuddyChanged, onTraeChanged, ...poolProps }: Props) {
  const usages = useSyncExternalStore(
    subscribeCloudUsage,
    () => getCloudUsage("workbuddy")
  );
  const traeUsages = useSyncExternalStore(
    subscribeCloudUsage,
    () => getCloudUsage("trae")
  );
  const [data, setData] = useState<WorkBuddyCloudAccounts | null>(null);
  const [renews, setRenews] = useState<Record<string, WorkBuddyCloudRenewResult>>({});
  const [loading, setLoading] = useState(true);
  const [usageLoading, setUsageLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const { notify, confirmAction } = useFeedback();
  const reportWorkBuddy = (text: string) => notify("error", "WorkBuddy 账号", text);
  const reportTrae = (text: string) => notify("error", "Trae 账号", text);
  /** WorkBuddy account just added by browser login, until it becomes active. */
  const [pendingWorkbuddyUid, setPendingWorkbuddyUid] = useState<string | null>(null);
  const [editingUid, setEditingUid] = useState<string | null>(null);
  const [providerTab, setProviderTab] = useStoredTab<"workbuddy" | "trae">(
    "a3switch.cloud-provider-tab", "workbuddy", ["workbuddy", "trae"]
  );
  const [draftName, setDraftName] = useState("");
  const [workbuddySort, setWorkbuddySort] = useState<AccountSort>(() => readAccountSort("workbuddy"));
  const [traeData, setTraeData] = useState<TraeCloudAccounts | null>(null);
  const [traeSort, setTraeSort] = useState<AccountSort>(() => readAccountSort("trae"));
  const [traeLoading, setTraeLoading] = useState(true);
  const [traeUsageLoading, setTraeUsageLoading] = useState(true);
  const [traeBusy, setTraeBusy] = useState<string | null>(null);
  const [traeRenews, setTraeRenews] = useState<Record<string, TraeCloudRenewResult>>({});
  const [traeEditingUid, setTraeEditingUid] = useState<string | null>(null);
  const [traeDraftName, setTraeDraftName] = useState("");
  const [traeAddBackup, setTraeAddBackup] = useState<string | null>(null);
  /** Virtual device pool, used to show each Trae account's device. */
  const [pool, setPool] = useState<DevicesOverview | null>(null);
  /** Account waiting for its first virtual device (e.g. just added). */
  const [assignFor, setAssignFor] = useState<TraeCloudAccount | null>(null);
  /** Virtual-device OAuth login dialog (registers a pool device at login). */
  const [oauthLogin, setOauthLogin] = useState(false);
  /** Login-method chooser shown when adding a Trae account. */
  const [loginMethod, setLoginMethod] = useState(false);
  /** Device whose info dialog is open. */
  const [infoId, setInfoId] = useState<string | null>(null);
  const traeAddRun = useRef(0);
  const usageRevision = useRef(0);
  const traeUsageRevision = useRef(0);
  const alive = useRef(true);

  const loadUsages = useCallback(async (force = false) => {
    if (!inTauri()) {
      setUsageLoading(false);
      return;
    }
    const id = ++usageRevision.current;
    setUsageLoading(true);
    try {
      await refreshCloudUsage("workbuddy", force);
    } finally {
      if (alive.current && id === usageRevision.current) setUsageLoading(false);
    }
  }, []);

  const load = useCallback(async (refresh = false) => {
    if (!inTauri()) {
      setLoading(false);
      return;
    }
    setLoading(true);
    try {
      const next = await workbuddyCloudAccounts(refresh);
      if (alive.current) {
        setData(next);
        setEditingUid((uid) => (uid && next.accounts.some((account) => account.uid === uid) ? uid : null));
      }
    } catch (cause) {
      if (alive.current) reportWorkBuddy(reason(cause));
    } finally {
      if (alive.current) setLoading(false);
    }
  }, []);

  const loadTraeUsages = useCallback(async (force = false) => {
    if (!inTauri()) {
      setTraeUsageLoading(false);
      return;
    }
    const id = ++traeUsageRevision.current;
    setTraeUsageLoading(true);
    try {
      await refreshCloudUsage("trae", force);
    } finally {
      if (alive.current && id === traeUsageRevision.current) setTraeUsageLoading(false);
    }
  }, []);

  const loadTrae = useCallback(async (refresh = false) => {
    if (!inTauri()) {
      setTraeLoading(false);
      return;
    }
    setTraeLoading(true);
    try {
      const next = await traeCloudAccounts(refresh);
      if (alive.current) {
        setTraeData(next);
        setTraeEditingUid((uid) => (uid && next.accounts.some((account) => account.uid === uid) ? uid : null));
      }
    } catch (cause) {
      if (alive.current) reportTrae(reason(cause));
    } finally {
      if (alive.current) setTraeLoading(false);
    }
  }, []);

  const loadPool = useCallback(async () => {
    if (!inTauri()) return;
    try {
      const next = await virtualDevicesOverview();
      if (alive.current) setPool(next);
    } catch {
      // The account list still works when the device pool cannot be read.
    }
  }, []);

  useEffect(() => {
    alive.current = true;
    void load();
    void loadTrae();
    void loadUsages();
    void loadTraeUsages();
    void loadPool();
    return () => {
      alive.current = false;
      if (inTauri()) void traeCloudCancelAdd().catch(() => undefined);
    };
  }, [load, loadTrae, loadUsages, loadTraeUsages, loadPool]);

  // Read only the local vault while this page is open; no upstream calls.
  useEffect(() => {
    if (!inTauri() || busy || refreshing || loading) return;
    let live = true;
    const read = () => {
      if (document.hidden) return;
      void workbuddyCloudAccounts().then(next => {
        if (live) setData(next);
      }).catch(e => { if (live) reportWorkBuddy(reason(e)); });
    };
    const timer = window.setInterval(read, 60000);
    document.addEventListener("visibilitychange", read);
    return () => {
      live = false;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", read);
    };
  }, [busy, refreshing, loading]);

  const sortedWorkbuddyAccounts = useMemo(
    () => sortAccounts(data?.accounts ?? [], workbuddySort, usages),
    [data?.accounts, workbuddySort, usages]
  );
  // The pending notice only holds while that account is still in the pool and
  // still not the active one (for example after an automatic switch or a
  // reload).
  useEffect(() => {
    if (!pendingWorkbuddyUid) return;
    const pending = data?.accounts.find((account) => account.uid === pendingWorkbuddyUid);
    if (!pending || pending.active) setPendingWorkbuddyUid(null);
  }, [data?.accounts, pendingWorkbuddyUid]);
  const sortedTraeAccounts = useMemo(
    () => sortAccounts(traeData?.accounts ?? [], traeSort, traeUsages),
    [traeData?.accounts, traeSort, traeUsages]
  );
  const changeWorkbuddySort = useCallback((next: AccountSort) => {
    setWorkbuddySort(next);
    try { window.localStorage.setItem("a3switch.cloud-sort.workbuddy", next); } catch { /* ignore */ }
  }, []);
  const changeTraeSort = useCallback((next: AccountSort) => {
    setTraeSort(next);
    try { window.localStorage.setItem("a3switch.cloud-sort.trae", next); } catch { /* ignore */ }
  }, []);

  const wbPool = usePool("workbuddy", data?.accounts ?? [], poolProps, busy, setBusy, reportWorkBuddy,
    async () => { await load(); await loadUsages(true); }, refreshing || loading || usageLoading,
    workbuddySort, changeWorkbuddySort);
  const traePool = usePool("trae", traeData?.accounts ?? [], poolProps, traeBusy, setTraeBusy, reportTrae,
    async () => { await loadTrae(); await loadTraeUsages(true); }, refreshing || traeLoading || traeUsageLoading,
    traeSort, changeTraeSort);

  const refreshAll = async () => {
    if (!inTauri() || refreshing || busy !== null || traeBusy !== null) return;
    wbPool.reset();
    traePool.reset();
    setRefreshing(true);
    try {
      // Re-check availability (including token renewal) before fetching quotas,
      // so refreshed tokens are used and status changes reach the list view.
      await Promise.all([load(true), loadTrae(true)]);
      await Promise.all([loadUsages(true), loadTraeUsages(true)]);
      await loadTrae();
    } finally {
      if (alive.current) setRefreshing(false);
    }
  };

  const addAccount = async (account?: WorkBuddyCloudAccount) => {
    if (!inTauri() || busy !== null) return;
    setBusy(account ? "reauth:" + account.uid : "login");
    try {
      const next = await workbuddyCloudLogin(account?.uid);
      if (!alive.current) return;
      setData(next);
      setRenews({});
      void loadUsages(true);
      const addedUid = next.addedUid ?? null;
      const updated = next.accounts.find(a => a.uid === (account?.uid ?? addedUid ?? next.activeUid));
      if (account && !updated?.refreshable) reportWorkBuddy("未获得新的续期授权，请重新登录原账号。");
      if (updated?.active) {
        setPendingWorkbuddyUid(null);
        await onWorkbuddyChanged();
      } else if (addedUid && updated) {
        // The login succeeded but only joined the pool: the current account
        // is unchanged. Make that visible instead of leaving the page as it was.
        setPendingWorkbuddyUid(addedUid);
        notify(
          "warning",
          "WorkBuddy 新账号已入池，但未切换为当前",
          `已添加「${updated.nickname || addedUid}」。当前账号未改变，请求仍使用原账号；点击「切换为当前」才会启用它。`,
        );
      }
    } catch (cause) {
      if (alive.current) reportWorkBuddy(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const switchAccount = async (account: WorkBuddyCloudAccount) => {
    if (!inTauri() || busy !== null) return;
    setBusy(`switch:${account.uid}`);
    try {
      const next = await workbuddyCloudSwitch(account.uid);
      if (alive.current) setData(next);
      if (alive.current) setPendingWorkbuddyUid(null);
      void loadUsages();
      await onWorkbuddyChanged();
    } catch (cause) {
      if (alive.current) reportWorkBuddy(reason(cause));
      try {
        const next = await workbuddyCloudAccounts();
        if (alive.current) setData(next);
      } catch {
        // Keep the previous list when the refresh also fails.
      }
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const removeAccount = async (account: WorkBuddyCloudAccount) => {
    if (!inTauri() || busy !== null) return;
    const hint = account.active
      ? `将移除当前账号「${account.nickname}」在本机保存的凭据。如果还有其他账号，会自动切换到下一个。`
      : `将移除账号「${account.nickname}」在本机保存的凭据。`;
    if (!await confirmAction({ title: "删除 WorkBuddy 账号", text: hint, action: "删除账号", danger: true })) {
      return;
    }
    setBusy(`remove:${account.uid}`);
    try {
      const next = await workbuddyCloudRemove(account.uid);
      if (alive.current) setData(next);
      if (alive.current && pendingWorkbuddyUid === account.uid) setPendingWorkbuddyUid(null);
      if (account.active) await onWorkbuddyChanged();
      void loadUsages();
    } catch (cause) {
      if (alive.current) reportWorkBuddy(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const startRename = (account: WorkBuddyCloudAccount) => {
    setEditingUid(account.uid);
    setDraftName(account.nickname);
  };

  const cancelRename = () => {
    if (busy !== null) return;
    setEditingUid(null);
    setDraftName("");
  };

  const saveRename = async (account: WorkBuddyCloudAccount) => {
    if (!inTauri() || busy !== null) return;
    setBusy(`rename:${account.uid}`);
    try {
      const next = await workbuddyCloudRename(account.uid, draftName);
      if (alive.current) {
        setData(next);
        setEditingUid(null);
        setDraftName("");
      }
    } catch (cause) {
      if (alive.current) reportWorkBuddy(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const importTrae = async () => {
    if (!inTauri() || traeBusy !== null) return;
    setTraeBusy("import");
    try {
      const next = await traeCloudImport();
      if (alive.current) setTraeData(next);
      void loadTraeUsages(true);
      void loadPool();
      await onTraeChanged();
    } catch (cause) {
      if (alive.current) reportTrae(reason(cause));
    } finally {
      if (alive.current) setTraeBusy(null);
    }
  };

  const cancelTraeAdd = async () => {
    traeAddRun.current += 1;
    setTraeBusy(null);
    setTraeAddBackup(null);
    try {
      await traeCloudCancelAdd();
    } catch {
      // Clearing the local waiting state is enough if the backend flow is gone.
    }
  };

  // The login method dialog already explains and confirms the client reset.
  const addTraeAccount = async () => {
    if (!inTauri() || traeBusy !== null || busy !== null) return;
    const run = ++traeAddRun.current;
    setTraeBusy("add-prepare");
    setTraeAddBackup(null);
    try {
      const prepared = await traeCloudPrepareAdd();
      if (!alive.current || traeAddRun.current !== run) return;
      setTraeAddBackup(prepared.backupPath);
      setTraeBusy("add-wait");
      const started = Date.now();
      while (alive.current && traeAddRun.current === run) {
        if (Date.now() - started > 300000) {
          throw new Error(
            "等待 Trae 登录超时。如果已经在 Trae 中登录完成，可点击“导入当前登录”；登录文件备份：" +
              prepared.backupPath
          );
        }
        await new Promise((resolve) => window.setTimeout(resolve, 1200));
        if (!alive.current || traeAddRun.current !== run) return;
        const poll = await traeCloudPollAdd();
        if (!alive.current || traeAddRun.current !== run) return;
        if (poll.status === "added" && poll.accounts) {
          setTraeData(poll.accounts);
          setTraeAddBackup(null);
          void loadTraeUsages(true);
          // Whether this login captured an account that is new to the pool is
          // decided by the backend (`poll.existed`), not by diffing against a
          // possibly stale `traeData` closure. Re-logging an expired account
          // only refreshes its credential and keeps its device binding, so it
          // must never be offered a fresh device.
          const captured = poll.accounts.accounts.find((account) => account.uid === poll.uid);
          if (!poll.existed && captured) {
            // Load the fresh pool first so the assignment dialog offers the
            // real list of spare devices (or falls straight into "new"), and
            // only prompt when the account really holds no device.
            let latest: DevicesOverview | null = null;
            try {
              latest = await virtualDevicesOverview();
              if (alive.current) setPool(latest);
            } catch {
              // The dialog still works with an empty list: it offers "new".
            }
            if (!alive.current) return;
            const alreadyHeld = latest
              ? !latest.unbound.some((brief) => brief.uid === captured.uid)
              : false;
            if (!alreadyHeld) setAssignFor(captured);
          }
          if (poll.activeChanged) await onTraeChanged();
          return;
        }
      }
    } catch (cause) {
      if (alive.current && traeAddRun.current === run) {
        reportTrae(reason(cause));
        void traeCloudCancelAdd().catch(() => undefined);
        try {
          const next = await traeCloudAccounts();
          if (alive.current && traeAddRun.current === run) setTraeData(next);
        } catch {
          // Keep the previous list when the refresh also fails.
        }
      }
    } finally {
      if (alive.current && traeAddRun.current === run) {
        setTraeBusy(null);
        setTraeAddBackup(null);
      }
    }
  };

  const renewTraeAll = async () => {
    if (!inTauri() || traeBusy !== null || !traeData?.accounts.length) return;
    setTraeBusy("renew-all");
    setTraeRenews({});
    try {
      const report = await traeCloudRenew();
      if (!alive.current) return;
      setTraeRenews(Object.fromEntries(report.results.map((item) => [item.uid, item])));
      await loadTrae(false);
      void loadTraeUsages(true);
      await onTraeChanged();
    } catch (cause) {
      if (alive.current) reportTrae(reason(cause));
    } finally {
      if (alive.current) setTraeBusy(null);
    }
  };

  const switchTrae = async (account: TraeCloudAccount) => {
    if (!inTauri() || traeBusy !== null) return;
    setTraeBusy(`switch:${account.uid}`);
    try {
      const next = await traeCloudSwitch(account.uid);
      if (alive.current) setTraeData(next);
      void loadTraeUsages();
      await onTraeChanged();
    } catch (cause) {
      if (alive.current) reportTrae(reason(cause));
      try {
        const next = await traeCloudAccounts();
        if (alive.current) setTraeData(next);
      } catch {
        // Keep the previous list when the refresh also fails.
      }
    } finally {
      if (alive.current) setTraeBusy(null);
    }
  };

  const removeTrae = async (account: TraeCloudAccount) => {
    if (!inTauri() || traeBusy !== null) return;
    const hint = account.active
      ? `将移除当前账号「${account.nickname}」在本机保存的凭据。如果还有其他账号，会自动切换到下一个。`
      : `将移除账号「${account.nickname}」在本机保存的凭据。`;
    if (!await confirmAction({ title: "删除 Trae 账号", text: hint, action: "删除账号", danger: true })) {
      return;
    }
    setTraeBusy(`remove:${account.uid}`);
    try {
      const next = await traeCloudRemove(account.uid);
      if (alive.current) setTraeData(next);
      void loadTraeUsages();
      // Removing an account releases its virtual device binding; refresh the
      // pool so the device shows up as a free spare right away.
      void loadPool();
      void onTraeChanged();
    } catch (cause) {
      if (alive.current) reportTrae(reason(cause));
    } finally {
      if (alive.current) setTraeBusy(null);
    }
  };

  const startTraeRename = (account: TraeCloudAccount) => {
    setTraeEditingUid(account.uid);
    setTraeDraftName(account.nickname);
  };

  const cancelTraeRename = () => {
    if (traeBusy !== null) return;
    setTraeEditingUid(null);
    setTraeDraftName("");
  };

  const saveTraeRename = async (account: TraeCloudAccount) => {
    if (!inTauri() || traeBusy !== null) return;
    setTraeBusy(`rename:${account.uid}`);
    try {
      const next = await traeCloudRename(account.uid, traeDraftName);
      if (alive.current) {
        setTraeData(next);
        setTraeEditingUid(null);
        setTraeDraftName("");
      }
    } catch (cause) {
      if (alive.current) reportTrae(reason(cause));
    } finally {
      if (alive.current) setTraeBusy(null);
    }
  };

  const toggleAutoRenew = async () => {
    if (!inTauri() || busy !== null || !data) return;
    setBusy("renew");
    try {
      const next = await workbuddyCloudSetAutoRenew(!data.autoRenew);
      if (alive.current) setData(next);
    } catch (cause) {
      if (alive.current) reportWorkBuddy(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const renewAll = async () => {
    if (!inTauri() || busy !== null || !data?.accounts.length) return;
    setBusy("renew-all");
    try {
      const report = await workbuddyCloudRenew();
      if (!alive.current) return;
      setRenews(Object.fromEntries(report.results.map((item) => [item.uid, item])));
      await load();
      void loadUsages(true);
      await onWorkbuddyChanged();
    } catch (cause) {
      if (alive.current) reportWorkBuddy(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  return (
    <div className="page-content">
      <header className="page-heading">
        <h1>云端账号</h1>
        <button
          type="button"
          className="button"
          disabled={refreshing || loading || traeLoading || usageLoading || traeUsageLoading || busy !== null || traeBusy !== null || !inTauri()}
          onClick={() => void refreshAll()}
        >
          {refreshing || loading || traeLoading || usageLoading || traeUsageLoading ? "刷新中…" : "刷新"}
        </button>
      </header>

      <ProviderTabs
        label="云端账号供应商"
        panelId="cloud-panel"
        value={providerTab}
        options={[
          { id: "workbuddy", label: "WorkBuddy" },
          { id: "trae", label: "Trae" },
        ]}
        onChange={setProviderTab}
      />

      <section id="cloud-panel" className="section" role="tabpanel" aria-labelledby="cloud-panel-active">
        {providerTab === "workbuddy" ? <Fragment key="workbuddy">
        <div className="section-heading">
          <h2 id="cloud-workbuddy-title" className="cloud-name">
            <ProviderMark id="workbuddy" size={20} />
            WorkBuddy
            {data && <span className="muted">{data.accounts.length} 个账号</span>}
          </h2>
          <div className="section-actions">
            <button
              type="button"
              className="button"
              title="立即为账号池中的所有账号续期 token"
              disabled={!inTauri() || loading || busy !== null || !data?.accounts.length}
              onClick={() => void renewAll()}
            >
              {busy === "renew-all" ? "续期中…" : "手动续期"}
            </button>
            <button
              type="button"
              className="button cloud-renew"
              aria-pressed={data?.autoRenew ?? false}
              title="云端账号 token 剩余 10 天时自动续期"
              disabled={!inTauri() || loading || busy !== null || !data}
              onClick={() => void toggleAutoRenew()}
            >
              {busy === "renew" ? "保存中…" : `自动续期：${data?.autoRenew ? "开" : "关"}`}
            </button>
            <button
              type="button"
              className="button button-primary"
              disabled={!inTauri() || busy !== null}
              onClick={() => void addAccount()}
            >
              {busy === "login" ? "等待登录…" : "添加账号"}
            </button>
          </div>
        </div>

        {wbPool.controls}

        {pendingWorkbuddyUid && (() => {
          const pending = data?.accounts.find((account) => account.uid === pendingWorkbuddyUid);
          if (!pending) return null;
          return (
            <div className="cloud-pending-notice" role="status" data-provider="workbuddy">
              <span>
                新登录的 <strong>{pending.nickname || maskUid(pending.uid)}</strong> 已加入账号池，但<b>尚未切换为当前账号</b>：
                当前请求仍由「{data?.accounts.find((account) => account.active)?.nickname ?? "原账号"}」处理。
              </span>
              <button
                type="button"
                className="button button-primary"
                disabled={busy !== null}
                onClick={() => void switchAccount(pending)}
              >
                {busy === "switch:" + pending.uid ? "切换中…" : "切换为当前"}
              </button>
            </div>
          );
        })()}

        {loading && !data ? (
          <p className="empty">正在读取…</p>
        ) : !inTauri() ? (
          <p className="empty">请在桌面应用中使用。</p>
        ) : !data?.accounts.length ? (
          <p className="empty">暂无账号</p>
        ) : (
          <div className="cloud-account-list">
            {sortedWorkbuddyAccounts.map((account) => {
              const avatar = avatarLabel(account);
              return (
              <div
                key={account.uid}
                className="cloud-account-row"
                data-active={account.active}
                data-provider="workbuddy"
              >
                <div className="cloud-account-avatar" data-wide={avatar.length > 1} aria-hidden="true">
                  {avatar}
                </div>
                <div className="cloud-account-body">
                  <div className="cloud-account-title">
                    {editingUid === account.uid ? (
                      <form
                        className="cloud-rename"
                        onSubmit={(event) => {
                          event.preventDefault();
                          void saveRename(account);
                        }}
                      >
                        <input
                          autoFocus
                          value={draftName}
                          maxLength={32}
                          placeholder="仅本机显示"
                          aria-label="本机显示名称"
                          disabled={busy !== null}
                          onChange={(event) => setDraftName(event.target.value)}
                          onKeyDown={(event) => {
                            if (event.key === "Escape") cancelRename();
                          }}
                        />
                        <button
                          type="submit"
                          className="button button-primary"
                          disabled={busy !== null}
                        >
                          {busy === `rename:${account.uid}` ? "保存中…" : "保存"}
                        </button>
                        <button
                          type="button"
                          className="button button-quiet"
                          disabled={busy !== null}
                          onClick={cancelRename}
                        >
                          取消
                        </button>
                      </form>
                    ) : (
                      <>
                        <strong>{account.nickname || "WorkBuddy"}</strong>
                        {wbPool.badge(account.uid)}
                        {account.active && <span className="cloud-badge">当前使用</span>}
                        {!account.active && pendingWorkbuddyUid === account.uid && (
                          <span className="cloud-badge cloud-badge-pending">新登录 · 未切换</span>
                        )}
                        <button
                          type="button"
                          className="button button-quiet cloud-rename-button"
                          disabled={busy !== null}
                          title="设置仅 A3 本地显示的名称"
                          onClick={() => startRename(account)}
                        >
                          改名
                        </button>
                      </>
                    )}
                  </div>
                  <div className="cloud-account-meta">
                    <span title={account.uid}>UID {maskUid(account.uid)}</span>
                    <span>访问凭据{formatExpiry(account.expiresAt)}</span>
                    <span className={account.renewalRevoked ? "cloud-account-error" : undefined}>
                      {account.renewalRevoked ? "续期授权已失效" : account.refreshable
                        ? data.autoRenew ? "提前 10 天自动续期" : "自动续期已关闭"
                        : "自动续期不可用"}
                    </span>
                    {!account.renewalRevoked && renews[account.uid] && (
                      <span className={renews[account.uid].error ? "cloud-checkin is-bad" : "cloud-checkin"}>
                        {renews[account.uid].error ?? `已续期 · ${formatExpiry(renews[account.uid].expiresAt)}`}
                      </span>
                    )}
                  </div>
                  <div className="cloud-account-quota">
                    <span className="cloud-quota-label">剩余额度</span>
                    <QuotaBar usage={usages[account.uid]} loading={usageLoading} />
                  </div>
                  {account.renewalRevoked && (
                    <p className="cloud-account-error" role="alert">请用原账号重新授权。仅续期失效不会清理账号。</p>
                  )}
                  {!account.renewalRevoked && account.lastError && (
                    <p className="cloud-account-error" role="alert">{account.lastError}</p>
                  )}
                  <LimitBadges limits={account.limits} />
                </div>
                <div className="cloud-account-actions">
                  {account.renewalRevoked && account.uid !== "local" && (
                    <button type="button" className="button" disabled={busy !== null}
                      onClick={() => void addAccount(account)}>
                      {busy === "reauth:" + account.uid ? "等待授权…" : "重新授权"}
                    </button>
                  )}
                  {!account.active && (
                    <button
                      type="button"
                      className="button button-primary"
                      disabled={busy !== null}
                      onClick={() => void switchAccount(account)}
                    >
                      {busy === `switch:${account.uid}` ? "切换中…" : "切换为当前"}
                    </button>
                  )}
                  <button
                    type="button"
                    className="button button-quiet"
                    disabled={busy !== null}
                    title={account.active ? "当前正在使用的账号也可以移除；若还有其它账号会自动切换" : undefined}
                    onClick={() => void removeAccount(account)}
                  >
                    {busy === `remove:${account.uid}` ? "删除中…" : "删除"}
                  </button>
                </div>
              </div>
              );
            })}
          </div>
        )}
        </Fragment> : <Fragment key="trae">
        <div className="section-heading">
          <h2 id="cloud-trae-title" className="cloud-name">
            <ProviderMark id="trae" size={20} />
            Trae
            {traeData && <span className="muted">{traeData.accounts.length} 个账号</span>}
          </h2>
          <div className="section-actions">
            <button
              type="button"
              className="button"
              title="立即为账号池中的账号手动续签登录令牌（正在运行 Trae 托管登录的账号需先退出 Trae）"
              disabled={!inTauri() || traeLoading || traeBusy !== null || busy !== null || !traeData?.accounts.length}
              onClick={() => void renewTraeAll()}
            >
              {traeBusy === "renew-all" ? "续签中…" : "手动续签"}
            </button>
            <button
              type="button"
              className="button button-primary"
              title="选择登录方式后添加 Trae 账号：虚拟设备登录（浏览器 OAuth，登记一台空闲虚拟设备）或 Trae 客户端登录（本机真实设备）"
              disabled={!inTauri() || traeLoading || traeBusy !== null || busy !== null}
              onClick={() => {
                void loadPool();
                setLoginMethod(true);
              }}
            >
              {traeBusy === "add-prepare"
                ? "准备中…"
                : traeBusy === "add-wait"
                  ? "等待登录…"
                  : "添加账号"}
            </button>
            <button
              type="button"
              className="button"
              title="读取本机 Trae CN 客户端的当前登录，加入账号池并切换为当前"
              disabled={!inTauri() || traeLoading || traeBusy !== null || busy !== null}
              onClick={() => void importTrae()}
            >
              {traeBusy === "import" ? "读取中…" : "导入当前登录"}
            </button>
          </div>
        </div>

        {traePool.controls}
        {traeBusy === "add-wait" && traeAddBackup && (
          <p className="cloud-add-hint" role="status">
            <span>请在已打开的 Trae CN 中登录要添加的账号，登录成功后会自动加入账号池，当前使用账号不会改变。</span>
            <button type="button" className="button button-quiet" onClick={() => void cancelTraeAdd()}>
              停止等待
            </button>
            <span className="cloud-account-meta">登录文件备份：{traeAddBackup}</span>
          </p>
        )}

        {traeLoading && !traeData ? (
          <p className="empty">正在读取…</p>
        ) : !inTauri() ? (
          <p className="empty">请在桌面应用中使用。</p>
        ) : !traeData?.accounts.length ? (
          <p className="empty">暂无账号</p>
        ) : (
          <div className="cloud-account-list">
            {sortedTraeAccounts.map((account) => {
              const avatar = avatarLabel(account);
              const device = pool?.devices.find(
                (d) => d.state !== "archived" && d.boundUid === account.uid,
              );
              const deviceUsable = device?.state === "active";
              return (
                <div
                  key={account.uid}
                  className="cloud-account-row"
                  data-active={account.active}
                  data-provider="trae"
                >
                  <div className="cloud-account-avatar" data-wide={avatar.length > 1} aria-hidden="true">
                    {avatar}
                  </div>
                  <div className="cloud-account-body">
                    <div className="cloud-account-title">
                      {traeEditingUid === account.uid ? (
                        <form
                          className="cloud-rename"
                          onSubmit={(event) => {
                            event.preventDefault();
                            void saveTraeRename(account);
                          }}
                        >
                          <input
                            autoFocus
                            value={traeDraftName}
                            maxLength={32}
                            placeholder="仅本机显示"
                            aria-label="本机显示名称"
                            disabled={traeBusy !== null}
                            onChange={(event) => setTraeDraftName(event.target.value)}
                            onKeyDown={(event) => {
                              if (event.key === "Escape") cancelTraeRename();
                            }}
                          />
                          <button
                            type="submit"
                            className="button button-primary"
                            disabled={traeBusy !== null}
                          >
                            {traeBusy === `rename:${account.uid}` ? "保存中…" : "保存"}
                          </button>
                          <button
                            type="button"
                            className="button button-quiet"
                            disabled={traeBusy !== null}
                            onClick={cancelTraeRename}
                          >
                            取消
                          </button>
                        </form>
                      ) : (
                        <>
                          <strong>{account.nickname || "Trae"}</strong>
                          {traePool.badge(account.uid)}
                          {account.active && <span className="cloud-badge">当前使用</span>}
                          <button
                            type="button"
                            className="button button-quiet cloud-rename-button"
                            disabled={traeBusy !== null}
                            title="设置仅 A3 本地显示的名称"
                            onClick={() => startTraeRename(account)}
                          >
                            改名
                          </button>
                        </>
                      )}
                    </div>
                    <div className="cloud-account-meta">
                      <span title={account.uid}>UID {maskUid(account.uid)}</span>
                      <span>{formatExpiry(account.expiresAt)}</span>
                      <span>{account.refreshable ? "临近过期自动续期" : "自动续期不可用"}</span>
                      {traeRenews[account.uid] && (
                        <span className={traeRenews[account.uid].error ? "cloud-checkin is-bad" : "cloud-checkin"}>
                          {traeRenews[account.uid].error ?? `已续签 · ${formatExpiry(traeRenews[account.uid].expiresAt)}`}
                        </span>
                      )}
                    </div>
                    <div className="cloud-account-device">
                      {device ? (
                        <>
                          <span className="cloud-device-pill" title={`设备标识 ${device.deviceId}`}>
                            <PlatformGlyph platform={device.profile.deviceType} size={13} />
                            <span className="cloud-device-pill-name">{device.name}</span>
                            <span className="cloud-device-pill-os">{platformLabel(device.profile.deviceType)}</span>
                          </span>
                          {!deviceUsable && <span className="cloud-device-warn">已停用 · 暂不可签到</span>}
                          <button
                            type="button"
                            className="button button-quiet cloud-device-info"
                            title="查询这台虚拟设备的信息"
                            aria-label={`查看 ${device.name} 的设备信息`}
                            onClick={() => setInfoId(device.id)}
                          >
                            设备信息
                          </button>
                        </>
                      ) : (
                        <>
                          <span className="cloud-device-warn">未分配虚拟设备 · 无法签到</span>
                          <button
                            type="button"
                            className="button button-quiet cloud-device-assign"
                            disabled={traeBusy !== null || busy !== null || !inTauri()}
                            onClick={() => setAssignFor(account)}
                          >
                            分配虚拟设备
                          </button>
                        </>
                      )}
                    </div>
                    <div className="cloud-account-quota">
                      <span className="cloud-quota-label">剩余额度</span>
                      <QuotaBar usage={traeUsages[account.uid]} loading={traeUsageLoading} />
                    </div>
                    {account.lastError && (
                      <p className="cloud-account-error" role="alert">{account.lastError}</p>
                    )}
                    <LimitBadges limits={account.limits} />
                  </div>
                  <div className="cloud-account-actions">
                    {!account.active && (
                      <button
                        type="button"
                        className="button button-primary"
                        disabled={traeBusy !== null || busy !== null}
                        onClick={() => void switchTrae(account)}
                      >
                        {traeBusy === `switch:${account.uid}` ? "切换中…" : "切换为当前"}
                      </button>
                    )}
                    <button
                      type="button"
                      className="button button-quiet"
                      disabled={traeBusy !== null || busy !== null}
                      title={account.active ? "当前正在使用的账号也可以移除；若还有其它账号会自动切换" : undefined}
                      onClick={() => void removeTrae(account)}
                    >
                      {traeBusy === `remove:${account.uid}` ? "删除中…" : "删除"}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
        </Fragment>}
      </section>

      {assignFor && (
        <NewDeviceDialog
          uid={assignFor.uid}
          nickname={assignFor.nickname}
          devices={pool?.devices}
          onClose={() => setAssignFor(null)}
          onDone={(next) => {
            setPool(next);
            setAssignFor(null);
          }}
        />
      )}
      {loginMethod && (
        <TraeLoginMethodDialog
          onClose={() => setLoginMethod(false)}
          onVirtualDevice={() => {
            setLoginMethod(false);
            void loadPool();
            setOauthLogin(true);
          }}
          onTraeClient={() => {
            setLoginMethod(false);
            void addTraeAccount();
          }}
        />
      )}
      {oauthLogin && (
        <TraeVdevLoginDialog
          devices={pool?.devices ?? []}
          onClose={() => setOauthLogin(false)}
          onDone={(next, deviceName, existed, name) => {
            setOauthLogin(false);
            if (alive.current) setTraeData(next);
            void loadTraeUsages(true);
            void loadPool();
            void onTraeChanged();
            notify("success", "Trae 登录成功",
              existed
                ? `已用设备「${deviceName}」重新登录已有账号，登录态与设备绑定已更新。`
                : `已用设备「${deviceName}」登录并加入账号池：${name}`,
            );
          }}
        />
      )}
      {infoId && (
        <DeviceInfoDialog
          deviceId={infoId}
          initial={pool?.devices.find((d) => d.id === infoId) ?? null}
          onClose={() => setInfoId(null)}
          onUpdated={(next) => alive.current && setPool(next)}
        />
      )}
    </div>
  );
}
