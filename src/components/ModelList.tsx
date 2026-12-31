import { memo, useMemo, useState } from "react";
import { ArrowDown, ArrowUp, ArrowUpDown, Gauge, LockKeyhole, Search } from "lucide-react";
import { inTauri, testModel, type ModelInfo, type ProbeResult, type ProviderConfig } from "../bindings";
import { creditMultiplierLabel, creditMultiplierTitle } from "../credit";
import { CopyButton } from "./CopyButton";
import { effortLabel } from "./effort";
import { ProviderTabs } from "./ProviderTabs";
import { providerLabel } from "./icons";

function compact(n: number | null) {
  if (!n) return "未知";
  if (n >= 1_000_000) return Math.round(n / 100_000) / 10 + "M";
  if (n >= 1000) return Math.round(n / 1000) + "K";
  return String(n);
}

const UNKNOWN_HINT = "上游模型目录未提供该字段";

function contextHint(model: ModelInfo) {
  const from = { catalog: "上游目录", workbuddy: "WorkBuddy 本机目录", reference: "WorkBuddy 内置参考值" };
  const lines = [model.contextWindow
    ? `输入上限 ${model.contextWindow.toLocaleString("zh-CN")} tokens · ${from[model.contextSource]}`
    : UNKNOWN_HINT];
  if (model.supportedEfforts) {
    const levels = model.supportedEfforts.map(level =>
      model.provider === "trae" && level === "low" ? "轻量" : effortLabel(level));
    lines.push(levels.length ? "思考深度 · " + levels.join("、") : "不支持调节思考深度");
  }
  return lines.join("\n");
}

export type ModelSelection = Pick<ProviderConfig, "id" | "selectedModels" | "modelsHidden">;

type Props = {
  models: ModelInfo[];
  providers: ProviderConfig[];
  running: boolean;
  onManage?: (target: string) => void;
  onChange?: (changes: ModelSelection[]) => void;
  saving?: boolean;
  initialFilter?: string;
};

function probeSummary(probe: ProbeResult) {
  const parts = [`首段 ${probe.firstTextMs} ms`];
  if (probe.inputTokens !== null) parts.push("输入 " + probe.inputTokens);
  if (probe.outputTokens !== null) parts.push("输出 " + probe.outputTokens);
  return parts.join(" · ");
}

