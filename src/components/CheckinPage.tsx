import { useFeedback } from "./Feedback";
import { memo, useCallback, useEffect, useMemo, useState } from "react";
import { CalendarCheck, Check, Clock3, LoaderCircle, Plus } from "lucide-react";
import {
  checkinOverview,
  checkinRun,
  checkinSetAuto,
  inTauri,
  traeCheckinAccounts,
  traeCheckinRun,
  virtualDevicesOverview,
  workbuddyCloudAccounts,
  workbuddyCloudCheckin,
  type CheckinAccountRow,
  type CheckinOverview,
  type CheckinProviderView,
  type DevicesOverview,
  type TraeCheckinAccount,
  type TraeCheckinQueue,
  type WorkBuddyCloudAccount,
} from "../bindings";
import { refreshCloudUsage } from "../cloudUsageCache";
import { requestProviderUsageRefresh } from "../useCredits";
import { ProviderMark } from "./icons";
import { ProviderTabs, useStoredTab } from "./ProviderTabs";
import { NewDeviceDialog } from "./DeviceDialogs";
import { PlatformGlyph, platformLabel } from "./PlatformGlyph";
import "./checkin.css";

const statusLabels: Record<string, string> = {
  claimed: "已领取",
  already: "今日已签到",
  device: "本设备今日已签到",
  partial: "部分成功",
  error: "签到失败",
  unavailable: "暂不可用",
};

function statusLabel(status: string) {
  return statusLabels[status] ?? status;
}

const demoOverview: CheckinOverview = {
  today: new Date().toISOString().slice(0, 10),
  running: false,
  providers: [
    {
      id: "workbuddy",
      name: "WorkBuddy",
      connected: false,
      accountCount: 0,
      connectionNote: "浏览器预览模式",
      auto: false,
      attemptedToday: false,
      last: null,
    },
    {
      id: "trae",
      name: "Trae",
      connected: false,
      accountCount: 0,
      connectionNote: "浏览器预览模式",
      auto: false,
      attemptedToday: false,
      last: null,
    },
    {
      id: "doubao",
      name: "豆包",
      connected: false,
      accountCount: 0,
      connectionNote: "浏览器预览模式",
      auto: false,
      attemptedToday: false,
      last: null,
    },
  ],
};

const demoTraeQueue: TraeCheckinQueue = {
  day: new Date().toISOString().slice(0, 10),
  readyCount: 1,
  unassignedCount: 1,
  accounts: [
    {
      uid: "demo-a",
      nickname: "我的",
      active: true,
      state: "assigned",
      deviceName: "办公电脑",
      devicePlatform: "windows",
      today: {
        day: new Date().toISOString().slice(0, 10),
        uid: "demo-a",
        deviceId: "d1",
        checkedIn: true,
        didCheckedIn: true,
        outcome: "claimed",
        reward: 120,
        credits: 120,
        extraCredits: 30,
        message: "签到成功",
        attemptedAt: new Date().toISOString(),
      },
    },
    {
      uid: "demo-b",
      nickname: "备用号",
      active: false,
      state: "no_device",
      deviceName: null,
      devicePlatform: null,
      today: null,
    },
  ],
};

const demoWorkbuddyAccounts: WorkBuddyCloudAccount[] = [
  {
    uid: "wb-demo-a",
    nickname: "工作号",
    avatarUrl: "",
    addedAt: new Date().toISOString(),
    expiresAt: null,
    refreshable: true,
    renewalRevoked: false,
    active: true,
    lastError: null,
    limits: [],
  },
  {
    uid: "wb-demo-b",
    nickname: "备用号",
    avatarUrl: "",
    addedAt: new Date().toISOString(),
    expiresAt: null,
    refreshable: true,
    renewalRevoked: false,
    active: false,
    lastError: null,
    limits: [],
  },
];

function ProviderMarkBadge({ id }: { id: string }) {
  return <ProviderMark id={id} size={22} />;
}

function AccountRows({ accounts }: { accounts: CheckinAccountRow[] }) {
  if (!accounts.length) return null;
  return (
    <ul className="checkin-accounts">
      {accounts.map((account) => (
        <li key={account.uid} className="checkin-account" data-status={account.status}>
          <span className="checkin-account-name" title={account.uid}>{account.nickname}</span>
          <span className="checkin-account-status">{statusLabel(account.status)}</span>
          <span className="checkin-account-message">{account.message}</span>
        </li>
      ))}
    </ul>
  );
}

