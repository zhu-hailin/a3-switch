import { useEffect, useState, type ReactNode } from "react";
import {
  inTauri,
  workbuddyCheckinNow,
  type ProviderConfig,
  type RelayStatus,
  type WorkBuddyCheckinStatus,
  type WorkBuddyStatus,
} from "../bindings";
import { ProviderActivity } from "./ProviderActivity";
import { AccountPanel, CreditsPanel } from "./AccountCredits";
import { demoCheckin } from "../demo";
import type { UsageView } from "../App";
import { ProviderMark, providerName } from "./icons";

type Props = {
  onDetails: () => void;
  provider: ProviderConfig;
  status: RelayStatus | null;
  wb: WorkBuddyStatus | null;
  usage: UsageView | null;
  checkin: WorkBuddyCheckinStatus | null;
  onClaimed: () => Promise<void>;
  modelList: ReactNode;
  busy: string | null;
  onToggleEnabled: (enabled: boolean) => void;
  onToggleCheckin: (enabled: boolean) => void;
  onReconnect: (force?: boolean) => Promise<void>;
  onSaveAuth: (input: null | {
    accessToken: string;
    refreshToken: string;
    uid?: string;
    domain?: string;
  }) => Promise<void>;
  onLogin: () => Promise<void>;
};

/**
 * WorkBuddy detail page.
 *
 * Kept separate from `ProviderPage`: that one reports Trae's account, quota and
 * daily check-in, none of which exist for this upstream. Sharing the component
 * made the WorkBuddy page display Trae's numbers, which is worse than nothing.
 */
