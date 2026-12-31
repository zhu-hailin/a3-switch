import { useFeedback } from "./Feedback";
import { useEffect, useState } from "react";
import { ArrowLeft, Trash2 } from "lucide-react";
import { interactionClear, interactionState } from "../bindings";
import { providerLabel } from "./icons";
import { Trajectory } from "./Trajectory";
import "./interactions.css";

/** Provider trajectory view: one local, unlimited ledger and timeline. */
export function Interactions({ provider, onBack }: { provider: string; onBack: () => void }) {
  const [state, setState] = useState({ revision: 0, hasCompleted: false });
  const [epoch, refresh] = useState(0);
  const { notify } = useFeedback();
  useEffect(() => {
    let live = true;
    let timer: number;
    let pending = false;
    async function poll() {
      if (pending || document.hidden) return;
      pending = true;
      try {
        const next = await interactionState(provider);
        if (live) setState(prev =>
          prev.revision === next.revision && prev.hasCompleted === next.hasCompleted ? prev : next
        );
      } catch {
        // Keep the previous snapshot; the trajectory view reports its own errors.
      }
      pending = false;
      if (live && !document.hidden) timer = window.setTimeout(poll, 300);
    }
    const resume = () => {
      clearTimeout(timer);
      void poll();
    };
    document.addEventListener("visibilitychange", resume);
    void poll();
    return () => {
      document.removeEventListener("visibilitychange", resume);
      live = false;
      clearTimeout(timer);
    };
  }, [provider, epoch]);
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
            disabled={!state.hasCompleted}
            onClick={async () => {
              try {
                await interactionClear(provider);
                setState(prev => ({ ...prev, hasCompleted: false }));
                refresh((value) => value + 1);
              } catch {
                notify("error", "清空记录失败", "请稍后重试。");
              }
            }}
          >
            <Trash2 size={14} />
            清空记录
          </button>
        </div>
      </header>
      <Trajectory provider={provider} stamp={state.revision} />
    </section>
  );
}
