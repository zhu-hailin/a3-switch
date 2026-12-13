import type { ReactNode } from "react";
import { RefreshCw } from "lucide-react";
import { CopyButton } from "./CopyButton";
import type { DoubaoStatus, ProviderConfig, RelayStatus } from "../bindings";
import { ProviderActivity } from "./ProviderActivity";
import { ProviderMark, providerLabel, providerName } from "./icons";

type Props = {
  onDetails: () => void;
  provider: ProviderConfig;
  modelList: ReactNode;
  status: RelayStatus | null;
  busy: string | null;
  doubao?: DoubaoStatus | null;
  loading: boolean;
  onRefresh: () => void;
  onLogin: () => void;
  onToggleEnabled: (enabled: boolean) => void;
};

/**
 * Detail page for providers without a dedicated account/check-in panel.
 *
 * Trae and WorkBuddy keep their own pages; anything else that shows up in the
 * `providers` list gets the same enable switch, activity feed and model list
 * without pretending to know an upstream account state.
 */
export function GenericProviderPage({
  onDetails,
  provider,
  modelList,
  status,
  busy,
  doubao,
  loading,
  onRefresh,
  onLogin,
  onToggleEnabled,
}: Props) {
  const running = status?.running ?? false;
  const host = !status?.bind || status.bind === "0.0.0.0" ? "127.0.0.1" : status.bind;
  const endpoint = status?.running ? "http://" + host + ":" + status.port + "/v1" : null;
  const gateway = String(provider.options?.baseUrl ?? "—");
  const label = providerLabel(provider.id);
  const work = doubao !== undefined;
  const unavailable = work ? (loading ? "正在读取模型" : doubao?.failure ? "连接不可用"
    : !doubao?.models.length ? "暂无可用模型" : undefined) : undefined;
  const state = !provider.enabled ? "已停用" : running ? "可接收请求" : "等待转接服务";

  return (
    <div className={work ? "page-content work-page" : "page-content"}>
      <div className="provider-intro">
        <header className="page-heading">
          <div className="page-title">
            <ProviderMark id={provider.id} size={30} />
            <h1>{providerName(provider)}</h1>
          </div>
          <div className="page-switches">
            {work && <button type="button" className="button" disabled={loading} aria-busy={loading} onClick={onRefresh}>
              <RefreshCw size={14} aria-hidden="true" />{loading ? "读取中" : "刷新模型"}
            </button>}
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
        <ProviderActivity
          onDetails={onDetails}
          provider={provider.id}
          enabled={provider.enabled}
          running={running}
          unavailable={unavailable}
        />
      </div>

      {work ? (
        <section className="work-catalog" aria-label="豆包工作连接">
          <div className="work-connection">
            <span className="status" role="status">
              <span className="status-dot" data-active={!!doubao?.loggedIn} aria-hidden="true" />
              {loading && !doubao ? "正在连接豆包工作" : !doubao?.installed ? "未检测到豆包 CLI"
                : doubao.loggedIn ? "豆包工作已登录" : doubao.loggedIn === false ? "豆包工作未登录" : "豆包连接异常"}
            </span>
            {doubao?.installed && doubao.loggedIn === false && !loading &&
              <button type="button" className="button" onClick={onLogin}>登录豆包</button>}
            {endpoint && <span className="work-endpoint">
              <code>{endpoint}</code>
              <CopyButton compact value={endpoint} label="复制本机接口" />
            </span>}
          </div>
          {doubao?.failure ? <p role="alert" className="work-error">{doubao.failure}</p>
            : <p className="muted">内置工具沿用豆包的权限设置，读取部分本机文件时可能无需确认。</p>}
        </section>
      ) : <section className="section" aria-labelledby="provider-state-title">
        <div className="section-heading">
          <h2 id="provider-state-title">接入状态</h2>
          <span className="status">
            <span
              className="status-dot"
              data-active={provider.enabled && running}
              aria-hidden="true"
            />
            {state}
          </span>
        </div>
        <dl className="settings-list">
          <div className="settings-row">
            <dt>供应商</dt>
            <dd>{provider.enabled ? "已启用" : "已停用"}</dd>
          </div>
          <div className="settings-row">
            <dt>转接服务</dt>
            <dd>{running ? "运行中" : "已停止"}</dd>
          </div>
          <div className="settings-row">
            <dt>网关</dt>
            <dd>
              <code title={gateway}>{gateway.replace(/^https?:\/\//, "") || "—"}</code>
            </dd>
          </div>
          <div className="settings-row">
            <dt>本机接口</dt>
            <dd>{endpoint ? <code>{endpoint}</code> : "服务已停止"}</dd>
          </div>
        </dl>
        <p className="muted">
          {provider.enabled
            ? `刷新客户端的模型列表，选择带「${label}」标记的模型。`
            : `启用供应商后，客户端刷新模型列表即可选择带「${label}」标记的模型。`}
        </p>
      </section>}

      {(!work || !!doubao?.models.length) && modelList}
    </div>
  );
}
