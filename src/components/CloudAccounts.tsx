import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import {
  inTauri,
  poolCheck,
  type PoolHealth,
  type ProviderConfig,
  traeCloudAccounts,
  traeCloudCancelAdd,
  traeCloudCheckin,
  traeCloudImport,
  traeCloudPollAdd,
  traeCloudPrepareAdd,
  traeCloudRemove,
  traeCloudRename,
  traeCloudSwitch,
  workbuddyCloudAccounts,
  workbuddyCloudCheckin,
  workbuddyCloudLogin,
  workbuddyCloudRemove,
  workbuddyCloudRename,
  workbuddyCloudRenew,
  workbuddyCloudSetAutoCheckin,
  workbuddyCloudSetAutoRenew,
  workbuddyCloudSwitch,
  type TraeCloudAccount,
  type TraeCloudAccounts,
  type WorkBuddyCheckin,
  type WorkBuddyCloudAccount,
  type WorkBuddyCloudAccounts,
  type WorkBuddyCloudCheckinResult,
  type WorkBuddyCloudRenewResult,
} from "../bindings";
import {
  getCloudUsage,
  refreshCloudUsage,
  subscribeCloudUsage,
  type CloudQuotaUsage,
} from "../cloudUsageCache";
import { ProviderMark } from "./icons";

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

