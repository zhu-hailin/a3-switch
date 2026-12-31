import { ChevronRight } from "lucide-react";
import type { AppConfig, CreatedKey, RelayStatus, WorkBuddyStatus } from "../bindings";
import { AccessKeys } from "./AccessKeys";
import { CopyButton } from "./CopyButton";
import { CcSwitchImport } from "./CcSwitchImport";
import { ProviderMark, providerName } from "./icons";

type Props = {
  status: RelayStatus | null;
  config: AppConfig | null;
  /** Model count per provider id; a missing entry means "not loaded yet". */
  modelCounts: Record<string, number>;
  busy: string | null;
  onToggleRelay: () => void;
  wb: WorkBuddyStatus | null;
  onAuthorize: () => void;
  onLogin: () => void;
  onCreateKey: (name: string) => Promise<CreatedKey>;
  onDeleteKey: (id: string) => Promise<void>;
  onOpenProvider: (id: string) => void;
};

function baseEndpoint(status: RelayStatus | null, config: AppConfig | null) {
  const port = status?.port ?? config?.relay.port ?? 15722;
  const host = status?.bind ?? config?.relay.bind ?? "127.0.0.1";
  return "http://" + (host === "0.0.0.0" ? "127.0.0.1" : host) + ":" + port;
}

export function OverviewPage({
  status,
  config,
  modelCounts,
  busy,
  onToggleRelay,
  wb,
  onAuthorize,
  onLogin,
  onCreateKey,
  onDeleteKey,
  onOpenProvider,
}: Props) {
  const running = status?.running ?? false;
  const enabled = config?.providers.filter((provider) => provider.enabled) ?? [];
  const baseUrl = baseEndpoint(status, config);
  const openaiEndpoint = baseUrl + "/v1";
  const anthropicEndpoint = baseUrl;

  return (
    <div className="page-content">
      <header className="page-heading">
        <h1>总览</h1>
      </header>

      <section className="section" aria-labelledby="relay-title">
        <div className="section-heading">
          <h2 id="relay-title">转接服务</h2>
          <div className="section-actions">
            <span className="status">
              <span className="status-dot" data-active={running} aria-hidden="true" />
              {running ? "运行中" : "已停止"}
            </span>
            <button
              type="button"
              className={running ? "button" : "button button-primary"}
              onClick={onToggleRelay}
              disabled={busy === "relay"}
            >
              {busy === "relay" ? "处理中…" : running ? "停止服务" : "启动服务"}
            </button>
          </div>
        </div>

        <dl className="settings-list">
          <div className="settings-row">
            <dt>公共地址</dt>
            <dd className="endpoint-value">
              <div className="endpoint-list">
                <div className="endpoint-line">
                  <span className="endpoint-tag">OpenAI</span>
                  <code>{openaiEndpoint}</code>
                  <CopyButton value={openaiEndpoint} label="复制 OpenAI 接口地址" />
                </div>
                <div className="endpoint-line">
                  <span className="endpoint-tag">Anthropic</span>
                  <code>{anthropicEndpoint}</code>
                  <CopyButton value={anthropicEndpoint} label="复制 Anthropic 接口地址" />
                </div>
              </div>
              <div className="section-actions">
                <CcSwitchImport port={status?.running ? status.port : null} />
              </div>
            </dd>
          </div>
          {status?.lanAddresses.length ? (
            <div className="settings-row">
              <dt>局域网地址</dt>
              <dd className="address-list">
                {status.lanAddresses.map((address) => <code key={address}>{address}</code>)}
              </dd>
            </div>
          ) : null}
        </dl>
        {running && wb && (!wb.configured || wb.failure || !enabled.some(p => p.id === "workbuddy")) && (
          <div className="settings-row">
            <span>WorkBuddy</span>
            <div className="section-actions">
              <button type="button" className="button button-primary" disabled={!!busy} onClick={onLogin}>
                {busy === "login" ? "等待登录…" : "登录 WorkBuddy"}
              </button>
              {(wb.configured || wb.savedAuth) && (
                <button type="button" className="button" disabled={!!busy} onClick={onAuthorize}>
                  {busy === "authorize" ? "验证中…" : "一键授权"}
                </button>
              )}
              {!(wb.configured || wb.savedAuth) && (
                <button type="button" className="button" onClick={() => onOpenProvider("workbuddy")}>首次接入</button>
              )}
            </div>
          </div>
        )}
      </section>

      <AccessKeys
        entries={config?.keys ?? []}
        defaultKey={status?.key}
        disabled={!config || busy !== null}
        onCreate={onCreateKey}
        onDelete={onDeleteKey}
      />

      <section className="section" aria-labelledby="providers-title">
        <div className="section-heading">
          <h2 id="providers-title">已启用的供应商</h2>
          <button className="button" type="button" onClick={() => onOpenProvider("models")}>
            管理模型
          </button>
        </div>
        <div className="provider-list">
          {enabled.length === 0 ? (
            <p className="empty">暂无已启用的供应商，可从左侧进入供应商页面。</p>
          ) : (
            enabled.map((provider) => (
              <button
                key={provider.id}
                type="button"
                className="provider-row"
                onClick={() => onOpenProvider(provider.id)}
              >
                <ProviderMark id={provider.id} />
                <span className="provider-name">{providerName(provider)}</span>
                {modelCounts[provider.id] > 0 && (
                  <span className="muted">{modelCounts[provider.id]} 个模型</span>
                )}
                <ChevronRight size={16} aria-hidden="true" />
              </button>
            ))
          )}
        </div>
      </section>
    </div>
  );
}