/** WorkBuddy accounts: one row per saved account, each with its own check-in button. */
function WorkBuddyAccountList({
  accounts,
  rows,
  busyUid,
  busy,
  onCheckin,
}: {
  accounts: WorkBuddyCloudAccount[];
  rows: CheckinAccountRow[];
  busyUid: string | null;
  busy: boolean;
  onCheckin: (account: WorkBuddyCloudAccount) => void;
}) {
  const byUid = useMemo(() => new Map(rows.map(row => [row.uid, row])), [rows]);
  if (accounts.length === 0) {
    return <p className="checkin-muted">暂无 WorkBuddy 账号。请先在「账号切换」页登录。</p>;
  }
  return (
    <ul className="checkin-trae-accounts">
      {accounts.map((account) => {
        const row = byUid.get(account.uid);
        const working = busyUid === account.uid;
        const done = row?.status === "claimed" || row?.status === "already";
        let status: string;
        let tone: "ok" | "warn" | "muted" | "bad";
        if (row?.status === "claimed") {
          status = `今日已签到${row.reward ? ` +${row.reward}` : ""}`;
          tone = "ok";
        } else if (row?.status === "already") {
          status = "今日已签到";
          tone = "muted";
        } else if (row?.status === "error") {
          status = "签到失败";
          tone = "bad";
        } else {
          status = "今日可签到";
          tone = "muted";
        }
        return (
          <li key={account.uid} className="checkin-trae-account">
            <span className="checkin-trae-avatar" aria-hidden="true">
              {Array.from(account.nickname.trim() || "W")[0]?.toUpperCase()}
            </span>
            <div className="checkin-trae-main">
              <div className="checkin-trae-name">
                <strong>{account.nickname}</strong>
                {account.active && <span className="checkin-trae-tag">当前使用</span>}
              </div>
              {row?.message ? (
                <span className="checkin-trae-device">{row.message}</span>
              ) : (
                <span className="checkin-trae-device is-missing">今天还没有签到记录</span>
              )}
            </div>
            <div className="checkin-trae-side">
              <span className="checkin-trae-status" data-tone={tone}>{status}</span>
              <button
                type="button"
                className="button button-primary checkin-trae-assign"
                disabled={busy || working || done}
                title={done ? "该账号今天已经签到" : "只签到这一个账号"}
                onClick={() => onCheckin(account)}
              >
                {working ? (
                  <LoaderCircle size={13} className="spin" aria-hidden="true" />
                ) : done ? (
                  <Check size={13} aria-hidden="true" />
                ) : (
                  <CalendarCheck size={13} aria-hidden="true" />
                )}
                {working ? "签到中…" : done ? "已签到" : "签到"}
              </button>
            </div>
          </li>
        );
      })}
    </ul>
  );
}

