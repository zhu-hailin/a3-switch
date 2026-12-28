import { useEffect, useMemo, useState } from "react";
import { ArrowLeft, Trash2 } from "lucide-react";
import { interactionClear, interactionList, type InteractionRow } from "../bindings";
import { providerLabel } from "./icons";
import { Trajectory } from "./Trajectory";
import "./interactions.css";

/** Provider trajectory view: one local, unlimited ledger and timeline. */
export function Interactions({ provider, onBack }: { provider: string; onBack: () => void }) {
  const [rows, setRows] = useState<InteractionRow[]>([]);
  const [epoch, refresh] = useState(0);
  const [clearError, setClearError] = useState(false);
  useEffect(() => {
    let live = true;
    let timer: number;
    async function poll() {
      try {
        const next = await interactionList(provider);
        if (live) setRows(next);
      } catch {
        // Keep the previous snapshot; the trajectory view reports its own errors.
      }
      if (live) timer = window.setTimeout(poll, 300);
    }
    void poll();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [provider, epoch]);
  // Finished rows and phase/queue transitions refresh the trajectory. Plain
  // streaming tokens do not, so generating replies never re-fetch per token.
  const stamp = useMemo(
    () => rows.map((row) => {
      if (row.done) return `${row.id}:${row.revision}`;
      if (row.phase === "上游排队") return `${row.id}:q:${row.revision}`;
      return `${row.id}:live:${row.phase}`;
    }).join(","),
    [rows]
  );
  return (
    <section className="ix" data-provider={provider}>
      <header>
        <button aria-label="返回供应商" onClick={onBack}>
          <ArrowLeft size={19} />
        </button>
        <h1>{providerLabel(provider)} · 轨迹</h1>
        <div className="ix-head-actions">
          <button
            title="清空该供应商已保存的轨迹，保留进行中的请求"
            disabled={!rows.some((row) => row.done)}
            onClick={async () => {
              try {
                await interactionClear(provider);
                setClearError(false);
                setRows([]);
                refresh((value) => value + 1);
              } catch {
                setClearError(true);
              }
            }}
          >
            <Trash2 size={14} />
            清空记录
          </button>
        </div>
      </header>
      {clearError && <p className="ix-error">清空失败，请重试</p>}
      <Trajectory provider={provider} stamp={stamp} />
    </section>
  );
}
