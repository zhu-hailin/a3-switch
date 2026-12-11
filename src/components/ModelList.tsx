import { memo, useMemo, useState } from "react";
import { Search } from "lucide-react";
import type { ModelInfo } from "../bindings";

/** A dash reads as "we lost the value"; these cells are genuinely unpublished. */
function compact(n: number | null) {
  if (!n) return "未知";
  if (n >= 1_000_000) return Math.round(n / 100_000) / 10 + "M";
  if (n >= 1000) return Math.round(n / 1000) + "K";
  return String(n);
}

const UNKNOWN_HINT = "上游模型目录未提供该字段，不影响调用";

type Props = {
  models: ModelInfo[];
  /** Empty means "every model this account exposes" (the Rust default). */
  selectedIds: string[];
  onSelect: (ids: string[]) => void;
  disabled?: boolean;
  /** Shown in parentheses after each model so the owner is always visible. */
  provider?: string;
};

/**
 * Model picker shared by the settings page.
 *
 * Rows are keyed by model id and the component is memoised so a status or
 * credential refresh elsewhere in the tree does not rebuild the table — the
 * list only re-renders when the model set or the selection actually changes.
 */
export const ModelList = memo(function ModelList({
  models,
  selectedIds,
  onSelect,
  disabled,
  provider,
}: Props) {
  const [query, setQuery] = useState("");

  const allIds = useMemo(() => models.map((model) => model.id), [models]);
  const selected = useMemo(
    () => new Set(selectedIds.length ? selectedIds : allIds),
    [selectedIds, allIds]
  );

  const needle = query.trim().toLowerCase();
  const visible = useMemo(() => {
    if (!needle) return models;
    return models.filter(
      (model) =>
        model.id.toLowerCase().includes(needle) ||
        model.display.toLowerCase().includes(needle)
    );
  }, [models, needle]);

  function toggle(id: string) {
    const next = new Set(selected);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    onSelect(allIds.filter((candidate) => next.has(candidate)));
  }

  return (
    <>
      <div className="section-heading">
        <div className="section-actions">
          <h2>模型</h2>
          {models.length > 0 && (
            <span className="muted">
              已选 {selected.size} / {models.length}
            </span>
          )}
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
          <p className="empty">
            {needle ? "没有匹配的模型。" : "暂无可用模型。"}
          </p>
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
                        disabled={disabled}
                        aria-label={"选用 " + model.display}
                        onChange={() => toggle(model.id)}
                      />
                      <span className="model-text">
                        <span className="model-name">
                          {model.display}
                          {provider && (
                            <span className="model-provider">（{provider}）</span>
                          )}
                        </span>
                        {model.id !== model.display && (
                          <code className="model-id">{model.id}</code>
                        )}
                      </span>
                    </label>
                  </td>
                  <td>
                    <span title={model.contextWindow ? undefined : UNKNOWN_HINT}>
                      {compact(model.contextWindow)}
                    </span>
                  </td>
                  <td>
                    <span title={model.maxOutputTokens ? undefined : UNKNOWN_HINT}>
                      {compact(model.maxOutputTokens)}
                    </span>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </>
  );
});