/** Trae accounts: which device each uses, or "needs a device" with an assign button. */
function TraeAccountList({
  queue,
  busy,
  onAssign,
  onCheckin,
  busyUid,
  busyAny,
}: {
  queue: TraeCheckinQueue;
  busy: boolean;
  onAssign: (account: TraeCheckinAccount) => void;
  onCheckin: (account: TraeCheckinAccount) => void;
  busyUid: string | null;
  busyAny: boolean;
}) {
  if (queue.accounts.length === 0) {
    return <p className="checkin-muted">暂无 Trae 账号。请先在「账号切换」页添加。</p>;
  }
  return (
    <ul className="checkin-trae-accounts">
      {queue.accounts.map((account) => {
        const assigned = account.state === "assigned";
        const today = account.today;
        let status: string;
        let tone: "ok" | "warn" | "muted" | "bad";
        if (!assigned) {
          status = account.state === "disabled" ? "不可用 · 设备已停用" : "不可用 · 请先分配虚拟设备";
          tone = "warn";
        } else if (today?.outcome === "claimed") {
          status = `今日已签到${today.reward ? ` +${today.reward}` : ""}`;
          tone = "ok";
        } else if (today?.outcome === "already" || today?.checkedIn === true) {
          status = "本账号今日已签到";
          tone = "muted";
        } else if (today?.outcome === "device" || today?.didCheckedIn === true) {
          status = "本设备今日已被占用";
          tone = "warn";
        } else if (today?.outcome === "error") {
          status = "签到失败";
          tone = "bad";
        } else if (today?.checkedIn === false) {
          status = "今日可签到";
          tone = "ok";
        } else {
          status = "可签到";
          tone = "muted";
        }
        return (
          <li key={account.uid} className="checkin-trae-account" data-ready={assigned || undefined}>
            <span className="checkin-trae-avatar" aria-hidden="true">
              {Array.from(account.nickname.trim() || "T")[0]?.toUpperCase()}
            </span>
            <div className="checkin-trae-main">
              <div className="checkin-trae-name">
                <strong>{account.nickname}</strong>
                {account.active && <span className="checkin-trae-tag">当前使用</span>}
              </div>
              {assigned ? (
                <span className="checkin-trae-device">
                  <PlatformGlyph platform={account.devicePlatform} size={14} />
                  <span>{account.deviceName}</span>
                  <em>{platformLabel(account.devicePlatform)}</em>
                </span>
              ) : (
                <span className="checkin-trae-device is-missing">还没有虚拟设备</span>
              )}
            </div>
            <div className="checkin-trae-side">
              <span className="checkin-trae-status" data-tone={tone}>{status}</span>
              {!assigned && (
                <button
                  type="button"
                  className="button button-primary checkin-trae-assign"
                  disabled={busy}
                  onClick={() => onAssign(account)}
                >
                  <Plus size={13} aria-hidden="true" />
                  分配设备
                </button>
              )}
              {assigned && (() => {
                const working = busyUid === account.uid;
                const done =
                  today?.outcome === "claimed" ||
                  today?.outcome === "already" ||
                  today?.checkedIn === true;
                return (
                  <button
                    type="button"
                    className="button button-primary checkin-trae-assign"
                    disabled={busyAny || working || done}
                    title={done ? "该账号今天已经签到" : "只签到这一个账号"}
                    onClick={() => onCheckin(account)}
                  >
                    {working ? (
                      <LoaderCircle size={13} className="spin" aria-hidden="true" />
                    ) : done ? (
                      <Check size={13} aria-hidden="true" />
                    ) : (
                      <CalendarCheck size={13} aria-hidden="true" />
                    )}
                    {working ? "签到中…" : done ? "已签到" : "签到"}
                  </button>
                );
              })()}
            </div>
          </li>
        );
      })}
    </ul>
  );
}

function ProviderCard({
  provider,
  today,
  busy,
  saving,
  onToggleAuto,
  extra,
}: {
  provider: CheckinProviderView;
  today: string;
  busy: boolean;
  saving: boolean;
  onToggleAuto: (provider: string, enabled: boolean) => void;
  extra?: React.ReactNode;
}) {
  const last = provider.last;
  const isToday = last?.date === today;
  const state = last?.status ?? "";
  const done = isToday && (state === "claimed" || state === "already");
  return (
    <section
      className="section checkin-card"
      data-provider={provider.id}
      aria-labelledby={`checkin-${provider.id}`}
    >
      <div className="section-heading checkin-card-head">
        <div className="checkin-provider">
          <span className="checkin-provider-mark">
            <ProviderMarkBadge id={provider.id} />
          </span>
          <div>
            <h2 id={`checkin-${provider.id}`}>{provider.name}</h2>
            <p className="checkin-connection" data-connected={provider.connected || undefined}>
              {provider.connected ? provider.connectionNote : provider.connectionNote || "未接入"}
            </p>
          </div>
        </div>
        <label className="switch-field checkin-auto">
          <span>自动签到</span>
          <input
            type="checkbox"
            role="switch"
            className="switch"
            checked={provider.auto}
            disabled={busy || saving || !inTauri()}
            onChange={(event) => onToggleAuto(provider.id, event.target.checked)}
          />
        </label>
      </div>

      {provider.id !== "trae" && (
        <>
          <div className="checkin-status-line" data-state={state || "none"}>
            <span className="checkin-status-pill">
              {done ? <Check size={13} aria-hidden="true" /> : last ? <Clock3 size={13} aria-hidden="true" /> : <CalendarCheck size={13} aria-hidden="true" />}
              {last ? statusLabel(last.status) : "尚未签到"}
            </span>
            {last && (
              <span className="checkin-time">
                {isToday ? "今天" : last.date} {new Date(last.updatedAt).toLocaleTimeString("zh-CN", { hour12: false, hour: "2-digit", minute: "2-digit" })}
              </span>
            )}
            {last?.reward != null && last.reward > 0 && (
              <span className="checkin-reward-chip">+{last.reward.toLocaleString("zh-CN")} 积分</span>
            )}
            {last?.streak != null && last.streak > 0 && (
              <span className="checkin-streak-chip">连续 {last.streak} 天</span>
            )}
          </div>
          {last?.message && <p className={`checkin-message${state === "error" ? " is-bad" : ""}`}>{last.message}</p>}
          {last?.accounts && provider.id !== "workbuddy" && <AccountRows accounts={last.accounts} />}
        </>
      )}
      {extra}
      {!provider.connected && provider.id !== "trae" && (
        <p className="checkin-muted">接入账号后即可一键签到或自动签到。</p>
      )}
      {provider.connected && provider.id === "doubao" && (
        <p className="checkin-muted">豆包使用本机已登录的豆包电脑版会话提交签到，每次只提交一次，不自动重复重试。</p>
      )}
      {provider.connected && provider.id === "trae" && (
        <p className="checkin-muted">每个账号使用自己的虚拟设备签到；没有设备的账号会显示为不可用。</p>
      )}
    </section>
  );
}

