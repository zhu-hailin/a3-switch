import { useMemo, useState } from "react";
import { Search } from "lucide-react";
import type {
  CredentialInfo,
  ModelInfo,
  ProviderConfig,
  RelayStatus,
} from "../bindings";
import { ProviderMark } from "./icons";

type Props = {
  provider: ProviderConfig;
  credential: CredentialInfo | null;
  models: ModelInfo[];
  status: RelayStatus | null;
  busy: string | null;
  onToggleEnabled: (enabled: boolean) => void;
  onSelectModels: (ids: string[]) => void;
};

function compact(n: number | null) {
  if (!n) return "—";
  if (n >= 1_000_000) return Math.round(n / 100_000) / 10 + "M";
  if (n >= 1000) return Math.round(n / 1000) + "K";
  return String(n);
}

function expiry(value: string | null | undefined) {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "—";
  const mins = Math.round((date.getTime() - Date.now()) / 60000);
  if (mins <= 0) return "已过期";
  if (mins < 120) return mins + " 分钟后到期";
  const hours = Math.round(mins / 60);
  if (hours < 48) return hours + " 小时后到期";
  return (date.getMonth() + 1) + " 月 " + date.getDate() + " 日到期";
}

export function ProviderPage({
  provider,
  credential,
  models,
  status,
  busy,
  onToggleEnabled,
  onSelectModels,
}: Props) {
  const [query, setQuery] = useState("");

  const allIds = useMemo(() => models.map((model) => model.id), [models]);
  // The Rust configuration interprets an empty list as all available models.
  const selected = new Set(provider.selectedModels.length ? provider.selectedModels : allIds);
  const selectedCount = allIds.filter((id) => selected.has(id)).length;
  const needle = query.trim().toLowerCase();
  const visible = models.filter(
    (model) => model.id.toLowerCase().includes(needle) || model.display.toLowerCase().includes(needle),
  );

  function toggleModel(id: string) {
    const next = new Set(selected);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    onSelectModels(allIds.filter((candidate) => next.has(candidate)));
  }

  const hasProviderData = credential !== null || models.length > 0;
  const providerTitle = (
    <div className="page-title">
      <ProviderMark id={provider.id} size={30} />
      <h1>{provider.name}</h1>
    </div>
  );

  if (!hasProviderData) {
    const host = status?.bind === "0.0.0.0" ? "127.0.0.1" : status?.bind;
    return (
      <div className="page-content">
        <header className="page-heading">{providerTitle}</header>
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
              <dd>{status?.running ? <code>http://{host}:{status.port}/v1</code> : "服务已停止"}</dd>
            </div>
          </dl>
        </section>
      </div>
    );
  }

  return (
    <div className="page-content">
      <header className="page-heading">
        {providerTitle}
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
      </header>

      <section className="section" aria-labelledby="account-title">
        <div className="section-heading">
          <h2 id="account-title">账号与连接</h2>
        </div>
        <dl className="account-grid">
          <div>
            <dt>登录状态</dt>
            <dd>{credential ? (credential.userIdPresent ? "已登录" : "未读取到账号") : "暂无账号信息"}</dd>
          </div>
          <div>
            <dt>有效期</dt>
            <dd>{expiry(credential?.expiresAt)}</dd>
          </div>
          <div>
            <dt>自动续期</dt>
            <dd>{credential ? (credential.refreshable ? "支持" : "不支持") : "—"}</dd>
          </div>
          <div>
            <dt>凭据来源</dt>
            <dd>{credential?.source === "local-storage" ? "本机登录状态" : credential?.source ?? "—"}</dd>
          </div>
          <div>
            <dt>网关</dt>
            <dd><code>{String(provider.options?.baseUrl ?? "—")}</code></dd>
          </div>
          <div>
            <dt>本机接口</dt>
            <dd>{status?.running ? <code>127.0.0.1:{status.port}</code> : "服务已停止"}</dd>
          </div>
        </dl>
      </section>

      <section className="section" aria-labelledby="models-title">
        <div className="section-heading">
          <div className="section-actions">
            <h2 id="models-title">模型</h2>
            {models.length > 0 && <span className="muted">已选 {selectedCount} / {models.length}</span>}
          </div>
          <label className="search-field">
            <Search size={15} aria-hidden="true" />
            <input
              type="search"
              aria-label="搜索模型"
              placeholder="搜索模型"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
        </div>

        <div className="model-list">
          {visible.length === 0 ? (
            <p className="empty">{needle ? "没有匹配的模型。" : "暂无可用模型。"}</p>
          ) : (
            <table className="model-table" aria-label="可用模型">
              <thead>
                <tr>
                  <th scope="col">模型名称</th>
                  <th scope="col">上下文</th>
                  <th scope="col">最大输出</th>
                </tr>
              </thead>
              <tbody>
                {visible.map((model) => (
                  <tr key={model.id}>
                    <td>
                      <label className="model-label">
                        <input
                          type="checkbox"
                          checked={selected.has(model.id)}
                          aria-label={"选用 " + model.display}
                          onChange={() => toggleModel(model.id)}
                        />
                        <span className="model-text">
                          <span className="model-name">{model.display}</span>
                          {model.id !== model.display && (
                            <code className="model-id">{model.id}</code>
                          )}
                        </span>
                      </label>
                    </td>
                    <td>{compact(model.contextWindow)}</td>
                    <td>{compact(model.maxOutputTokens)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </section>
    </div>
  );
}