function money(value: number) {
  return value.toLocaleString("zh-CN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

function checkinText(outcome: WorkBuddyCheckin | null) {
  if (!outcome) return "";
  if (outcome.already) {
    return outcome.credit > 0 ? `今日已签到 +${outcome.credit}` : "今日已签到";
  }
  const reward = outcome.credit > 0 ? ` +${outcome.credit}` : "";
  const streak = outcome.streakDays > 0 ? ` · 连续 ${outcome.streakDays} 天` : "";
  return `今日签到${reward}${streak}`;
}

function QuotaBar({ usage, loading }: { usage?: CloudQuotaUsage; loading: boolean }) {
  const balance = usage?.balance;
  const quota = usage?.quota;
  if (balance == null || !Number.isFinite(balance)) {
    return <span className="cloud-quota-empty">{loading ? "读取额度…" : "额度 —"}</span>;
  }
  const known = quota != null && Number.isFinite(quota) && quota > 0 && balance <= quota;
  const percent = known ? Math.max(0, (balance / quota!) * 100) : null;
  return (
    <div className="credit-balance cloud-quota">
      <span className="credit-amount">
        <strong>{money(balance)}</strong>
        <span className="muted">{known ? " / " + money(quota!) : " 积分"}</span>
      </span>
      {percent !== null && (
        <div className="credit-meter" data-low={percent <= 15}>
          <div
            className="credit-track"
            role="progressbar"
            aria-label="剩余额度"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={Number(percent.toFixed(2))}
            aria-valuetext={money(balance) + " / " + money(quota!) + " 积分"}
          >
            <div className="credit-fill" style={{ width: percent + "%" }} />
          </div>
          <span className="credit-ratio">{Number(percent.toFixed(1))}%</span>
        </div>
      )}
    </div>
  );
}

const healthLabels: Record<PoolHealth, string> = {
  ready: "当前可用", empty: "额度耗尽", invalid: "登录失效", unauthorized: "授权待确认",
  limited: "限流中", network: "网络异常", unknown: "暂无法确认", removed: "已清理",
};

function usePool(
  id: "trae" | "workbuddy",
  accounts: { uid: string; nickname: string; active: boolean }[],
  props: Pick<Props, "providers" | "onToggleSwitch">,
  busy: string | null, setBusy: (v: string | null) => void,
  setError: (v: string | null) => void, reload: () => Promise<void>, disabled: boolean,
) {
  const [states, setStates] = useState<Record<string, PoolHealth>>({});
  const [notice, setNotice] = useState("");
  const switches = useAccountSwitches()[id];
  const last = useRef(switches);
  const enabled = props.providers.find(p => p.id === id)?.autoSwitch ?? false;
  const invalid = accounts.filter(a => !a.active && states[a.uid] === "invalid");
  const activeInvalid = accounts.some(a => a.active && states[a.uid] === "invalid");
  const reset = () => { setStates({}); setNotice(""); };
  useEffect(() => {
    if (last.current === switches) return;
    last.current = switches;
    reset();
    setNotice("已自动切换账号");
    void reload();
  }, [switches]);
  useEffect(() => {
    if (busy && !busy.startsWith("pool-") && busy !== "rename") reset();
  }, [busy]);

  const run = async (action: "check" | "clean" | "switch") => {
    const clean = action === "clean";
    if (clean) {
      const names = invalid.map(a => a.nickname + " · " + maskUid(a.uid)).join("\n");
      if (!invalid.length || !window.confirm(`清理以下 ${invalid.length} 个失效账号？\n${names}\n\n将复检后删除本机保存的凭据。当前账号和已恢复的账号会保留。`)) return;
    }
    setBusy("pool-" + action);
    setError(null);
    setNotice("");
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
      setNotice(clean ? `已清理 ${removed} 个，保留 ${invalid.length - removed} 个`
        : `正常 ${ready} / ${accounts.length}`);
      await reload();
      if (result.errors.length) setError(result.errors.join("；"));
    } catch (e) {
      setError(reason(e));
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
        <button className="button" disabled={locked || !accounts.length} onClick={() => void run("check")}>
          {busy === "pool-check" ? "检测中…" : "一键检测"}
        </button>
        <button className="button" disabled={locked || !invalid.length} onClick={() => void run("clean")}
          title="只清理已确认登录失效的非当前账号">
          {busy === "pool-clean" ? "复检中…" : `清理失效账号${invalid.length ? " (" + invalid.length + ")" : ""}`}
        </button>
        <span className="cloud-account-meta" role="status">
          {notice}{activeInvalid && " · 当前账号失效，切换后可清理"}
        </span>
        <button className="button cloud-renew" aria-pressed={enabled} aria-label={(id === "trae" ? "Trae" : "WorkBuddy") + " 自动切号"}
          disabled={locked} onClick={() => void run("switch")}
          title="当前账号登录失效或额度为零时，自动切换到本供应商内有余额的可用账号">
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
  const [checkins, setCheckins] = useState<Record<string, WorkBuddyCloudCheckinResult>>({});
  const [renews, setRenews] = useState<Record<string, WorkBuddyCloudRenewResult>>({});
  const [traeCheckins, setTraeCheckins] = useState<Record<string, { ok: boolean; message: string }>>({});
  const [loading, setLoading] = useState(true);
  const [usageLoading, setUsageLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [editingUid, setEditingUid] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const [traeData, setTraeData] = useState<TraeCloudAccounts | null>(null);
  const [traeLoading, setTraeLoading] = useState(true);
  const [traeUsageLoading, setTraeUsageLoading] = useState(true);
  const [traeBusy, setTraeBusy] = useState<string | null>(null);
  const [traeError, setTraeError] = useState<string | null>(null);
  const [traeEditingUid, setTraeEditingUid] = useState<string | null>(null);
  const [traeDraftName, setTraeDraftName] = useState("");
  const [traeAddBackup, setTraeAddBackup] = useState<string | null>(null);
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
        setError(null);
        setEditingUid((uid) => (uid && next.accounts.some((account) => account.uid === uid) ? uid : null));
      }
    } catch (cause) {
      if (alive.current) setError(reason(cause));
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
        setTraeError(null);
        setTraeEditingUid((uid) => (uid && next.accounts.some((account) => account.uid === uid) ? uid : null));
      }
    } catch (cause) {
      if (alive.current) setTraeError(reason(cause));
    } finally {
      if (alive.current) setTraeLoading(false);
    }
  }, []);

  useEffect(() => {
    alive.current = true;
    void load();
    void loadTrae();
    void loadUsages();
    void loadTraeUsages();
    return () => {
      alive.current = false;
      if (inTauri()) void traeCloudCancelAdd().catch(() => undefined);
    };
  }, [load, loadTrae, loadUsages, loadTraeUsages]);

  // Read only the local vault while this page is open; no upstream calls.
  useEffect(() => {
    if (!inTauri() || busy || refreshing || loading) return;
    let live = true;
    const read = () => {
      if (document.hidden) return;
      void workbuddyCloudAccounts().then(next => {
        if (live) setData(next);
      }).catch(e => { if (live) setError(reason(e)); });
    };
    const timer = window.setInterval(read, 60000);
    document.addEventListener("visibilitychange", read);
    return () => {
      live = false;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", read);
    };
  }, [busy, refreshing, loading]);

  const wbPool = usePool("workbuddy", data?.accounts ?? [], poolProps, busy, setBusy, setError,
    async () => { await load(); await loadUsages(true); }, refreshing || loading || usageLoading);
  const traePool = usePool("trae", traeData?.accounts ?? [], poolProps, traeBusy, setTraeBusy, setTraeError,
    async () => { await loadTrae(); await loadTraeUsages(true); }, refreshing || traeLoading || traeUsageLoading);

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
    setError(null);
    try {
      const next = await workbuddyCloudLogin(account?.uid);
      if (!alive.current) return;
      setData(next);
      setRenews({});
      void loadUsages(true);
      const updated = next.accounts.find(a => a.uid === (account?.uid ?? next.activeUid));
      if (account && !updated?.refreshable) setError("未获得新的续期授权，请重新登录原账号。");
      if (updated?.active) await onWorkbuddyChanged();
    } catch (cause) {
      if (alive.current) setError(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const switchAccount = async (account: WorkBuddyCloudAccount) => {
    if (!inTauri() || busy !== null) return;
    setBusy(`switch:${account.uid}`);
    setError(null);
    try {
      const next = await workbuddyCloudSwitch(account.uid);
      if (alive.current) setData(next);
      void loadUsages();
      await onWorkbuddyChanged();
    } catch (cause) {
      if (alive.current) setError(reason(cause));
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
    if (!inTauri() || busy !== null || account.active) return;
    if (!window.confirm(`确定删除账号「${account.nickname}」吗？将移除本机保存的该账号凭据。`)) {
      return;
    }
    setBusy(`remove:${account.uid}`);
    setError(null);
    try {
      const next = await workbuddyCloudRemove(account.uid);
      if (alive.current) setData(next);
      void loadUsages();
    } catch (cause) {
      if (alive.current) setError(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const checkinAll = async () => {
    if (!inTauri() || busy !== null || !data?.accounts.length) return;
    setBusy("checkin");
    setError(null);
    try {
      const report = await workbuddyCloudCheckin();
      if (!alive.current) return;
      setCheckins(Object.fromEntries(report.results.map((item) => [item.uid, item])));
      void loadUsages();
      await onWorkbuddyChanged();
    } catch (cause) {
      if (alive.current) setError(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const startRename = (account: WorkBuddyCloudAccount) => {
    setEditingUid(account.uid);
    setDraftName(account.nickname);
    setError(null);
  };

  const cancelRename = () => {
    if (busy !== null) return;
    setEditingUid(null);
    setDraftName("");
  };

  const saveRename = async (account: WorkBuddyCloudAccount) => {
    if (!inTauri() || busy !== null) return;
    setBusy(`rename:${account.uid}`);
    setError(null);
    try {
      const next = await workbuddyCloudRename(account.uid, draftName);
      if (alive.current) {
        setData(next);
        setEditingUid(null);
        setDraftName("");
      }
    } catch (cause) {
      if (alive.current) setError(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const importTrae = async () => {
    if (!inTauri() || traeBusy !== null) return;
    setTraeBusy("import");
    setTraeError(null);
    try {
      const next = await traeCloudImport();
      if (alive.current) setTraeData(next);
      void loadTraeUsages(true);
      await onTraeChanged();
    } catch (cause) {
      if (alive.current) setTraeError(reason(cause));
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

  const addTraeAccount = async () => {
    if (!inTauri() || traeBusy !== null || busy !== null) return;
    if (
      !window.confirm(
        "添加账号前需要先完全退出 Trae CN 客户端（包括托盘和后台进程）。\n\n" +
          "A3Switch 会备份 Trae 登录文件，清除本机 Trae 的登录状态并打开 Trae CN。" +
          "请在打开的 Trae CN 中登录要添加的账号，登录成功后会自动加入账号池。\n\n" +
          "已保存的账号不会失效，当前使用的 Trae 账号也不会改变。是否继续？"
      )
    ) {
      return;
    }
    const run = ++traeAddRun.current;
    setTraeBusy("add-prepare");
    setTraeError(null);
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
          if (poll.activeChanged) await onTraeChanged();
          return;
        }
      }
    } catch (cause) {
      if (alive.current && traeAddRun.current === run) {
        setTraeError(reason(cause));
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

  const switchTrae = async (account: TraeCloudAccount) => {
    if (!inTauri() || traeBusy !== null) return;
    setTraeBusy(`switch:${account.uid}`);
    setTraeError(null);
    try {
      const next = await traeCloudSwitch(account.uid);
      if (alive.current) setTraeData(next);
      void loadTraeUsages();
      await onTraeChanged();
    } catch (cause) {
      if (alive.current) setTraeError(reason(cause));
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

  const checkinTrae = async (account: TraeCloudAccount) => {
    if (!inTauri() || traeBusy !== null || !account.active) return;
    setTraeBusy(`checkin:${account.uid}`);
    setTraeError(null);
    setTraeCheckins((previous) => {
      const next = { ...previous };
      delete next[account.uid];
      return next;
    });
    try {
      await traeCloudCheckin(account.uid);
      if (alive.current) {
        setTraeCheckins((previous) => ({
          ...previous,
          [account.uid]: { ok: true, message: "今日签到成功" },
        }));
      }
      void loadTraeUsages(true);
      await onTraeChanged();
    } catch (cause) {
      if (alive.current) {
        setTraeCheckins((previous) => ({
          ...previous,
          [account.uid]: { ok: false, message: reason(cause) },
        }));
      }
    } finally {
      if (alive.current) {
        setTraeData(await traeCloudAccounts().catch(() => traeData));
        setTraeBusy(null);
      }
    }
  };

  const removeTrae = async (account: TraeCloudAccount) => {
    if (!inTauri() || traeBusy !== null || account.active) return;
    if (!window.confirm(`确定删除账号「${account.nickname}」吗？将移除本机保存的该账号凭据。`)) {
      return;
    }
    setTraeBusy(`remove:${account.uid}`);
    setTraeError(null);
    try {
      const next = await traeCloudRemove(account.uid);
      if (alive.current) setTraeData(next);
      void loadTraeUsages();
    } catch (cause) {
      if (alive.current) setTraeError(reason(cause));
    } finally {
      if (alive.current) setTraeBusy(null);
    }
  };

  const startTraeRename = (account: TraeCloudAccount) => {
    setTraeEditingUid(account.uid);
    setTraeDraftName(account.nickname);
    setTraeError(null);
  };

  const cancelTraeRename = () => {
    if (traeBusy !== null) return;
    setTraeEditingUid(null);
    setTraeDraftName("");
  };

  const saveTraeRename = async (account: TraeCloudAccount) => {
    if (!inTauri() || traeBusy !== null) return;
    setTraeBusy(`rename:${account.uid}`);
    setTraeError(null);
    try {
      const next = await traeCloudRename(account.uid, traeDraftName);
      if (alive.current) {
        setTraeData(next);
        setTraeEditingUid(null);
        setTraeDraftName("");
      }
    } catch (cause) {
      if (alive.current) setTraeError(reason(cause));
    } finally {
      if (alive.current) setTraeBusy(null);
    }
  };

  const toggleAutoRenew = async () => {
    if (!inTauri() || busy !== null || !data) return;
    setBusy("renew");
    setError(null);
    try {
      const next = await workbuddyCloudSetAutoRenew(!data.autoRenew);
      if (alive.current) setData(next);
    } catch (cause) {
      if (alive.current) setError(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const toggleAutoCheckin = async () => {
    if (!inTauri() || busy !== null || !data) return;
    setBusy("auto-checkin");
    setError(null);
    try {
      const next = await workbuddyCloudSetAutoCheckin(!data.autoCheckin);
      if (alive.current) setData(next);
    } catch (cause) {
      if (alive.current) setError(reason(cause));
    } finally {
      if (alive.current) setBusy(null);
    }
  };

  const renewAll = async () => {
    if (!inTauri() || busy !== null || !data?.accounts.length) return;
    setBusy("renew-all");
    setError(null);
    try {
      const report = await workbuddyCloudRenew();
      if (!alive.current) return;
      setRenews(Object.fromEntries(report.results.map((item) => [item.uid, item])));
      await load();
      void loadUsages(true);
      await onWorkbuddyChanged();
    } catch (cause) {
      if (alive.current) setError(reason(cause));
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

      <section className="section" aria-labelledby="cloud-workbuddy-title">
        <div className="section-heading">
          <h2 id="cloud-workbuddy-title" className="cloud-name">
            <ProviderMark id="workbuddy" size={20} />
            WorkBuddy
          </h2>
          <div className="section-actions">
            <button
              type="button"
              className="button"
              title="为账号池中的所有账号领取今日积分"
              disabled={!inTauri() || busy !== null || !data?.accounts.length}
              onClick={() => void checkinAll()}
            >
              {busy === "checkin" ? "签到中…" : "一键签到"}
            </button>
            <button
              type="button"
              className="button cloud-renew"
              aria-pressed={data?.autoCheckin ?? false}
              title="每天首次检查时自动为账号池中的所有账号签到"
              disabled={!inTauri() || loading || busy !== null || !data}
              onClick={() => void toggleAutoCheckin()}
            >
              {busy === "auto-checkin" ? "保存中…" : `自动一键签到：${data?.autoCheckin ? "开" : "关"}`}
            </button>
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
        {error && <p className="cloud-error" role="alert">{error}</p>}

        {loading && !data ? (
          <p className="empty">正在读取…</p>
        ) : !inTauri() ? (
          <p className="empty">请在桌面应用中使用。</p>
        ) : !data?.accounts.length ? (
          <p className="empty">暂无账号</p>
        ) : (
          <div className="cloud-account-list">
            {data.accounts.map((account) => {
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
                    {checkins[account.uid] && (
                      <span className={checkins[account.uid].error ? "cloud-checkin is-bad" : "cloud-checkin"}>
                        {checkins[account.uid].error ?? checkinText(checkins[account.uid].outcome)}
                      </span>
                    )}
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
                    disabled={busy !== null || account.active}
                    title={account.active ? "当前使用的账号不能删除，请先切换到其他账号" : undefined}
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
      </section>

      <section className="section" aria-labelledby="cloud-trae-title">
        <div className="section-heading">
          <h2 id="cloud-trae-title" className="cloud-name">
            <ProviderMark id="trae" size={20} />
            Trae
          </h2>
          <div className="section-actions">
            <button
              type="button"
              className="button"
              title="为当前使用（选中）的账号领取今日积分；Trae 只能一台设备签到"
              disabled={!inTauri() || traeLoading || traeBusy !== null || busy !== null || !traeData?.accounts.some((account) => account.active)}
              onClick={() => {
                const active = traeData?.accounts.find((account) => account.active);
                if (active) void checkinTrae(active);
              }}
            >
              {traeBusy?.startsWith("checkin:") ? "签到中…" : "签到"}
            </button>
            <button
              type="button"
              className="button button-primary"
              title="备份并清空 Trae 登录状态后在 Trae 中登录新账号；已保存的账号不会失效，当前使用账号不变"
              disabled={!inTauri() || traeLoading || traeBusy !== null || busy !== null}
              onClick={() => void addTraeAccount()}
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
        {traeError && <p className="cloud-error" role="alert">{traeError}</p>}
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
            {traeData.accounts.map((account) => {
              const avatar = avatarLabel(account);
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
                      {traeCheckins[account.uid] && (
                        <span className={traeCheckins[account.uid].ok ? "cloud-checkin" : "cloud-checkin is-bad"}>
                          {traeCheckins[account.uid].message}
                        </span>
                      )}
                    </div>
                    <div className="cloud-account-quota">
                      <span className="cloud-quota-label">剩余额度</span>
                      <QuotaBar usage={traeUsages[account.uid]} loading={traeUsageLoading} />
                    </div>
                    {account.lastError && (
                      <p className="cloud-account-error" role="alert">{account.lastError}</p>
                    )}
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
                      disabled={traeBusy !== null || busy !== null || account.active}
                      title={account.active ? "当前使用的账号不能删除，请先切换到其他账号" : undefined}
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
      </section>
    </div>
  );
}
