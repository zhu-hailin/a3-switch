import type { ReactNode } from "react";
import type {
  CredentialInfo,
  ProviderConfig,
  RelayStatus,
} from "../bindings";
import type { CheckinView, UsageView } from "../App";
import { ProviderActivity } from "./ProviderActivity";
import { ProviderMark } from "./icons";

type Props = {
  provider: ProviderConfig;
  credential: CredentialInfo | null;
  modelList: ReactNode;
  status: RelayStatus | null;
  busy: string | null;
  checkin: CheckinView | null;
  usage: UsageView | null;
  checkinBusy: boolean;
  onToggleEnabled: (enabled: boolean) => void;
  onToggleCheckin: (enabled: boolean) => void;
  onCheckinNow: () => void;
};

function expiry(value: string | null | undefined) {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "—";
  const mins = Math.round((date.getTime() - Date.now()) / 60000);
  if (mins <= 0) return "已过期";
  if (mins < 120) return mins + " 分钟后到期";
  const hours = Math.round(mins / 60);
  if (hours < 48) return hours + " 小时后到期";
  return date.getMonth() + 1 + " 月 " + date.getDate() + " 日到期";
}

function money(value: number) {
  return value.toLocaleString("zh-CN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

/**
 * Provider detail: account state, quota, check-in and the model picker.
 */
export function ProviderPage({
  provider,
  credential,
  modelList,
  status,
  busy,
  checkin,
  usage,
  checkinBusy,
  onToggleEnabled,
  onToggleCheckin,
  onCheckinNow,
}: Props) {
  const providerTitle = (
    <div className="page-title">
      <ProviderMark id={provider.id} size={30} />
      <h1>{provider.name}</h1>
    </div>
  );

  if (credential === null) {
    const host = status?.bind === "0.0.0.0" ? "127.0.0.1" : status?.bind;
    return (
      <div className="page-content">
        <div className="provider-intro">
          <header className="page-heading">{providerTitle}</header>
          <ProviderActivity provider={provider.id} enabled={provider.enabled}
            running={!!status?.running} connected={false} />
        </div>
        <section className="section" aria-labelledby="connection-title">
          <div className="section-heading">
            <h2 id="connection-title">连接状态</h2>
          </div>
          <dl className="settings-list">
            <div className="settings-row">
              <dt>模型服务</dt>
              <dd>未接入</dd>
            </div>
            <div className="settings-row">
              <dt>本机接口</dt>
              <dd>
                {status?.running ? (
                  <code>
                    http://{host}:{status.port}/v1
                  </code>
                ) : (
                  "服务已停止"
                )}
              </dd>
            </div>
          </dl>
        </section>
      </div>
    );
  }

  return (
    <div className="page-content">
      <div className="provider-intro">
      <header className="page-heading">
        {providerTitle}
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
      <ProviderActivity provider={provider.id} enabled={provider.enabled}
        running={!!status?.running} connected={credential.userIdPresent} />
      </div>

      <section className="section" aria-labelledby="account-title">
        <div className="section-heading">
          <h2 id="account-title">账号与连接</h2>
        </div>
        <dl className="account-grid">
          <div>
            <dt>登录状态</dt>
            <dd>
              {credential.userIdPresent ? "已登录" : "未读取到账号"}
            </dd>
          </div>
          <div>
            <dt>有效期</dt>
            <dd>{expiry(credential.expiresAt)}</dd>
          </div>
          <div>
            <dt>自动续期</dt>
            <dd>{credential.refreshable ? "支持" : "不支持"}</dd>
          </div>
          <div>
            <dt>凭据来源</dt>
            <dd>
              {credential.source === "local-storage"
                ? "本机登录状态"
                : credential.source || "—"}
            </dd>
          </div>
          <div>
            <dt>网关</dt>
            <dd>
              <code>{String(provider.options?.baseUrl ?? "—")}</code>
            </dd>
          </div>
          <div>
            <dt>本机接口</dt>
            <dd>
              {status?.running ? (
                <code>http://127.0.0.1:{status.port}/v1</code>
              ) : (
                "服务已停止"
              )}
            </dd>
          </div>
        </dl>
      </section>

      <section className="section" aria-labelledby="credits-title">
        <div className="section-heading">
          <h2 id="credits-title">额度与签到</h2>
          <div className="section-actions">
            <button
              type="button"
              className="button"
              onClick={onCheckinNow}
              disabled={checkinBusy || checkin?.enable === false}
            >
              {checkinBusy ? "签到中…" : checkin?.checkedIn ? "补签一次" : "立即签到"}
            </button>
          </div>
        </div>
        <dl className="settings-list">
          <div className="settings-row">
            <dt>剩余额度</dt>
            <dd>
              {usage && usage.balance !== null ? (
                <span>
                  <strong>{money(usage.balance)}</strong>
                  {usage.quota !== null ? (
                    <span className="muted"> / {money(usage.quota)}</span>
                  ) : null}
                </span>
              ) : (
                <span className="muted">读取中或不可用</span>
              )}
            </dd>
          </div>
          <div className="settings-row">
            <dt>今日签到</dt>
            <dd>
              {checkin === null ? (
                <span className="muted">读取中或不可用</span>
              ) : checkin.checkedIn ? (
                <span>
                  已签到
                  {checkin.credits > 0 ? (
                    <span className="muted"> · 今日 {checkin.credits} 积分</span>
                  ) : null}
                </span>
              ) : checkin.enable ? (
                <span>
                  未签到
                  {checkin.credits > 0 ? (
                    <span className="muted"> · 可领 {checkin.credits} 积分</span>
                  ) : null}
                </span>
              ) : (
                <span className="muted">账号当前不可签到</span>
              )}
            </dd>
          </div>
        </dl>
      </section>

      {modelList}
    </div>
  );
}
