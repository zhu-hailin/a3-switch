import { memo, useMemo, useState } from "react";
import { ArrowDown, ArrowUp, ArrowUpDown, Gauge, Search } from "lucide-react";
import { inTauri, testModel, type ModelInfo, type ProbeResult, type ProviderConfig, type ReasoningEffort } from "../bindings";
import { CopyButton } from "./CopyButton";
import { effortLabel } from "./effort";
import { providerLabel } from "./icons";

function compact(n: number | null) {
  if (!n) return "未知";
  if (n >= 1_000_000) return Math.round(n / 100_000) / 10 + "M";
  if (n >= 1000) return Math.round(n / 1000) + "K";
  return String(n);
}

const UNKNOWN_HINT = "上游模型目录未提供该字段";
const workLevels: ReasoningEffort[] = ["low", "medium", "high", "xhigh", "max"];

function workLabel(level: ReasoningEffort) {
  return level === "xhigh" ? "极高" : level === "max" ? "最高" : effortLabel(level);
}

function WorkEfforts({ levels }: { levels: ModelInfo["supportedEfforts"] }) {
  if (!levels?.length) return <>—</>;
  const label = levels.map(workLabel).join("、");
  if (levels.some(level => !workLevels.includes(level))) return <>{label}</>;
  return (
    <span className="work-levels" title={label}>
      <span className="sr-only">{label}</span>
      {workLevels.map(level => <span key={level} aria-hidden="true" data-supported={levels.includes(level)}>
        {levels.includes(level) ? workLabel(level) : "–"}
      </span>)}
    </span>
  );
}

function contextHint(model: ModelInfo) {
  const from = { catalog: "上游目录", workbuddy: "WorkBuddy 本机目录", reference: "WorkBuddy 内置参考值", doubao: "豆包工作模型目录" };
  const lines = [model.contextWindow
    ? `输入上限 ${model.contextWindow.toLocaleString("zh-CN")} tokens · ${from[model.contextSource]}`
    : UNKNOWN_HINT];
  if (model.supportedEfforts) {
    const levels = model.supportedEfforts.map(level =>
      model.provider === "doubao" ? workLabel(level) :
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

  const checkedCount = visible.filter(m => selected.has(m.clientId)).length;
  const showEfforts = filter === "doubao" || (models.length > 0 && models.every(m => m.provider === "doubao"));

  function update(rows: ModelInfo[], checked: boolean) {
    if (!onChange || saving || !rows.length) return;
    const next = new Set(selected);
    for (const m of rows) {
      if (checked) next.add(m.clientId);
      else next.delete(m.clientId);
    }
    const changed = new Set(rows.map(m => m.provider));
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
          <div role="group" className="choice-group" aria-label="筛选供应商">
            {["", ...providers.map(p => p.id)].map(id => (
              <button key={id} className="button" type="button" aria-pressed={filter === id}
                onClick={() => setFilter(id)}>
                {id ? providerLabel(id) : "全部"}
              </button>
            ))}
          </div>
        ) : (
          <div className="section-actions">
            <h2>模型</h2>
            <span className="muted">{showEfforts ? `已选 ${selected.size} / ${models.length}` : `${models.length} 个`}</span>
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
      <div className="model-list">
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
                      <input type="checkbox" aria-label="全选当前结果" title="仅更改当前筛选结果"
                        disabled={saving} checked={checkedCount === visible.length}
                        ref={el => { if (el) el.indeterminate = checkedCount > 0 && checkedCount < visible.length; }}
                        onChange={event => update(visible, event.target.checked)} />
                    )}
                    模型名称
                  </label>
                </th>
                {showEfforts ? <th className="work-efforts" scope="col">推理强度</th> : <>
                <th scope="col" aria-sort={sort}>
                  <button type="button" className="context-sort" title="按上下文大小排序"
                    onClick={() => setSort(sort === "none" ? "descending" : sort === "descending" ? "ascending" : "none")}>
                    上下文<SortIcon size={12} aria-hidden="true" />
                  </button>
                </th>
                <th scope="col">最大输出</th>
                </>}
                <th scope="col">操作</th>
              </tr>
            </thead>
            <tbody>
              {visible.map((model) => {
                const id = model.clientId;
                const result = probes[id];
                const testingRow = testing === id;
                const disabled = !inTauri() ? "浏览器预览不发送请求" : !running ? "请先启动转接服务"
                  : !byProvider.get(model.provider)?.enabled ? "请先启用供应商" : "";
                return (
                  <tr key={id} data-provider={model.provider}>
                    <td>
                      <label className="model-label" title={id}>
                        {onChange && (
                          <input type="checkbox" checked={selected.has(id)} disabled={saving}
                            aria-label={"选用 " + id} onChange={event => update([model], event.target.checked)} />
                        )}
                        <span className="model-text">
                          <span className="model-name">
                            <span>{model.display}</span>
                            <span className="model-provider">（{providerLabel(model.provider)}）</span>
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
                    {showEfforts ? <td className="work-efforts">
                      <WorkEfforts levels={model.supportedEfforts} />
                    </td> : <>
                    <td title={contextHint(model)} className={model.contextWindow && model.contextWindow >= 1_000_000 ? "long-context" : undefined}>
                      {compact(model.contextWindow)}
                    </td>
                    <td title={model.maxOutputTokens ? model.maxOutputTokens.toLocaleString("zh-CN") + " tokens" : UNKNOWN_HINT}>
                      {compact(model.maxOutputTokens)}
                    </td>
                    </>}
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
