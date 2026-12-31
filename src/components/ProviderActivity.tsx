import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import { inTauri, relayActivity, type RelayStats, type ActiveRequest } from "../bindings";
import { providerLabel } from "./icons";
import { ParticleLink } from "./ParticleLink";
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

const Directories = createContext<Completions>({ trae: 0, workbuddy: 0 });
export function useDirectoryChanges() {
  return useContext(Directories);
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
  const traeDirectory = requests?.stats.trae?.directory ?? 0;
  const wbDirectory = requests?.stats.workbuddy?.directory ?? 0;
  const directories = useMemo(() => ({ trae: traeDirectory, workbuddy: wbDirectory }), [traeDirectory, wbDirectory]);
  const switches = useMemo(() => ({ trae: traeSwitches, workbuddy: wbSwitches }), [traeSwitches, wbSwitches]);
  const counts = useMemo(() => ({ trae, workbuddy }), [trae, workbuddy]);
  return (
    <Completed.Provider value={ready && requests ? counts : null}>
      <Switches.Provider value={switches}>
        <Directories.Provider value={directories}>
          <Feed.Provider value={requests}>{children}</Feed.Provider>
        </Directories.Provider>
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
        {!live && <><b>{providerLabel(provider)}</b><span>{request.source}</span></>}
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
  const current = active.find(r => r.streaming) ?? active.find(r => r.queue_since_ms != null) ?? active[0] ?? stats?.last;
  const effort = current?.effort;
  const available = !offline && running && enabled && connected !== false && !unavailable;
  const flow = !active.length ? (available ? "idle" : "offline")
    : current?.streaming ? "output" : current?.queue_since_ms != null ? "queued" : "waiting";
  return (
    <div className="provider-traffic" data-provider={provider} data-phase={phase} role="status">
      <div className="traffic-head">
        <button type="button" className="interaction-open" onClick={onDetails}
          aria-label="查看轨迹"><span>轨迹 ›</span></button>
        <ParticleLink provider={provider} source={active.length ? current?.source : undefined} flow={flow} />
        <div className="traffic-summary">
          <strong>
            {active.length ? label : idle}
            {active.length === 1 && effort && <span title={effort}>思考深度 · {effortLabel(effort)}</span>}
            {active.length > 1 && <span>共 {active.length} 个请求</span>}
          </strong>
          {active.length > 0 && (
            <div className="traffic-model" title={active.map(r => r.model + (r.effort ? " · " + effortLabel(r.effort) : "")).join("\n")}>
              <code>{current?.model}</code>
              {names.size > 1 && <span>等 {names.size} 个模型</span>}
            </div>
          )}
        </div>
      </div>
      {active.length > 1 && active.some(r => r.source !== current?.source || r.streaming !== current.streaming) && (
        <div className="traffic-peers">
          {[...new Set(active.map(r => r.streaming
            ? providerLabel(provider) + " → " + r.source
            : r.source + " → " + providerLabel(provider)))].map(route => <span key={route}>{route}</span>)}
        </div>
      )}
      {current && <TrafficDetails request={current} provider={provider} live={!!active.length} stats={stats} />}
    </div>
  );
}
