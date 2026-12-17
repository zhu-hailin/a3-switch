import type { ReactNode } from "react";
import type { RelayStatus } from "../bindings";
import type { UsageView } from "../App";
import "./credits.css";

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

type AccountProps = {
  login: string;
  expiresAt?: string | null;
  refreshable?: boolean;
  source: string;
  gateway?: string;
  status: RelayStatus | null;
  action?: ReactNode;
  children?: ReactNode;
};

export function AccountPanel({login, expiresAt, refreshable, source, gateway, status, action, children}: AccountProps) {
  const host = !status?.bind || status.bind === "0.0.0.0" ? "127.0.0.1" : status.bind;
  const endpoint = status?.running ? "http://" + host + ":" + status.port + "/v1" : null;
  return (
    <section className="section" aria-labelledby="account-title">
      <div className="section-heading">
        <h2 id="account-title">账号与连接</h2>
        {action}
      </div>
      <dl className="account-grid">
        <div><dt>登录状态</dt><dd>{login}</dd></div>
        <div><dt>有效期</dt><dd>{expiry(expiresAt)}</dd></div>
        <div><dt>自动续期</dt><dd>{refreshable == null ? "—" : refreshable ? "支持" : "不支持"}</dd></div>
        <div><dt>凭据来源</dt><dd>{source}</dd></div>
        <div><dt>网关</dt><dd><code title={gateway}>{gateway?.replace(/^https?:\/\//, "") || "—"}</code></dd></div>
        <div><dt>本机接口</dt><dd>{endpoint ? <code>{endpoint}</code> : "服务已停止"}</dd></div>
      </dl>
      {children}
    </section>
  );
}

function PixelBalance({ usage }: { usage: UsageView | null }) {
  const amount = usage?.balance;
  const quota = usage?.quota;
  if (amount == null || !Number.isFinite(amount)) return <span className="muted">—</span>;
  const known = quota != null && Number.isFinite(quota) && quota > 0 && amount <= quota;
  const percent = known ? Math.max(0, amount / quota * 100) : null;
  return (
    <div className="credit-balance" title={usage?.updatedAt
      ? "上次更新 " + new Date(usage.updatedAt).toLocaleTimeString("zh-CN") : undefined}>
      <span className="credit-amount">
        {usage?.stale && <span className="credit-cached">缓存</span>}
        <strong>{money(amount)}</strong>
        <span className="muted">{known ? " / " + money(quota) : " 积分"}</span>
      </span>
      {percent !== null && (
        <div className="credit-meter" data-low={percent <= 15}>
          <div className="credit-track" role="progressbar" aria-label="剩余积分"
            aria-valuemin={0} aria-valuemax={100} aria-valuenow={Number(percent.toFixed(2))}
            aria-valuetext={money(amount) + " / " + money(quota!) + " 积分"}>
            <div className="credit-fill" style={{ width: percent + "%" }} />
          </div>
          <span className="credit-ratio">{Number(percent.toFixed(1))}%</span>
        </div>
      )}
    </div>
  );
}

type CreditsProps = {
  provider: string;
  usage: UsageView | null;
  checked?: boolean;
  deviceChecked?: boolean;
  credits?: number;
  streak?: number;
  busy: boolean;
  disabled: boolean;
  unavailable?: boolean;
  onClaim: () => void;
  children?: ReactNode;
};

export function CreditsPanel({provider, usage, checked, deviceChecked, credits, streak, busy, disabled, unavailable, onClaim, children}: CreditsProps) {
  const deviceOnly = deviceChecked === true && checked !== true;
  return (
    <section className="section" data-provider={provider} aria-labelledby="credits-title">
      <div className="section-heading">
        <h2 id="credits-title">额度与签到</h2>
        <button type="button" className="button" disabled={busy || disabled || deviceOnly} onClick={onClaim}>
          {busy ? "签到中…" : deviceOnly ? "今日已签到" : checked ? "补签一次" : "立即签到"}
        </button>
      </div>
      <dl className="settings-list">
        <div className="settings-row">
          <dt>剩余额度</dt>
          <dd><PixelBalance usage={usage} /></dd>
        </div>
        <div className="settings-row">
          <dt>今日签到</dt>
          <dd aria-live="polite">
            {checked == null ? "—" : unavailable && !checked ? "账号当前不可签到" : checked ? (
              <div className="checkin-reward">
                <span className="checkin-signed">
                  <svg viewBox="0 0 12 12" width="13" height="13" aria-hidden="true">
                    <path fill="currentColor" d="M0 5h2v2h2v2h1V7h2V5h2V3h2V1h1v4h-2v2H8v2H6v2H3V9H1V7H0z" />
                  </svg>
                  已签到
                </span>
                {credits != null && credits > 0 && (
                  <span className="checkin-points">
                    <svg viewBox="0 0 16 16" width="16" height="16" shapeRendering="crispEdges" aria-hidden="true">
                      <path fill="#a76114" d="M5 0h6v1h2v2h2v2h1v6h-1v2h-2v2h-2v1H5v-1H3v-2H1v-2H0V5h1V3h2V1h2z"/>
                      <path fill="#ffcb4b" d="M5 1h6v1h2v2h1v7h-1v2h-2v1H5v-1H3v-2H2V4h1V2h2z"/>
                      <path fill="#fff3a5" d="M5 2h5v1H5v2H3V3h2zM3 5h1v4H3z"/>
                      <path fill="#c78018" d="M7 4h3v7H7z"/>
                      <path fill="#fff0a1" d="M7 4h1v6H7z"/>
                    </svg>
                    今日 <strong>+{credits.toLocaleString("zh-CN")}</strong> 积分
                  </span>
                )}
                {streak != null && streak > 0 && <span className="checkin-streak">连续 {streak} 天</span>}
              </div>
            ) : deviceOnly ? (
              <div className="checkin-reward">
                <span className="checkin-signed">
                  <svg viewBox="0 0 12 12" width="13" height="13" aria-hidden="true">
                    <path fill="currentColor" d="M0 5h2v2h2v2h1V7h2V5h2V3h2V1h1v4h-2v2H8v2H6v2H3V9H1V7H0z" />
                  </svg>
                  本设备今日已签到
                </span>
                {credits != null && credits > 0 && <span className="checkin-streak">明日可领 {credits} 积分</span>}
              </div>
            ) : (
              <span>未签到
                {credits != null && credits > 0 && <span className="muted"> · 可领 {credits} 积分</span>}
              </span>
            )}
          </dd>
        </div>
      </dl>
      {children}
    </section>
  );
}
