import { useMemo, useState } from "react";
import { ArrowRight, Check, LockKeyhole, RefreshCw, Search } from "lucide-react";
import type { ModelInfo, ProviderConfig } from "../bindings";
import { creditMultiplierLabel, creditMultiplierTitle } from "../credit";
import { CopyButton } from "./CopyButton";
import { ModelMark, ProviderMark, providerLabel } from "./icons";
import { ProviderTabs, useStoredTab } from "./ProviderTabs";

type ProviderFilter = "" | "trae" | "workbuddy";

const providerFilters = [
  { id: "", label: "全部" },
  { id: "trae", label: "Trae" },
  { id: "workbuddy", label: "WorkBuddy" },
] as const satisfies readonly { id: ProviderFilter; label: string }[];

type Props = {
  models: ModelInfo[];
  providers: ProviderConfig[];
  value: string;
  busy: boolean;
  onSelect: (id: string) => void;
  onRefresh?: () => void;
};

function AutoModelName({ model }: { model: ModelInfo }) {
  return (
    <span className="auto-name">
      <ModelMark model={model} />
      <span className="model-text">
        <span className="auto-title">
          {model.display || model.id}
          <span className="auto-source"><ProviderMark id={model.provider} size={14} />（{providerLabel(model.provider)}）</span>
        </span>
        <code className="model-id" title={model.clientId}>{model.clientId}</code>
      </span>
    </span>
  );
}

export function AutoPage({ models, providers, value, busy, onSelect, onRefresh }: Props) {
  const [query, setQuery] = useState("");
  const [provider, setProvider] = useStoredTab<ProviderFilter>(
    "a3switch.auto-provider-tab", "", ["", "trae", "workbuddy"]
  );
  const enabled = useMemo(() => new Set(providers.filter(p => p.enabled).map(p => p.id)), [providers]);
  const current = models.find(m => m.clientId === value);
  const needle = query.trim().toLowerCase();
  const groups = useMemo(() => {
    const recommended: ModelInfo[] = [];
    const others: ModelInfo[] = [];
    for (const model of models) {
      if (provider && model.provider !== provider) continue;
      if (needle && !(model.clientId + " " + model.display + " " + providerLabel(model.provider)).toLowerCase().includes(needle)) continue;
      (model.cacheRecommended ? recommended : others).push(model);
    }
    return [{ title: "推荐模型", rows: recommended }, { title: "全部模型", rows: others }];
  }, [models, provider, needle]);
  return (
    <div className="page-content auto-page">
      <header className="page-heading">
        <h1>Auto 模式</h1>
        {onRefresh && <button type="button" className="button" disabled={busy} onClick={onRefresh}>
          <RefreshCw size={14} aria-hidden="true" />刷新列表
        </button>}
      </header>
      <section className="auto-route" aria-label="当前映射">
        <div aria-live="polite">
          <code>auto</code>
          <CopyButton value="auto" label="复制模型 ID" compact />
          <ArrowRight size={17} aria-hidden="true" />
          <strong>{current ? <AutoModelName model={current} /> : value || "请选择模型"}</strong>
        </div>
        <p className="muted">
          {!current ? "未找到映射模型，请刷新列表或重新选择。" :
            !enabled.has(current.provider) ? "映射的供应商未启用，请启用或切换模型。" :
            current.locked ? (current.lockReason || "当前账号的会员等级无法使用此模型，请切换其他模型。") :
            "在 CC Switch 选择 auto。在这里切换模型，下一次请求生效。"}
        </p>
      </section>
      <div className="section-heading model-toolbar">
        <ProviderTabs panelId="auto-panel" label="筛选供应商" value={provider} options={providerFilters} onChange={setProvider} />
        <label className="search-field">
          <Search size={14} aria-hidden="true" />
          <input type="search" value={query} onChange={e => setQuery(e.target.value)}
            placeholder="搜索模型或供应商" aria-label="搜索模型或供应商" />
        </label>
      </div>
      <div className="auto-results" id="auto-panel" role="tabpanel" aria-labelledby="auto-panel-active">
        {groups.map(({ title, rows }) => rows.length > 0 && (
          <section key={title} aria-label={title}>
            <div className="section-heading">
              <h2>{title}</h2>
              <span className="muted">{rows.length} 个</span>
            </div>
            <div className="auto-options">
              {rows.map(m => {
                const selected = m.clientId === value;
                const providerDisabled = !enabled.has(m.provider);
                const lockTitle = m.lockReason || "当前账号的会员等级无法使用此模型";
                const multiplier = creditMultiplierLabel(m.creditMultiplier);
                return (
                  <button key={m.clientId} type="button" aria-pressed={selected}
                    disabled={busy || providerDisabled || m.locked} title={m.locked ? lockTitle : undefined}
                    onClick={() => !selected && !m.locked && onSelect(m.clientId)}>
                    <AutoModelName model={m} />
                    {m.locked && (
                      <span className="model-lock auto-lock" role="img" aria-label={lockTitle} title={lockTitle}>
                        <LockKeyhole size={14} aria-hidden="true" />
                      </span>
                    )}
                    {multiplier && (
                      <span className="model-ratio" title={creditMultiplierTitle(m.creditMultiplier)}>
                        {multiplier}
                      </span>
                    )}
                    {m.locked ? <small>需要会员</small>
                      : m.cacheRecommended && <small>{m.id === "minimax-m4" ? "实测命中较少" : "实测有缓存"}</small>}
                    {providerDisabled ? <span className="muted">未启用</span> : selected && !m.locked && <Check size={17} />}
                  </button>
                );
              })}
            </div>
          </section>
        ))}
        {!groups.some(group => group.rows.length) && <p className="empty">{needle ? "没有匹配的模型" : "暂无模型，请检查供应商登录状态。"}</p>}
      </div>
    </div>
  );
}
