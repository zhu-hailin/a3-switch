import type { ReactNode } from "react";
import type { RelayStatus } from "../bindings";
import type { UsageView } from "../App";
import { QuotaMeter } from "./QuotaMeter";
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
  if (amount == null || !Number.isFinite(amount)) return <span className="muted">—</span>;
  const title = usage?.updatedAt
    ? "上次更新 " + new Date(usage.updatedAt).toLocaleTimeString("zh-CN")
    : undefined;
  return <QuotaMeter balance={amount} cached={usage?.stale} title={title} />;
}

type QuotaProps = {
  provider: string;
  usage: UsageView | null;
  children?: ReactNode;
};

export function QuotaPanel({ provider, usage, children }: QuotaProps) {
  return (
    <section className="section" data-provider={provider} aria-labelledby="quota-title">
      <div className="section-heading">
        <h2 id="quota-title">剩余额度</h2>
      </div>
      <dl className="settings-list">
        <div className="settings-row">
          <dt>当前额度</dt>
          <dd><PixelBalance usage={usage} /></dd>
        </div>
      </dl>
      {children}
    </section>
  );
}