export function WorkBuddyPage({
  provider,
  status,
  wb,
  usage,
  checkin,
  onClaimed,
  modelList,
  busy,
  onDetails,
  onToggleEnabled,
  onToggleCheckin,
  onSaveAuth,
  onReconnect,
  onLogin,
}: Props) {
  const running = status?.running ?? false;
  const configured = wb?.configured ?? false;

  const [accessToken, setAccessToken] = useState("");
  const [refreshToken, setRefreshToken] = useState("");
  const [uid, setUid] = useState("");
  const [domain, setDomain] = useState("");
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState("");
  const [checkinBusy, setCheckinBusy] = useState(false);
  const [checkinNote, setCheckinNote] = useState("");
  const lastCheckin = checkin?.outcome;
  const checked = checkin?.checkedIn;
  const [mode, setMode] = useState<"authorize" | "login" | "manual" | null>(null);
  const expired = /HTTP (401|403)|已过期/.test(wb?.failure ?? "");
  const canAuthorize = !!(configured || wb?.savedAuth);
  const connected = configured && !wb?.failure && provider.enabled;
  useEffect(() => {
    if (!inTauri() || !configured || saving || !provider.enabled) return;
    const timer = window.setTimeout(() => void onReconnect(true), wb?.failure ? 60000 : 300000);
    return () => window.clearTimeout(timer);
  }, [configured, provider.enabled, saving, wb, onReconnect]);

  const submit = async (action: "authorize" | "manual") => {
    setMode(action);
    setSaving(true);
    setFailure("");
    try {
      await onSaveAuth(action === "authorize" ? null : {
        accessToken: accessToken.trim(),
        refreshToken: refreshToken.trim(),
        uid: uid.trim() || undefined,
        domain: domain.trim() || undefined,
      });
      setAccessToken("");
      setRefreshToken("");
    } catch (error) {
      setFailure(String(error instanceof Error ? error.message : error));
    } finally {
      setSaving(false);
      setMode(null);
    }
  };

  const login = async () => {
    setMode("login");
    setSaving(true);
    setFailure("");
    try {
      await onLogin();
      setAccessToken("");
      setRefreshToken("");
    } catch (error) {
      setFailure(String(error instanceof Error ? error.message : error));
    } finally {
      setSaving(false);
      setMode(null);
    }
  };

  const claim = async () => {
    setCheckinBusy(true);
    setCheckinNote("");
    try {
      await workbuddyCheckinNow();
      await onClaimed();
    } catch (error) {
      setCheckinNote(String(error instanceof Error ? error.message : error));
    } finally {
      setCheckinBusy(false);
    }
  };

  return (
    <div className="page-content">
      <div className="provider-intro">
      <header className="page-heading">
        <div className="page-title">
          <ProviderMark id={provider.id} size={30} />
          <h1>{providerName(provider)}</h1>
        </div>
        <div className="page-switches">
          <label className="switch-field">
            <span>自动每日签到</span>
            <input
              type="checkbox"
              role="switch"
              className="switch"
              checked={provider.autoCheckin}
              onChange={(event) => onToggleCheckin(event.target.checked)}
              disabled={busy === "provider"}
            />
          </label>
          <label className="switch-field">
            <span>启用供应商</span>
            <input
              type="checkbox"
              role="switch"
              className="switch"
              checked={provider.enabled}
              onChange={(event) => onToggleEnabled(event.target.checked)}
              disabled={busy === "provider"}
            />
          </label>
        </div>
      </header>
      <ProviderActivity onDetails={onDetails} provider={provider.id} enabled={provider.enabled}
        running={running} connected={connected} />
      </div>

      <AccountPanel
        login={!wb ? "—" : expired ? "授权失效" : wb.failure ? "连接失败" : configured ? "已登录" : canAuthorize ? "待授权" : "未接入"}
        expiresAt={wb?.expiresAt}
        refreshable={configured ? wb?.refreshable : undefined}
        source={configured ? (wb?.encrypted ? "本机加密凭据" : "本机凭据文件") : "—"}
        gateway={wb?.baseUrl}
        status={status}
        action={!connected && (
          <div className="section-actions">
            <button type="button" className="button button-primary" disabled={saving}
              onClick={() => void login()}>{mode === "login" ? "等待登录…" : "登录 WorkBuddy"}</button>
            {canAuthorize && (
              <button type="button" className="button" disabled={saving || !running || busy === "authorize"}
                onClick={() => void submit("authorize")}>{mode === "authorize" ? "验证中…" : "一键授权"}</button>
            )}
          </div>
        )}
      >
        {mode === "login" && (
          <p className="muted">请在浏览器中完成 WorkBuddy 登录；成功后会自动接入并开启自动续期。</p>
        )}
        {!connected && canAuthorize && !running && <p className="muted">请先在总览启动转接服务。</p>}
        {wb?.warning && <p className="notice is-bad" role="alert">{wb.warning}</p>}
        {failure && <p className="notice is-bad" role="alert">{failure}</p>}
        {wb?.failure && <p className="notice is-bad" role="alert">{wb.failure}</p>}
      </AccountPanel>

      <CreditsPanel
        provider={provider.id}
        usage={usage}
        checked={inTauri() ? (configured ? checked : undefined) : demoCheckin.checkedIn}
        credits={inTauri() ? lastCheckin?.credit : demoCheckin.credits}
        streak={inTauri() ? lastCheckin?.streakDays : 7}
        busy={checkinBusy}
        disabled={!configured || saving}
        onClaim={() => void claim()}
      >
        {checkinNote && <p className="notice">{checkinNote}</p>}
      </CreditsPanel>

      {wb && (!configured || expired) && (
        <details className="section wb-credentials" open={!canAuthorize || expired || !!failure}>
          <summary>手动接入</summary>
          <div className="credential-form">
            <label>
              <span>accessToken</span>
              <input
                type="password"
                value={accessToken}
                onChange={(event) => setAccessToken(event.target.value)}
                placeholder="输入已授权的 accessToken"
                autoComplete="off"
                spellCheck={false}
              />
            </label>
            <label>
              <span>refreshToken</span>
              <input
                type="password"
                value={refreshToken}
                onChange={(event) => setRefreshToken(event.target.value)}
                placeholder="用于 token 过期后自动续期"
                autoComplete="off"
                spellCheck={false}
              />
            </label>
            <div className="credential-row">
              <label>
                <span>uid（可选）</span>
                <input
                  value={uid}
                  onChange={(event) => setUid(event.target.value)}
                  autoComplete="off"
                  spellCheck={false}
                />
              </label>
              <label>
                <span>domain（可选）</span>
                <input
                  value={domain}
                  onChange={(event) => setDomain(event.target.value)}
                  placeholder="留空走国内站点"
                  autoComplete="off"
                  spellCheck={false}
                />
              </label>
            </div>
            <div className="credential-actions">
              <button
                type="button"
                className="button button-primary"
                onClick={() => void submit("manual")}
                disabled={saving || !accessToken.trim() || !refreshToken.trim()}
              >
                {mode === "manual" ? "验证中…" : "验证并保存"}
              </button>
              <span className="muted">
                验证成功后保存，下次启动自动恢复。
              </span>
            </div>
          </div>
        </details>
      )}
      {modelList}
    </div>
  );
}
