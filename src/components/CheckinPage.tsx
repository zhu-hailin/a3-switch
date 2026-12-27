import { useCallback, useEffect, useState } from "react";
import { CalendarCheck, Check, Clock3, LoaderCircle } from "lucide-react";
import {
  checkinOverview,
  checkinRun,
  checkinSetAuto,
  inTauri,
  type CheckinAccountRow,
  type CheckinOverview,
  type CheckinProviderView,
} from "../bindings";
import { refreshCloudUsage } from "../cloudUsageCache";
import { ProviderMark } from "./icons";
import { ProviderTabs, useStoredTab } from "./ProviderTabs";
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

function ProviderCard({
  provider,
  today,
  busy,
  saving,
  onToggleAuto,
}: {
  provider: CheckinProviderView;
  today: string;
  busy: boolean;
  saving: boolean;
  onToggleAuto: (provider: string, enabled: boolean) => void;
}) {
  const last = provider.last;
  const isToday = last?.date === today;
  const state = last?.status ?? "";
  const done = isToday && (state === "claimed" || state === "already");
  return (
    <section className="section checkin-card" data-provider={provider.id} aria-labelledby={`checkin-${provider.id}`}>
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
      {last?.accounts && <AccountRows accounts={last.accounts} />}
      {!provider.connected && (
        <p className="checkin-muted">接入账号后，可在这里使用一键签到或开启自动签到。</p>
      )}
      {provider.connected && provider.id === "doubao" && provider.auto && (
        <p className="checkin-muted">豆包签到通过本机 Edge / Chrome 打开官方活动页完成，每次只提交一次。</p>
      )}
      {provider.connected && provider.id === "trae" && (
        <p className="checkin-muted">Trae 仅支持当前使用的账号在本设备签到。</p>
      )}
    </section>
  );
}

export function CheckinPage() {
  const demo = !inTauri();
  const [providerTab, setProviderTab] = useStoredTab<"workbuddy" | "trae" | "doubao">(
    "a3switch.checkin-provider-tab", "workbuddy", ["workbuddy", "trae", "doubao"]
  );
  const [overview, setOverview] = useState<CheckinOverview | null>(demo ? demoOverview : null);
  const [loading, setLoading] = useState(!demo);
  const [running, setRunning] = useState(false);
  const [saving, setSaving] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async (quiet = false) => {
    if (demo) return;
    if (!quiet) setLoading(true);
    try {
      const next = await checkinOverview();
      setOverview(next);
      setError(null);
    } catch (cause) {
      if (!quiet) setError(cause instanceof Error ? cause.message : String(cause));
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
    setError(null);
    try {
      setOverview(await checkinSetAuto(provider, enabled));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(null);
    }
  };

  const run = async () => {
    if (demo || running || overview?.running) return;
    setRunning(true);
    setError(null);
    try {
      const next = await checkinRun();
      setOverview(next);
      void refreshCloudUsage("workbuddy", true);
      void refreshCloudUsage("trae", true);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
      await load(true);
    } finally {
      setRunning(false);
    }
  };

  const busy = running || !!overview?.running;
  return (
    <div className="page-content checkin-page">
      <header className="page-heading">
        <div>
          <h1>账号签到</h1>
          <p className="checkin-lead">集中管理 WorkBuddy、Trae 与豆包的签到；自动签到与一键签到只在此页操作。</p>
        </div>
        <button
          type="button"
          className="button button-primary checkin-run"
          disabled={demo || busy || saving !== null || loading}
          onClick={() => void run()}
        >
          {busy ? <LoaderCircle size={15} className="spin" aria-hidden="true" /> : <CalendarCheck size={15} aria-hidden="true" />}
          {busy ? "签到中…" : "一键签到"}
        </button>
      </header>

      {error && <p className="cloud-error" role="alert">{error}</p>}
      <ProviderTabs
        label="签到供应商分页"
        value={providerTab}
        options={[
          { id: "workbuddy", label: "WorkBuddy" },
          { id: "trae", label: "Trae" },
          { id: "doubao", label: "豆包" },
        ]}
        onChange={setProviderTab}
      />
      {loading && !overview ? (
        <p className="empty">正在读取签到状态…</p>
      ) : overview ? (
        <div className="checkin-grid">
          {overview.providers.filter((provider) => provider.id === providerTab).map((provider) => (
            <ProviderCard
              key={provider.id}
              provider={provider}
              today={overview.today}
              busy={busy}
              saving={saving === provider.id}
              onToggleAuto={(id, enabled) => void toggleAuto(id, enabled)}
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}