export const CheckinPage = memo(function CheckinPage() {
  const demo = !inTauri();
  const [providerTab, setProviderTab] = useStoredTab<"workbuddy" | "trae" | "doubao">(
    "a3switch.checkin-provider-tab", "workbuddy", ["workbuddy", "trae", "doubao"]
  );
  const [overview, setOverview] = useState<CheckinOverview | null>(demo ? demoOverview : null);
  const [traeQueue, setTraeQueue] = useState<TraeCheckinQueue | null>(demo ? demoTraeQueue : null);
  const [wbAccounts, setWbAccounts] = useState<WorkBuddyCloudAccount[] | null>(demo ? demoWorkbuddyAccounts : null);
  const [checkingUid, setCheckingUid] = useState<string | null>(null);
  const [loading, setLoading] = useState(!demo);
  const [running, setRunning] = useState(false);
  const [saving, setSaving] = useState<string | null>(null);
  const { notify } = useFeedback();
  const [assigning, setAssigning] = useState<TraeCheckinAccount | null>(null);
  const [pool, setPool] = useState<DevicesOverview | null>(null);

  // While the assign dialog is open, load the real device pool so existing
  // spare devices can be picked instead of always creating a new one.
  useEffect(() => {
    if (!assigning || demo) {
      setPool(null);
      return;
    }
    let live = true;
    void virtualDevicesOverview()
      .then((next) => live && setPool(next))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [assigning, demo]);

  const load = useCallback(async (quiet = false) => {
    if (demo) return;
    if (!quiet) setLoading(true);
    try {
      const [next, queue, wb] = await Promise.all([
        checkinOverview(),
        traeCheckinAccounts(),
        workbuddyCloudAccounts().catch(() => ({ activeUid: null, autoRenew: false, autoCheckin: false, accounts: [] as WorkBuddyCloudAccount[] })),
      ]);
      setOverview(next);
      setTraeQueue(queue);
      setWbAccounts(wb.accounts);
    } catch (cause) {
      if (!quiet) notify("error", "读取签到状态失败", cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (!quiet) setLoading(false);
    }
  }, [demo]);

  useEffect(() => {
    void load();
    if (demo) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) void load(true);
    }, 15000);
    return () => window.clearInterval(timer);
  }, [demo, load]);

  const toggleAuto = async (provider: string, enabled: boolean) => {
    if (demo) return;
    setSaving(provider);
    try {
      setOverview(await checkinSetAuto(provider, enabled));
    } catch (cause) {
      notify("error", "保存签到设置失败", cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(null);
    }
  };

  const run = async () => {
    if (demo || checkingUid || running || overview?.running) return;
    setRunning(true);
    try {
      const next = await checkinRun();
      setOverview(next);
      for (const { name, last } of next.providers) {
        if (!last) continue;
        const tone = last.status === "error" ? "error"
          : ["partial", "device", "unavailable"].includes(last.status) ? "warning" : "success";
        notify(tone, name + " · " + statusLabel(last.status), last.message);
      }
      void refreshCloudUsage("workbuddy", true);
      void refreshCloudUsage("trae", true);
      requestProviderUsageRefresh("workbuddy");
      requestProviderUsageRefresh("trae");
      // Refresh per-account Trae availability and today facts.
      void traeCheckinAccounts().then(setTraeQueue).catch(() => undefined);
    } catch (cause) {
      notify("error", "签到失败", cause instanceof Error ? cause.message : String(cause));
      await load(true);
    } finally {
      setRunning(false);
    }
  };

  const busy = running || !!overview?.running;
  const provider = overview?.providers.find(item => item.id === providerTab);

  /** Manual check-in for one WorkBuddy account only. */
  const checkinWorkbuddyAccount = async (account: WorkBuddyCloudAccount) => {
    if (demo || checkingUid || running) return;
    setCheckingUid(account.uid);
    try {
      const result = await workbuddyCloudCheckin(account.uid);
      void refreshCloudUsage("workbuddy", true);
      requestProviderUsageRefresh("workbuddy");
      await load(true);
      if (result.error) notify("error", "WorkBuddy 签到失败", result.error);
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause);
      await load(true);
      notify("error", "WorkBuddy 签到失败", message);
    } finally {
      setCheckingUid(null);
    }
  };

  /** Manual check-in for one Trae account only (its own virtual device). */
  const checkinTraeAccount = async (account: TraeCheckinAccount) => {
    if (demo || checkingUid || running) return;
    setCheckingUid(account.uid);
    try {
      const report = await traeCheckinRun(true, [account.uid]);
      void refreshCloudUsage("trae", true);
      requestProviderUsageRefresh("trae");
      await load(true);
      const row = report.results.find((item) => item.uid === account.uid);
      if (row && (row.outcome === "error" || row.outcome === "device" || row.outcome === "disabled_device" || row.outcome === "activity_off")) {
        notify("error", "Trae 签到失败", row.message || "请稍后再试。");
      }
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause);
      await load(true);
      notify("error", "Trae 签到失败", message);
    } finally {
      setCheckingUid(null);
    }
  };
  return (
    <div className="page-content checkin-page">
      <header className="page-heading">
        <div>
          <h1>账号签到</h1>
          <p className="checkin-lead">每天签到领积分。</p>
        </div>
        <button
          type="button"
          className="button button-primary checkin-run"
          disabled={demo || busy || checkingUid !== null || saving !== null || loading}
          onClick={() => void run()}
        >
          {busy ? <LoaderCircle size={15} className="spin" aria-hidden="true" /> : <CalendarCheck size={15} aria-hidden="true" />}
          {busy ? "签到中…" : "一键签到"}
        </button>
      </header>

      <ProviderTabs
        label="签到供应商"
        panelId="checkin-panel"
        value={providerTab}
        options={[
          { id: "workbuddy", label: "WorkBuddy" },
          { id: "trae", label: "Trae" },
          { id: "doubao", label: "豆包" },
        ]}
        onChange={setProviderTab}
      />
      <div className="checkin-grid" id="checkin-panel" role="tabpanel" aria-labelledby="checkin-panel-active">
        {loading && !overview ? (
          <p className="empty">正在读取签到状态…</p>
        ) : overview && provider ? (
          <ProviderCard
            key={provider.id}
            provider={provider}
            today={overview.today}
            busy={busy || demo}
            saving={saving !== null}
            onToggleAuto={(id, enabled) => void toggleAuto(id, enabled)}
            extra={
              provider.id === "trae" ? (
                traeQueue ? (
                  <TraeAccountList
                    queue={traeQueue}
                    busy={busy || demo}
                    busyAny={busy || checkingUid !== null || demo}
                    busyUid={checkingUid}
                    onAssign={(account) => setAssigning(account)}
                    onCheckin={(account) => void checkinTraeAccount(account)}
                  />
                ) : (
                  <p className="checkin-muted">正在读取 Trae 账号的设备状态…</p>
                )
              ) : provider.id === "workbuddy" ? (
                wbAccounts ? (
                  <WorkBuddyAccountList
                    accounts={wbAccounts}
                    rows={provider.last?.date === overview.today ? provider.last.accounts ?? [] : []}
                    busyUid={checkingUid}
                    busy={busy || checkingUid !== null || demo}
                    onCheckin={(account) => void checkinWorkbuddyAccount(account)}
                  />
                ) : (
                  <p className="checkin-muted">正在读取 WorkBuddy 账号…</p>
                )
              ) : undefined
            }
          />
        ) : null}
      </div>

      {assigning && (
        <NewDeviceDialog
          uid={assigning.uid}
          nickname={assigning.nickname}
          devices={pool?.devices}
          onClose={() => setAssigning(null)}
          onDone={() => {
            setAssigning(null);
            void load(true);
          }}
        />
      )}
    </div>
  );
});
