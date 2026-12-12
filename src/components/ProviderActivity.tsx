import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { inTauri, relayActivity, type ActiveRequest } from "../bindings";
import { providerLabel } from "./icons";
import { effortLabel } from "./effort";
import "./activity.css";

const Feed = createContext<ActiveRequest[] | null>([]);

/** One outstanding IPC call waits for a revision, including when the tray is idle. */
export function ActivityFeed({ children }: { children: ReactNode }) {
  const [requests, setRequests] = useState<ActiveRequest[] | null>([]);
  useEffect(() => {
    if (!inTauri()) return;
    let live = true;
    let revision: number | null = null;
    async function follow() {
      while (live) {
        try {
          const snapshot = await relayActivity(revision);
          if (!live) return;
          revision = snapshot.revision;
          setRequests(snapshot.requests);
        } catch {
          if (live) setRequests(null);
          return;
        }
      }
    }
    void follow();
    return () => { live = false; };
  }, []);
  return <Feed.Provider value={requests}>{children}</Feed.Provider>;
}

function useActivity(provider: string) {
  const requests = useContext(Feed);
  const active = requests?.filter((r) => r.provider === provider) ?? [];
  const output = active.filter((r) => r.streaming).length;
  const phase = output ? "output" : active.length ? "waiting" : "idle";
  const label = output
    ? (output === active.length ? "正在输出" : `输出 ${output} · 等待 ${active.length - output}`)
    : "等待响应";
  return { active, phase, label, offline: requests === null };
}

export function ActivitySignal({ provider }: { provider: string }) {
  const { active, phase, label } = useActivity(provider);
  if (!active.length) return null;
  return (
    <span className="traffic-signal" data-provider={provider} data-phase={phase}
      role="img" aria-label={`${active.length} 个请求，${label}`}>
      <i /><i /><i /><i />
    </span>
  );
}

/** A terminal, packets and a tiny machine on a shared two-pixel grid. */
function PixelLink() {
  return (
    <svg className="pixel-link" viewBox="0 0 100 24" fill="currentColor"
      aria-hidden="true" shapeRendering="crispEdges">
      <path opacity=".16" d="M0 21h25v1H0zM73 21h25v1H73zM27 19h2v1h-2zM69 19h3v1h-3z" />
      <path d="M3 4h17v1h1v12h-1v1h-6v2h3v1H6v-1h3v-2H3v-1H2V5h1z" />
      <path className="pixel-inset" d="M4 6h15v9H4z" />
      <path d="M6 9h1v1h1v1H7v1H6v-1h1v-1H6z" />
      <path className="pixel-caret" d="M9 11h3v1H9z" />
      <path className="pixel-inset" d="M17 16h2v1h-2z" />
      <path opacity=".34" stroke="currentColor" strokeDasharray="2 3" d="M25 11.5h48" />
      <g className="pixel-flight">
        <path opacity=".3" d="M26 11h2v1h-2z" />
        <path opacity=".6" d="M29 10h2v3h-2z" />
        <path d="M32 9h4v1h1v3h-1v1h-4v-1h-1v-3h1z" />
      </g>
      <g className="pixel-bot">
        <path d="M85 3h3v2h-1v2h5v1h2v2h2v5h-2v1h-2v1H81v-1h-2v-1h-2v-5h2V8h2V7h5V5h-1z" />
        <path className="pixel-inset" d="M82 9h9v1h1v4h-1v1h-9v-1h-1v-4h1z" />
        <path className="pixel-awake" d="M83 11h2v2h-2zM88 11h2v2h-2z" />
        <path className="pixel-sleep" d="M83 12h2v1h-2zM88 12h2v1h-2z" />
        <path d="M82 17h9v2h-9zM81 19h3v2h-4v-1h1zM89 19h3v1h1v1h-4z" />
        <path className="pixel-inset" d="M85 17h3v1h-3z" />
        <path className="pixel-aerial" d="M85 2h3v2h-3z" />
      </g>
      <path className="pixel-stars" d="M74 3h1v1h1v1h-1v1h-1V5h-1V4h1zM96 5h2v2h-2zM68 15h2v2h-2z" />
    </svg>
  );
}

type Props = { provider: string; enabled: boolean; running: boolean; connected: boolean };

export function ProviderActivity({ provider, enabled, running, connected }: Props) {
  const { active, phase, label, offline } = useActivity(provider);
  const idle = offline ? "请求状态暂不可用" : !running ? "转接服务已停止"
    : !enabled ? "供应商已停用" : !connected ? "账号未接入" : "当前空闲";
  const names = [...new Set(active.map((r) => r.model))];
  const effort = active[0]?.effort;
  return (
    <div className="provider-traffic" data-provider={provider} data-phase={phase} role="status">
      <PixelLink />
      <div className="traffic-summary">
        <strong>
          {active.length ? label : idle}
          {active.length === 1 && effort && <span title={effort}>思考深度 · {effortLabel(effort)}</span>}
          {active.length > 1 && <span>共 {active.length} 个请求</span>}
        </strong>
        {active.length > 0 && (
          <div className="traffic-model" title={active.map(r => r.model + (r.effort ? " · " + effortLabel(r.effort) : "")).join("\n")}>
            <code>{names[0]}</code>
            <span>（{providerLabel(provider)}）{names.length > 1 ? `等 ${names.length} 个模型` : ""}</span>
          </div>
        )}
      </div>
    </div>
  );
}
