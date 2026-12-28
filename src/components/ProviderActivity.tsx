import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import { inTauri, relayActivity, type RelayStats, type ActiveRequest } from "../bindings";
import { providerLabel } from "./icons";
import { effortLabel } from "./effort";
import "./activity.css";

type FeedState = { requests: ActiveRequest[]; stats: Record<string, RelayStats> };
const empty: FeedState = { requests: [], stats: {} };
const Feed = createContext<FeedState | null>(empty);

// Keep balance consumers independent of per-fragment activity updates.
type Completions = { trae: number; workbuddy: number };
const Switches = createContext<Completions>({ trae: 0, workbuddy: 0 });
export function useAccountSwitches() {
  return useContext(Switches);
}

const Completed = createContext<Completions | null>(null);

export function useCompletedRequests(provider: keyof Completions) {
  return useContext(Completed)?.[provider];
}

/** One outstanding IPC call waits for a revision, including when the tray is idle. */
export function ActivityFeed({ children }: { children: ReactNode }) {
  const [requests, setRequests] = useState<FeedState | null>(empty);
  const [ready, setReady] = useState(false);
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
          setRequests(snapshot);
          setReady(true);
        } catch {
          if (live) setRequests(null);
          return;
        }
      }
    }
    void follow();
    return () => { live = false; };
  }, []);
  const trae = requests?.stats.trae?.success ?? 0;
  const workbuddy = requests?.stats.workbuddy?.success ?? 0;
  const traeSwitches = requests?.stats.trae?.switches ?? 0;
  const wbSwitches = requests?.stats.workbuddy?.switches ?? 0;
  const switches = useMemo(() => ({ trae: traeSwitches, workbuddy: wbSwitches }), [traeSwitches, wbSwitches]);
  const counts = useMemo(() => ({ trae, workbuddy }), [trae, workbuddy]);
  return (
    <Completed.Provider value={ready && requests ? counts : null}>
      <Switches.Provider value={switches}>
        <Feed.Provider value={requests}>{children}</Feed.Provider>
      </Switches.Provider>
    </Completed.Provider>
  );
}

function useActivity(provider: string) {
  const feed = useContext(Feed);
  const requests = feed?.requests;
  const active = requests?.filter((r) => r.provider === provider) ?? [];
  const output = active.filter((r) => r.streaming).length;
  const queued = active.filter((r) => r.queue_since_ms != null);
  const phase = output ? "output" : active.length ? "waiting" : "idle";
  const label = output
    ? (output === active.length ? "正在输出" : `输出 ${output} · 等待 ${active.length - output}`)
    : queued.length
      ? (queued.length === 1 && queued[0].queue_position != null
        ? `上游排队中（第 ${queued[0].queue_position} 位）`
        : "上游排队中")
      : "等待响应";
  return { active, phase, label, offline: !feed, stats: feed?.stats[provider] };
}

export function ActivitySignal({ provider }: { provider: string }) {
  const { active, phase, label } = useActivity(provider);
  if (!active.length) return null;
  return (
    <span className="traffic-signal" data-provider={provider} data-phase={phase}
      role="img" aria-label={`${active.length} 个请求，${label}`}>
      <i />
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
        <g className="pixel-packet">
          <path opacity=".3" d="M26 11h2v1h-2z" />
          <path opacity=".6" d="M29 10h2v3h-2z" />
          <path d="M32 9h4v1h1v3h-1v1h-4v-1h-1v-3h1z" />
        </g>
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

type Props = { onDetails: () => void; provider: string; enabled: boolean; running: boolean; connected?: boolean; unavailable?: string };

function TrafficDetails({ request, live, stats, provider }: {
  request: ActiveRequest; live: boolean; stats?: RelayStats; provider: string;
}) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!live) return;
    const timer = window.setInterval(() => setNow(Date.now()), 500);
    return () => window.clearInterval(timer);
  }, [live]);
  const ms = live ? Math.max(request.elapsed, now - request.started) : request.elapsed;
  const rate = ms >= 500 && request.tokens ? (request.tokens * 1000 / ms).toFixed(1) : null;
  const approx = request.estimated ? "≈" : "";
  const queueMs = live && request.queue_since_ms != null
    ? Math.max(0, now - request.started - request.queue_since_ms)
    : null;
  return (
    <div className="traffic-details">
      <div>
        <b>{providerLabel(provider)}</b>
        <span>{request.source}</span>
        <time>{live ? "开始" : "上次请求"} {new Date(request.started).toLocaleTimeString("zh-CN", { hour12: false })}</time>
        {!live && <code>{request.model}</code>}
      </div>
      <div>
        <span>耗时 {(ms / 1000).toFixed(1)} s</span>
        {request.first_ms != null && <span>首个输出 {(request.first_ms / 1000).toFixed(2)} s</span>}
        <span title="生成时按内容估算，完成后优先使用上游用量">{approx}{request.tokens.toLocaleString()} Token</span>
        {rate && <span title="含等待时间的平均速度">{approx}{rate} Token/s</span>}
        <span className="traffic-count" title="本次运行期间已结束的对话请求">成功 {stats?.success ?? 0} · 失败 {stats?.failed ?? 0}</span>
      </div>
      {queueMs != null && (
        <div className="traffic-queue">
          <span>
            上游排队中{request.queue_position != null ? ` · 当前第 ${request.queue_position} 位` : ""}
            {` · 已等待 ${(queueMs / 1000).toFixed(1)} s`}（上游负载排队，出队后继续生成）
          </span>
        </div>
      )}
      {stats?.error && <p>最近错误 · {stats.error}</p>}
    </div>
  );
}

export function ProviderActivity({ onDetails, provider, enabled, running, connected, unavailable }: Props) {
  const { active, phase, label, offline, stats } = useActivity(provider);
  const idle = offline ? "请求状态暂不可用" : !running ? "转接服务已停止"
    : !enabled ? "供应商已停用" : unavailable || (connected === false ? "账号未接入" : "当前空闲");
  const names = new Set(active.map((r) => r.model));
  const effort = active[0]?.effort;
  const current = active.find(r => r.streaming) ?? active.find(r => r.queue_since_ms != null) ?? active[0] ?? stats?.last;
  return (
    <div className="provider-traffic" data-provider={provider} data-phase={phase} role="status">
      <div className="traffic-head">
        <button type="button" className="interaction-open" onClick={onDetails}
          aria-label="查看轨迹"><span>轨迹 ›</span></button>
        <PixelLink />
        <div className="traffic-summary">
          <strong>
            {active.length ? label : idle}
            {active.length === 1 && effort && <span title={effort}>思考深度 · {effortLabel(effort)}</span>}
            {active.length > 1 && <span>共 {active.length} 个请求</span>}
          </strong>
          {active.length > 0 && (
            <div className="traffic-model" title={active.map(r => r.model + (r.effort ? " · " + effortLabel(r.effort) : "")).join("\n")}>
              <code>{current?.model}</code>
              <span>（{providerLabel(provider)}）{names.size > 1 ? `等 ${names.size} 个模型` : ""}</span>
            </div>
          )}
        </div>
      </div>
      {current && <TrafficDetails request={current} provider={provider} live={!!active.length} stats={stats} />}
    </div>
  );
}