/** Model rows stay stable when status changes elsewhere in the app. */
export const ModelList = memo(function ModelList({
  models, providers, running, onManage, onChange, saving, initialFilter = "",
}: Props) {
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState(initialFilter);
  const [onlySelected, setOnlySelected] = useState(false);
  const [sort, setSort] = useState<"none" | "descending" | "ascending">("none");
  const SortIcon = sort === "none" ? ArrowUpDown : sort === "descending" ? ArrowDown : ArrowUp;
  const [testing, setTesting] = useState("");
  const [probes, setProbes] = useState<Record<string, ProbeResult | string>>({});
  const byProvider = useMemo(() => new Map(providers.map(p => [p.id, p])), [providers]);
  const selected = useMemo(() => {
    const ids = new Set<string>();
    for (const model of models) {
      const p = byProvider.get(model.provider);
      if (p && !p.modelsHidden && (!p.selectedModels.length || p.selectedModels.includes(model.id))) {
        ids.add(model.clientId);
      }
    }
    return ids;
  }, [models, byProvider]);

  const scoped = useMemo(() => filter ? models.filter(m => m.provider === filter) : models, [models, filter]);
  const selectedCount = scoped.filter(m => selected.has(m.clientId)).length;
  const needle = query.trim().toLowerCase();
  const visible = useMemo(() => {
    const words = needle.split(/\s+/).filter(Boolean);
    const rows = scoped.filter(m => {
      if (onlySelected && !selected.has(m.clientId)) return false;
      const text = `${m.clientId} ${m.display}（${providerLabel(m.provider)}）`.toLowerCase();
      return words.every(word => text.includes(word));
    });
    if (sort !== "none") {
      rows.sort((a, b) => {
        if (!a.contextWindow || !b.contextWindow) return Number(!a.contextWindow) - Number(!b.contextWindow);
        return sort === "descending" ? b.contextWindow - a.contextWindow : a.contextWindow - b.contextWindow;
      });
    }
    return rows;
  }, [scoped, needle, onlySelected, selected, sort]);

  // Plan-locked rows cannot be selected, including through select-all.
  const selectable = visible.filter(m => !m.locked);
  const checkedCount = selectable.filter(m => selected.has(m.clientId)).length;

  function update(rows: ModelInfo[], checked: boolean) {
    if (!onChange || saving || !rows.length) return;
    const eligible = rows.filter(m => !m.locked);
    if (!eligible.length) return;
    const next = new Set(selected);
    for (const m of eligible) {
      if (checked) next.add(m.clientId);
      else next.delete(m.clientId);
    }
    const changed = new Set(eligible.map(m => m.provider));
    onChange([...changed].map(id => {
      const all = models.filter(m => m.provider === id);
      const ids = all.filter(m => next.has(m.clientId)).map(m => m.id);
      // Empty meant "all" before explicit hiding was available.
      return { id, selectedModels: ids.length === all.length ? [] : ids, modelsHidden: ids.length === 0 };
    }));
  }

  async function probe(id: string) {
    setTesting(id);
    try {
      const result = await testModel(id);
      setProbes(previous => ({ ...previous, [id]: result }));
    } catch (error) {
      setProbes(previous => ({ ...previous, [id]: String(error) }));
    } finally {
      setTesting("");
    }
  }

  return (
    <section className="section model-section" aria-label="模型列表">
      <div className="section-heading model-toolbar">
        {onChange ? (
          <ProviderTabs label="筛选供应商" panelId="models-panel" value={filter}
            options={[{ id: "", label: "全部" }, ...providers.map(p => ({ id: p.id, label: providerLabel(p.id) }))]}
            onChange={setFilter} />
        ) : (
          <div className="section-actions">
            <h2>模型</h2>
            <span className="muted">{models.length} 个</span>
          </div>
        )}
        <div className="section-actions">
          <label className="search-field">
            <Search size={15} aria-hidden="true" />
            <input type="search" aria-label="搜索模型" placeholder={onChange ? "搜索模型或供应商" : "搜索模型"}
              value={query} onChange={(event) => setQuery(event.target.value)} />
          </label>
          {onManage && <button type="button" className="button" onClick={() => onManage("models")}>管理模型</button>}
        </div>
      </div>
      {onChange && (
        <div className="model-count muted">
          <span>已选 {selectedCount} / {scoped.length}{needle && ` · ${visible.length} 个匹配`}</span>
          <label><input type="checkbox" checked={onlySelected}
            onChange={event => setOnlySelected(event.target.checked)} />仅看已选</label>
        </div>
      )}
      <div className="model-list" id={onChange ? "models-panel" : undefined}
        role={onChange ? "tabpanel" : undefined} aria-labelledby={onChange ? "models-panel-active" : undefined}>
        {visible.length === 0 ? (
          <p className="empty">
            {onlySelected ? "当前没有匹配的已选模型，可取消「仅看已选」。"
              : needle ? "没有匹配的模型。" : "暂无可用模型，请检查账号或刷新列表。"}
          </p>
        ) : (
          <table className="model-table" aria-label="模型目录">
            <thead>
              <tr>
                <th scope="col">
                  <label className="model-column">
                    {onChange && (
                      <input type="checkbox" aria-label="全选当前可选择模型" title="仅更改当前筛选结果；需要会员的锁定模型不会被选中"
                        disabled={saving || selectable.length === 0} checked={selectable.length > 0 && checkedCount === selectable.length}
                        ref={el => { if (el) el.indeterminate = checkedCount > 0 && checkedCount < selectable.length; }}
                        onChange={event => update(visible, event.target.checked)} />
                    )}
                    模型名称
                  </label>
                </th>
                <th scope="col" aria-sort={sort}>
                  <button type="button" className="context-sort" title="按上下文大小排序"
                    onClick={() => setSort(sort === "none" ? "descending" : sort === "descending" ? "ascending" : "none")}>
                    上下文<SortIcon size={12} aria-hidden="true" />
                  </button>
                </th>
                <th scope="col">最大输出</th>
                <th scope="col">操作</th>
              </tr>
            </thead>
            <tbody>
              {visible.map((model) => {
                const id = model.clientId;
                const result = probes[id];
                const testingRow = testing === id;
                const multiplier = creditMultiplierLabel(model.creditMultiplier);
                const lockTitle = model.lockReason || "当前账号的会员等级无法使用此模型";
                const disabled = model.locked ? lockTitle
                  : !inTauri() ? "浏览器预览不发送请求" : !running ? "请先启动转接服务"
                  : !byProvider.get(model.provider)?.enabled ? "请先启用供应商" : "";
                return (
                  <tr key={id} data-provider={model.provider} data-locked={model.locked ? "true" : "false"}
                    className={model.locked ? "model-row-locked" : undefined}>
                    <td>
                      <label className="model-label" title={model.locked ? `${id} · ${lockTitle}` : id}>
                        {onChange && (
                          <input type="checkbox" checked={selected.has(id)} disabled={saving || model.locked}
                            aria-label={"选用 " + id} aria-description={model.locked ? lockTitle : undefined}
                            title={model.locked ? lockTitle : undefined}
                            onChange={event => update([model], event.target.checked)} />
                        )}
                        <span className="model-text">
                          <span className="model-name">
                            <span>{model.display}</span>
                            <span className="model-provider">（{providerLabel(model.provider)}）</span>
                            {model.locked && (
                              <span className="model-lock" role="img" aria-label={lockTitle} title={lockTitle}>
                                <LockKeyhole size={14} aria-hidden="true" />
                                <span>需要会员</span>
                              </span>
                            )}
                            {multiplier && (
                              <span className="model-ratio" title={creditMultiplierTitle(model.creditMultiplier)}>
                                {multiplier}
                              </span>
                            )}
                          </span>
                          {model.id.toLowerCase() !== model.display.toLowerCase() && (
                            <code className="model-id">{id}</code>
                          )}
                          {result && !testingRow && (
                            <span role="status" className={typeof result === "string" ? "probe-error" : "probe-ok"}>
                              {typeof result === "string" ? result : probeSummary(result)}
                            </span>
                          )}
                        </span>
                      </label>
                    </td>
                    <td title={contextHint(model)} className={model.contextWindow && model.contextWindow >= 1_000_000 ? "long-context" : undefined}>
                      {compact(model.contextWindow)}
                    </td>
                    <td title={model.maxOutputTokens ? model.maxOutputTokens.toLocaleString("zh-CN") + " tokens" : UNKNOWN_HINT}>
                      {compact(model.maxOutputTokens)}
                    </td>
                    <td>
                      <div className="model-actions">
                        <CopyButton compact value={id} label={"复制模型 ID " + id} />
                        <button type="button" className="button button-quiet probe-button"
                          title={disabled || "发送一条短请求，消耗少量模型额度"}
                          disabled={!!disabled || !!testing} aria-label={"测速 " + id}
                          onClick={() => void probe(id)}>
                          <Gauge size={14} aria-hidden="true" />
                          {testingRow ? "测速中" : "测速"}
                        </button>
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
});
