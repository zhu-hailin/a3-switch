import { useCallback, useEffect, useRef, useState } from "react";
import {
  inTauri,
  workbuddyCloudAccounts,
  workbuddyCloudCheckin,
  workbuddyCloudLogin,
  workbuddyCloudRemove,
  workbuddyCloudRename,
  workbuddyCloudSetAutoRenew,
  workbuddyCloudSwitch,
  workbuddyCloudUsages,
  type WorkBuddyCheckin,
  type WorkBuddyCloudAccount,
  type WorkBuddyCloudAccounts,
  type WorkBuddyCloudCheckinResult,
  type WorkBuddyCloudUsage,
} from "../bindings";
import { ProviderMark } from "./icons";

type Props = {
  onWorkbuddyChanged: () => Promise<void> | void;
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

function avatarLabel(account: WorkBuddyCloudAccount) {
  const text = account.nickname.trim();
  if (!text) return "W";
  if (text.startsWith("账号 ")) {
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

function QuotaBar({ usage, loading }: { usage?: WorkBuddyCloudUsage; loading: boolean }) {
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

export function CloudAccounts({ onWorkbuddyChanged }: Props) {
  const [data, setData] = useState<WorkBuddyCloudAccounts | null>(null);
  const [usages, setUsages] = useState<Record<string, WorkBuddyCloudUsage>>({});
  const [checkins, setCheckins] = useState<Record<string, WorkBuddyCloudCheckinResult>>({});
  const [loading, setLoading] = useState(true);
  const [usageLoading, setUsageLoading] = useState(true);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [editingUid, setEditingUid] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const alive = useRef(true);

  const loadUsages = useCallback(async () => {
    if (!inTauri()) {
      setUsageLoading(false);
      return;
    }
    setUsageLoading(true);
    try {
      const rows = await workbuddyCloudUsages();
      if (alive.current) {
        setUsages(Object.fromEntries(rows.map((row) => [row.uid, row])));
      }
    } catch {
      // Keep the previous quota values when the refresh fails.
    } finally {
      if (alive.current) setUsageLoading(false);
    }
  }, []);

  const load = useCallback(async () => {
    if (!inTauri()) {
      setLoading(false);
      setUsageLoading(false);
      return;
    }
    setLoading(true);
    try {
      const next = await workbuddyCloudAccounts();
      if (alive.current) {
        setData(next);
        setError(null);
        setEditingUid((uid) => (uid && next.accounts.some((account) => account.uid === uid) ? uid : null));
      }
      void loadUsages();
    } catch (cause) {
      if (alive.current) setError(reason(cause));
    } finally {
      if (alive.current) setLoading(false);
    }
  }, [loadUsages]);

  useEffect(() => {
    alive.current = true;
    void load();
    return () => {
      alive.current = false;
    };
  }, [load]);

  const refreshAll = async () => {
    if (!inTauri() || busy !== null) return;
    await load();
  };

  const addAccount = async () => {
    if (!inTauri() || busy !== null) return;
    setBusy("login");
    setError(null);
    try {
      const next = await workbuddyCloudLogin();
      if (alive.current) setData(next);
      void loadUsages();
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

  return (
    <div className="page-content">
      <header className="page-heading">
        <h1>云端账号</h1>
        <button
          type="button"
          className="button"
          disabled={loading || busy !== null || !inTauri()}
          onClick={() => void refreshAll()}
        >
          {loading ? "刷新中…" : "刷新"}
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

        {error && <p className="cloud-error" role="alert">{error}</p>}

        {loading ? (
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
                    <span>{formatExpiry(account.expiresAt)}</span>
                    <span>
                      {account.refreshable
                        ? data.autoRenew ? "提前 10 天自动续期" : "自动续期已关闭"
                        : "自动续期不可用"}
                    </span>
                    {checkins[account.uid] && (
                      <span className={checkins[account.uid].error ? "cloud-checkin is-bad" : "cloud-checkin"}>
                        {checkins[account.uid].error ?? checkinText(checkins[account.uid].outcome)}
                      </span>
                    )}
                  </div>
                  <div className="cloud-account-quota">
                    <span className="cloud-quota-label">剩余额度</span>
                    <QuotaBar usage={usages[account.uid]} loading={usageLoading} />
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
    </div>
  );
}
