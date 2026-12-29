import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, ChevronRight, Clock, Copy, Search, X } from "lucide-react";
import {
  inTauri,
  interactionDetail,
  trajectoryGet,
  type Interaction,
  type TrajectoryCell,
  type TrajectoryTurn,
  type TrajectoryView,
} from "../bindings";
import "./trajectory.css";

const KIND_LABEL: Record<TrajectoryCell["kind"], string> = {
  user: "用户",
  context: "上下文",
  message: "助手",
  tool: "工具",
};

const EMPTY_TURNS: TrajectoryTurn[] = [];
const FOLLOW_THRESHOLD = 24;

function pad(value: number, width = 2) {
  return String(value).padStart(width, "0");
}

function formatTime(timestamp: number) {
  const date = new Date(timestamp);
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(
    date.getMinutes(),
  )}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`;
}

function formatDuration(ms: number) {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(ms < 10000 ? 2 : 1)} s`;
}

function laneFor(kind: TrajectoryCell["kind"]) {
  if (kind === "tool") return 2;
  if (kind === "message") return 1;
  return 0;
}

function cellTooltip(cell: TrajectoryCell) {
  const parts = [
    `${KIND_LABEL[cell.kind]}${cell.title ? " · " + cell.title : ""}`,
    formatTime(cell.startedAt),
  ];
  if (cell.durationMs != null) parts.push(formatDuration(cell.durationMs));
  if (cell.inputTokens != null) parts.push(`输入 ${cell.inputTokens.toLocaleString("zh-CN")} Token`);
  if (cell.outputTokens != null) {
    parts.push(`输出 ${cell.exact ? "" : "≈"}${cell.outputTokens.toLocaleString("zh-CN")} Token`);
  }
  if (cell.text) parts.push(cell.text.slice(0, 140));
  return parts.join("\n");
}

function rowMeta(cell: TrajectoryCell) {
  const pieces = [formatTime(cell.startedAt)];
  if (cell.durationMs != null) pieces.push(formatDuration(cell.durationMs));
  if (cell.inputTokens != null) pieces.push(`输入 ${cell.inputTokens.toLocaleString("zh-CN")} Token`);
  if (cell.outputTokens != null) {
    pieces.push(`输出 ${cell.exact ? "" : "≈"}${cell.outputTokens.toLocaleString("zh-CN")} Token`);
  }
  return pieces.join(" · ");
}

type TimelineSpan = {
  cell: TrajectoryCell;
  left: number;
  width: number;
  lane: number;
};

function deriveTimeline(turns: TrajectoryTurn[], durationMode: boolean) {
  const cells = turns.flatMap((turn) => turn.cells);
  if (!cells.length) return null;
  if (!durationMode) {
    const spans: TimelineSpan[] = [];
    const boundaries: number[] = [];
    let position = 0;
    for (const turn of turns) {
      if (!turn.cells.length) continue;
      boundaries.push((position / cells.length) * 100);
      for (const cell of turn.cells) {
        spans.push({
          cell,
          left: (position / cells.length) * 100,
          width: 100 / cells.length,
          lane: laneFor(cell.kind),
        });
        position += 1;
      }
    }
    return { spans, boundaries };
  }
  const raw = cells.map((cell) => {
    const start = cell.startedAt;
    const end = start + Math.max(0, cell.durationMs ?? 0);
    return { cell, start, end, lane: laneFor(cell.kind) };
  });
  const sorted = [...raw].sort((left, right) => left.start - right.start || left.end - right.end);
  let removed = 0;
  let coveredUntil: number | null = null;
  const offsets = new Map<number, number>();
  for (const span of sorted) {
    if (coveredUntil !== null && span.start > coveredUntil) {
      removed += span.start - coveredUntil;
    }
    offsets.set(span.cell.index, removed);
    coveredUntil = coveredUntil === null ? span.end : Math.max(coveredUntil, span.end);
  }
  const projected = raw.map((span) => {
    const offset = offsets.get(span.cell.index) ?? 0;
    return { ...span, start: span.start - offset, end: span.end - offset };
  });
  let domainStart = Math.min(...projected.map((span) => span.start));
  let domainEnd = Math.max(...projected.map((span) => span.end));
  if (!Number.isFinite(domainStart) || !Number.isFinite(domainEnd)) return null;
  if (domainEnd <= domainStart) domainEnd = domainStart + 1;
  const total = domainEnd - domainStart;
  const byIndex = new Map(projected.map((span) => [span.cell.index, span]));
  const spans: TimelineSpan[] = raw.map((span) => {
    const projectedSpan = byIndex.get(span.cell.index)!;
    return {
      cell: span.cell,
      left: ((projectedSpan.start - domainStart) / total) * 100,
      width: ((projectedSpan.end - projectedSpan.start) / total) * 100,
      lane: span.lane,
    };
  });
  const boundaries: number[] = [];
  for (const turn of turns) {
    const first = turn.cells[0];
    const projectedFirst = first ? byIndex.get(first.index) : undefined;
    if (projectedFirst) {
      boundaries.push(((projectedFirst.start - domainStart) / total) * 100);
    }
  }
  return { spans, boundaries };
}

const TimelineSpan = memo(function TimelineSpan({
  span,
  selected,
  matched,
  onSelect,
}: {
  span: TimelineSpan;
  selected: boolean;
  matched: boolean | undefined;
  onSelect: (cell: TrajectoryCell) => void;
}) {
  return (
    <button
      type="button"
      className="traj-span"
      data-kind={span.cell.kind}
      data-error={span.cell.isError || undefined}
      data-selected={selected ? "true" : undefined}
      data-match={matched === undefined ? undefined : matched ? "true" : "false"}
      style={{
        left: `${span.left}%`,
        width: span.width > 0 ? `max(2px, calc(${span.width}% - 2px))` : "2px",
        top: `${7 + span.lane * 14}px`,
      }}
      title={cellTooltip(span.cell)}
      aria-label={`${KIND_LABEL[span.cell.kind]}：${span.cell.text.slice(0, 80)}`}
      onClick={() => onSelect(span.cell)}
    />
  );
});

function TrajectoryTimeline({
  turns,
  durationMode,
  selectedIndex,
  searchMatches,
  onSelect,
  hasOlder,
  loadingOlder,
  onLoadEarlier,
}: {
  turns: TrajectoryTurn[];
  durationMode: boolean;
  selectedIndex: number | null;
  searchMatches: ReadonlySet<number> | null;
  onSelect: (cell: TrajectoryCell) => void;
  hasOlder: boolean;
  loadingOlder: boolean;
  onLoadEarlier: () => void;
}) {
  const hoverRef = useRef<HTMLSpanElement | null>(null);
  const geometry = useMemo(() => deriveTimeline(turns, durationMode), [turns, durationMode]);
  return (
    <div className="traj-timeline">
      <div className="traj-lane-labels" aria-hidden="true">
        <span>输入</span>
        <span>模型</span>
        <span>工具</span>
      </div>
      <div
        className="traj-track"
        onPointerMove={(event) => {
          const line = hoverRef.current;
          if (!line) return;
          const rect = event.currentTarget.getBoundingClientRect();
          const fraction = (event.clientX - rect.left) / Math.max(1, rect.width);
          const left = Math.min(1, Math.max(0, fraction)) * 100;
          line.style.left = `${left}%`;
          line.style.opacity = "1";
        }}
        onPointerLeave={() => {
          if (hoverRef.current) hoverRef.current.style.opacity = "0";
        }}
      >
        {geometry ? (
          <>
            {geometry.boundaries.map((left, index) => (
              <span key={index} className="traj-boundary" style={{ left: `${left}%` }} aria-hidden="true" />
            ))}
            {geometry.spans.map((span) => (
              <TimelineSpan
                key={span.cell.index}
                span={span}
                selected={selectedIndex === span.cell.index}
                matched={searchMatches ? searchMatches.has(span.cell.index) : undefined}
                onSelect={onSelect}
              />
            ))}
            {hasOlder && (
              <button
                type="button"
                className="traj-earlier"
                disabled={loadingOlder}
                title={loadingOlder ? "正在加载更早记录…" : "加载更早记录"}
                aria-label={loadingOlder ? "正在加载更早记录" : "加载更早记录"}
                onClick={onLoadEarlier}
              >
                …
              </button>
            )}
            <span ref={hoverRef} className="traj-hover-line" aria-hidden="true" />
          </>
        ) : (
          <span className="traj-timeline-empty">暂无轨迹</span>
        )}
      </div>
    </div>
  );
}

function CopyButton({ value }: { value: string }) {
  const [copied, setCopied] = useState("");
  return (
    <button
      type="button"
      className="traj-copy"
      disabled={!value}
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(value);
          setCopied("已复制");
        } catch {
          setCopied("复制失败");
        }
      }}
    >
      <Copy size={12} aria-hidden="true" />
      {copied || "复制"}
    </button>
  );
}

function ExtractSection({ title, value }: { title: string; value: string }) {
  return (
    <section className="traj-section">
      <div className="traj-section-head">
        <span>{title}</span>
        <CopyButton value={value} />
      </div>
      <pre className="traj-pre">{value || "（空）"}</pre>
    </section>
  );
}

export function CacheStats({ detail }: { detail: Interaction }) {
  const { input, cache_read: read, cache_write: write } = detail;
  const unknown = detail.cache_unknown === true;
  const reported = (value: number | null | undefined) => (unknown ? "上游未上报" : (value?.toLocaleString("zh-CN") ?? "—"));
  const rate = !unknown && input != null && input > 0 && read != null && read + (write ?? 0) <= input
    ? (read / input).toLocaleString("zh-CN", { style: "percent", maximumFractionDigits: 1 })
    : null;
  return (
    <>
      <div>
        <dt>缓存读取 Token</dt>
        <dd>{reported(read)}</dd>
      </div>
      <div>
        <dt>缓存写入 Token</dt>
        <dd>{reported(write)}</dd>
      </div>
      {detail.credit != null && (
        <div>
          <dt>本次消耗</dt>
          <dd>{detail.credit.toLocaleString("zh-CN", { maximumFractionDigits: 6 })} 积分</dd>
        </div>
      )}
      <div className="traj-cache-rate">
        <dt>缓存命中率</dt>
        <dd>
          {rate ?? (unknown ? "上游未上报" : "—")}
          {rate && read === 0 && detail.row.provider === "trae" && "（Trae 上报）"}
          {rate && <progress aria-label="缓存命中率" max={input!} value={read!} />}
        </dd>
      </div>
    </>
  );
}

function RecordInspector({
  provider,
  cell,
  onClose,
}: {
  provider: string;
  cell: TrajectoryCell;
  onClose: () => void;
}) {
  const [detail, setDetail] = useState<Interaction | null>(null);
  const [resultDetail, setResultDetail] = useState<Interaction | null>(null);
  const [loading, setLoading] = useState(false);
  useEffect(() => {
    let live = true;
    if (!inTauri() || cell.kind === "context") {
      setLoading(false);
      return;
    }
    setLoading(true);
    const tasks: Promise<void>[] = [
      interactionDetail(provider, cell.request)
        .then((next) => {
          if (live) setDetail(next);
        })
        .catch(() => undefined),
    ];
    if (
      cell.kind === "tool" &&
      cell.resultRequest != null &&
      cell.resultRequest !== cell.request
    ) {
      tasks.push(
        interactionDetail(provider, cell.resultRequest)
          .then((next) => {
            if (live) setResultDetail(next);
          })
          .catch(() => undefined),
      );
    }
    void Promise.all(tasks).finally(() => {
      if (live) setLoading(false);
    });
    return () => {
      live = false;
    };
  }, [
    provider,
    cell.kind,
    cell.request,
    cell.part,
    cell.resultRequest,
    cell.resultPart,
    cell.running,
    cell.text,
  ]);

  let bodyTitle = "内容";
  let body = "";
  let secondTitle: string | null = null;
  let secondBody = "";
  let note = "";
  if (cell.kind === "context") {
    bodyTitle = "上下文";
    body = cell.text;
  } else if (cell.kind === "user") {
    bodyTitle = "用户输入";
    const part = detail && cell.part != null ? detail.parts[cell.part] : null;
    body = part?.text ?? cell.text;
    if (part?.clipped) note = "记录较长，已在本地截断。";
  } else if (cell.kind === "message") {
    bodyTitle = "助手输出";
    const text = detail
      ? detail.parts
          .filter((part) => part.kind === "text")
          .map((part) => part.text)
          .join("\n")
      : "";
    // Queue status belongs in the note/meta rows, never in the copyable
    // assistant output body.
    body = detail?.queue_since_ms != null ? text : text || cell.text;
    if (detail?.row.error && text) note = detail.row.error;
    if (detail?.queue_since_ms != null) note = cell.text;
  } else if (cell.kind === "tool") {
    const callPart =
      detail && cell.part != null ? detail.parts[cell.part] : undefined;
    const resultSource =
      cell.resultRequest == null
        ? null
        : cell.resultRequest === cell.request
          ? detail
          : resultDetail;
    const resultPart =
      resultSource && cell.resultPart != null
        ? resultSource.parts[cell.resultPart]
        : undefined;
    if (cell.part == null && cell.resultRequest != null) {
      bodyTitle = "工具结果";
      body = resultPart?.text ?? cell.text;
      if (resultPart?.clipped) note = "记录较长，已在本地截断。";
    } else {
      bodyTitle = "调用参数";
      body = callPart?.text ?? cell.text;
      secondTitle = "返回结果";
      secondBody = resultPart?.text ?? "";
    }
  }

  return (
    <aside className="traj-inspector" aria-label="记录详情">
      <header className="traj-inspector-head">
        <span className="traj-pill" data-kind={cell.kind}>
          {KIND_LABEL[cell.kind]}
        </span>
        <strong title={cell.title ?? cell.text}>{(cell.title ?? cell.text) || "记录"}</strong>
        <button type="button" className="traj-icon-btn" aria-label="关闭详情" onClick={onClose}>
          <X size={14} aria-hidden="true" />
        </button>
      </header>
      <div className="traj-inspector-body">
        <dl className="traj-meta">
          <div>
            <dt>请求</dt>
            <dd>#{cell.request}</dd>
          </div>
          <div>
            <dt>开始时间</dt>
            <dd>{formatTime(cell.startedAt)}</dd>
          </div>
          <div>
            <dt>耗时</dt>
            <dd>
              {cell.durationMs != null
                ? formatDuration(cell.durationMs)
                : cell.running
                  ? "进行中"
                  : "—"}
            </dd>
          </div>
          {cell.firstMs != null && (
            <div>
              <dt>首段输出</dt>
              <dd>{formatDuration(cell.firstMs)}</dd>
            </div>
          )}
          {cell.inputTokens != null && (
            <div>
              <dt>输入 Token</dt>
              <dd>{cell.inputTokens.toLocaleString("zh-CN")}</dd>
            </div>
          )}
          {cell.outputTokens != null && (
            <div>
              <dt>输出 Token</dt>
              <dd>
                {cell.exact ? "" : "≈"}
                {cell.outputTokens.toLocaleString("zh-CN")}
              </dd>
            </div>
          )}
          {cell.kind === "message" && detail && (detail.queue_since_ms != null || detail.queue_ms > 0 || detail.queue_start_position != null) && (
            <div>
              <dt>上游排队</dt>
              <dd>
                {detail.queue_since_ms != null
                  ? `排队中${detail.queue_position != null ? `（第 ${detail.queue_position} 位）` : ""}`
                  : `${formatDuration(detail.queue_ms)}${detail.queue_start_position != null ? `（首次第 ${detail.queue_start_position} 位）` : ""}`}
              </dd>
            </div>
          )}
          {cell.kind === "message" && detail && !cell.running && (
            <CacheStats detail={detail} />
          )}
          {cell.callId && (
            <div>
              <dt>调用 ID</dt>
              <dd><code>{cell.callId}</code></dd>
            </div>
          )}
        </dl>
        {note && <p className="traj-note">{note}</p>}
        {cell.kind !== "context" && loading && !detail && (
          <p className="traj-loading-note">正在读取记录…</p>
        )}
        <ExtractSection title={bodyTitle} value={body} />
        {secondTitle && (
          <ExtractSection
            title={secondTitle}
            value={secondBody || (cell.running ? "等待工具结果…" : "（无输出）")}
          />
        )}
      </div>
    </aside>
  );
}

type Props = {
  provider: string;
  stamp: string;
};

type LedgerItem =
  | { kind: "head"; key: string; turn: TrajectoryTurn; collapsed: boolean }
  | { kind: "cell"; key: string; cell: TrajectoryCell; foldable: boolean; folded: boolean }
  | { kind: "tools"; key: string; messageIndex: number; count: number; names: string }
  | { kind: "rest"; key: string; turnId: number; rest: number; toolCount: number };

const LOADER_KEY = "loader";
const OVERSCAN_PX = 12 * 28;
const ITEM_HEIGHT = { head: 28, cell: 28, tools: 28, rest: 28 } as const;
const LOADER_HEIGHT = 32;
const LOAD_EARLIER_THRESHOLD_PX = 48;
const REFRESH_DEBOUNCE_MS = 120;
const ZERO_META = { totalRequests: 0, totalCells: 0, totalTurns: 0 };

type Loaded = { turns: TrajectoryTurn[]; hasOlder: boolean };
const EMPTY_LOADED: Loaded = { turns: EMPTY_TURNS, hasOlder: false };

type VirtualEntry = {
  key: string;
  item: LedgerItem | null;
  offset: number;
  height: number;
};

type VirtualLayout = {
  entries: VirtualEntry[];
  byKey: Map<string, VirtualEntry>;
  total: number;
  loadedCells: number;
};

function boundsOf(entries: VirtualEntry[], scrollTop: number, viewport: number) {
  const top = Math.max(0, scrollTop - OVERSCAN_PX);
  const bottom = scrollTop + viewport + OVERSCAN_PX;
  let lo = 0;
  let hi = entries.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (entries[mid].offset + entries[mid].height <= top) lo = mid + 1;
    else hi = mid;
  }
  const first = lo;
  lo = 0;
  hi = entries.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (entries[mid].offset < bottom) lo = mid + 1;
    else hi = mid;
  }
  return [first, Math.max(first, lo)] as const;
}

function sameMeta(
  left: typeof ZERO_META,
  right: { totalRequests: number; totalCells: number; totalTurns: number },
) {
  return (
    left.totalRequests === right.totalRequests &&
    left.totalCells === right.totalCells &&
    left.totalTurns === right.totalTurns
  );
}

function mergeTail(previous: Loaded, next: TrajectoryView): Loaded {
  if (!next.turns.length) return EMPTY_LOADED;
  const tailFirst = next.turns[0].turn;
  const older = previous.turns.filter((turn) => turn.turn < tailFirst);
  if (!older.length) return { turns: next.turns, hasOlder: next.hasOlder };
  return { turns: [...older, ...next.turns], hasOlder: previous.hasOlder };
}

export function Trajectory({ provider, stamp }: Props) {
  const [loaded, setLoaded] = useState<Loaded>(EMPTY_LOADED);
  const [meta, setMeta] = useState(ZERO_META);
  const [loading, setLoading] = useState(true);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [error, setError] = useState(false);
  const [durationMode, setDurationMode] = useState(false);
  const [query, setQuery] = useState("");
  const [collapsedTurns, setCollapsedTurns] = useState<Set<number>>(() => new Set());
  const [collapsedCalls, setCollapsedCalls] = useState<Set<number>>(() => new Set());
  const [selectedIndex, setSelectedIndex] = useState<number | null>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewport, setViewport] = useState(600);
  const [following, setFollowing] = useState(true);
  const ledgerRef = useRef<HTMLDivElement | null>(null);
  const pendingReveal = useRef<number | null>(null);
  const pendingAnchor = useRef<{ key: string; delta: number } | null>(null);
  const scrollFrame = useRef(0);
  const initialScrolled = useRef(false);
  const followRef = useRef(true);
  const followingRef = useRef(true);
  const lastScrollTop = useRef(0);
  const olderReq = useRef(false);
  const tailSig = useRef("");
  const layoutRef = useRef<VirtualLayout | null>(null);
  const providerRef = useRef(provider);
  const loadedRef = useRef(false);
  const pendingRefresh = useRef(false);
  const refreshSeq = useRef(0);
  const tailFetched = useRef(false);

  useEffect(() => {
    if (!inTauri()) {
      setLoading(false);
      return;
    }
    const initial = !loadedRef.current || providerRef.current !== provider;
    if (initial) {
      providerRef.current = provider;
      setLoaded(EMPTY_LOADED);
      setMeta(ZERO_META);
      setLoading(true);
      setLoadingOlder(false);
      setError(false);
      setQuery("");
      setCollapsedTurns(new Set());
      setCollapsedCalls(new Set());
      setSelectedIndex(null);
      initialScrolled.current = false;
      followRef.current = true;
      followingRef.current = true;
      setFollowing(true);
      olderReq.current = false;
      tailSig.current = "";
      pendingReveal.current = null;
      pendingAnchor.current = null;
      lastScrollTop.current = 0;
      pendingRefresh.current = false;
    }
    let live = true;
    let timer = 0;
    const load = () => {
      const seq = ++refreshSeq.current;
      const first = !tailFetched.current;
      trajectoryGet(provider)
        .then((next) => {
          if (!live || seq !== refreshSeq.current) return;
          loadedRef.current = true;
          tailFetched.current = true;
          setMeta((prev) => (sameMeta(prev, next) ? prev : {
            totalRequests: next.totalRequests,
            totalCells: next.totalCells,
            totalTurns: next.totalTurns,
          }));
          const sig = JSON.stringify(next.turns);
          if (first) {
            tailSig.current = sig;
            setLoaded({ turns: next.turns, hasOlder: next.hasOlder });
            setLoading(false);
            return;
          }
          if (sig === tailSig.current) return;
          tailSig.current = sig;
          setLoaded((prev) => mergeTail(prev, next));
        })
        .catch(() => {
          if (!live || seq !== refreshSeq.current) return;
          if (!tailFetched.current) {
            setError(true);
            setLoading(false);
          }
        });
    };
    if (initial) {
      tailFetched.current = false;
      load();
      return () => {
        live = false;
      };
    }
    timer = window.setTimeout(() => {
      if (pendingRefresh.current) return;
      pendingRefresh.current = true;
      load();
      window.setTimeout(() => { pendingRefresh.current = false; }, REFRESH_DEBOUNCE_MS);
    }, REFRESH_DEBOUNCE_MS);
    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  }, [provider, stamp]);

  const turns = loaded.turns;
  const hasOlder = loaded.hasOlder;
  const cells = useMemo(() => turns.flatMap((turn) => turn.cells), [turns]);
  const normalizedQuery = query.trim().toLowerCase();
  const searchMatches = useMemo(() => {
    if (!normalizedQuery) return null;
    const matches = new Set<number>();
    for (const cell of cells) {
      const haystack = `${cell.title ?? ""} ${cell.text}`.toLowerCase();
      if (haystack.includes(normalizedQuery)) matches.add(cell.index);
    }
    return matches;
  }, [cells, normalizedQuery]);

  const collapsibleTurns = useMemo(
    () => turns.filter((turn) => turn.cells.length > 1).map((turn) => turn.turn),
    [turns],
  );
  const collapsibleAssistantIds = useMemo(() => {
    const ids: number[] = [];
    for (const turn of turns) {
      for (const cell of turn.cells) {
        if (cell.kind !== "message") continue;
        if (
          turn.cells.some(
            (other) =>
              other.kind === "tool" && other.request === cell.request && other.index > cell.index,
          )
        ) {
          ids.push(cell.index);
        }
      }
    }
    return ids;
  }, [turns]);
  const foldableAssistantIds = useMemo(
    () => new Set(collapsibleAssistantIds),
    [collapsibleAssistantIds],
  );
  const hiddenToolIds = useMemo(() => {
    const hidden = new Set<number>();
    if (searchMatches) return hidden;
    for (const turn of turns) {
      for (const cell of turn.cells) {
        if (cell.kind !== "message" || !collapsedCalls.has(cell.index)) continue;
        for (const other of turn.cells) {
          if (
            other.kind === "tool" &&
            other.request === cell.request &&
            other.index > cell.index
          ) {
            hidden.add(other.index);
          }
        }
      }
    }
    return hidden;
  }, [turns, collapsedCalls, searchMatches]);

  const items = useMemo<LedgerItem[]>(() => {
    const list: LedgerItem[] = [];
    for (const turn of turns) {
      const turnCells = searchMatches
        ? turn.cells.filter((cell) => searchMatches.has(cell.index))
        : turn.cells;
      if (!turnCells.length) continue;
      const turnCollapsed =
        !searchMatches && collapsedTurns.has(turn.turn) && turnCells.length > 1;
      const visibleCells = turnCollapsed
        ? turnCells.slice(0, 1)
        : turnCells.filter((cell) => searchMatches || !hiddenToolIds.has(cell.index));
      list.push({
        kind: "head",
        key: `head-${turn.turn}`,
        turn,
        collapsed: turnCollapsed,
      });
      for (const cell of visibleCells) {
        list.push({
          kind: "cell",
          key: `cell-${cell.index}`,
          cell,
          foldable: foldableAssistantIds.has(cell.index),
          folded: collapsedCalls.has(cell.index),
        });
        if (!searchMatches && cell.kind === "message" && collapsedCalls.has(cell.index)) {
          const tools = turn.cells.filter(
            (other) =>
              other.kind === "tool" && other.request === cell.request && other.index > cell.index,
          );
          if (tools.length) {
            const names = Array.from(new Set(tools.map((tool) => tool.title ?? "工具")))
              .slice(0, 4)
              .join("、");
            list.push({
              kind: "tools",
              key: `tools-${cell.index}`,
              messageIndex: cell.index,
              count: tools.length,
              names,
            });
          }
        }
      }
      if (turnCollapsed) {
        const rest = turnCells.length - 1;
        const toolCount = turnCells.filter((cell) => cell.kind === "tool").length;
        list.push({
          kind: "rest",
          key: `rest-${turn.turn}`,
          turnId: turn.turn,
          rest,
          toolCount,
        });
      }
    }
    return list;
  }, [turns, searchMatches, collapsedTurns, collapsedCalls, hiddenToolIds, foldableAssistantIds]);

  const layout = useMemo<VirtualLayout>(() => {
    const entries: VirtualEntry[] = [];
    const byKey = new Map<string, VirtualEntry>();
    let offset = 0;
    if (hasOlder) {
      const entry = { key: LOADER_KEY, item: null, offset, height: LOADER_HEIGHT };
      entries.push(entry);
      byKey.set(LOADER_KEY, entry);
      offset += LOADER_HEIGHT;
    }
    let loadedCells = 0;
    for (const item of items) {
      const height = ITEM_HEIGHT[item.kind];
      const entry = { key: item.key, item, offset, height };
      entries.push(entry);
      byKey.set(item.key, entry);
      offset += height;
      if (item.kind === "cell") loadedCells += 1;
    }
    return { entries, byKey, total: offset, loadedCells };
  }, [items, hasOlder]);

  useLayoutEffect(() => {
    layoutRef.current = layout;
  }, [layout]);

  const [firstVisible, lastVisible] = useMemo(
    () => boundsOf(layout.entries, scrollTop, viewport),
    [layout, scrollTop, viewport],
  );

  useLayoutEffect(() => {
    const ledger = ledgerRef.current;
    if (!ledger) return;
    const measure = () => setViewport(ledger.clientHeight || 600);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(ledger);
    return () => {
      observer.disconnect();
      cancelAnimationFrame(scrollFrame.current);
    };
  }, []);

  const scrollToBottom = useCallback(() => {
    const ledger = ledgerRef.current;
    if (!ledger) return;
    const top = Math.max(0, ledger.scrollHeight - ledger.clientHeight);
    ledger.scrollTo({ top, behavior: "auto" });
    setScrollTop(top);
  }, []);

  const resumeFollow = useCallback(() => {
    followRef.current = true;
    followingRef.current = true;
    setFollowing(true);
    scrollToBottom();
    window.requestAnimationFrame(() => scrollToBottom());
  }, [scrollToBottom]);

  const loadEarlier = useCallback(() => {
    if (!inTauri() || olderReq.current || !loaded.hasOlder) return;
    const first = loaded.turns[0];
    if (!first) return;
    olderReq.current = true;
    setLoadingOlder(true);
    followRef.current = false;
    followingRef.current = false;
    setFollowing(false);
    const ledger = ledgerRef.current;
    const current = layoutRef.current;
    if (ledger && current) {
      const anchor = current.entries.find(
        (entry) => entry.item !== null && entry.offset + entry.height > ledger.scrollTop,
      );
      if (anchor) {
        pendingAnchor.current = { key: anchor.key, delta: ledger.scrollTop - anchor.offset };
      }
    }
    trajectoryGet(provider, first.turn)
      .then((page) => {
        olderReq.current = false;
        setLoadingOlder(false);
        setMeta((prev) => (sameMeta(prev, page) ? prev : {
          totalRequests: page.totalRequests,
          totalCells: page.totalCells,
          totalTurns: page.totalTurns,
        }));
        if (!page.turns.length) {
          pendingAnchor.current = null;
          setLoaded((prev) => ({ ...prev, hasOlder: false }));
          return;
        }
        setLoaded((prev) => {
          const prevFirst = prev.turns[0]?.turn ?? Infinity;
          const older = page.turns.filter((turn) => turn.turn < prevFirst);
          if (!older.length) {
            pendingAnchor.current = null;
            return { ...prev, hasOlder: page.hasOlder };
          }
          return { turns: [...older, ...prev.turns], hasOlder: page.hasOlder };
        });
      })
      .catch(() => {
        olderReq.current = false;
        pendingAnchor.current = null;
        setLoadingOlder(false);
      });
  }, [provider, loaded.hasOlder, loaded.turns]);

  useLayoutEffect(() => {
    if (!turns.length) return;
    if (!initialScrolled.current) {
      initialScrolled.current = true;
      scrollToBottom();
      window.requestAnimationFrame(() => scrollToBottom());
      return;
    }
    if (followRef.current && pendingAnchor.current === null) scrollToBottom();
  }, [turns, query, collapsedTurns, collapsedCalls, scrollToBottom]);

  useLayoutEffect(() => {
    const anchor = pendingAnchor.current;
    if (!anchor) return;
    pendingAnchor.current = null;
    const entry = layout.byKey.get(anchor.key);
    const ledger = ledgerRef.current;
    if (!entry || !ledger) return;
    const target = Math.max(0, entry.offset + anchor.delta);
    ledger.scrollTop = target;
    lastScrollTop.current = target;
    followRef.current = false;
    followingRef.current = false;
    setFollowing(false);
    setScrollTop(target);
  }, [layout]);

  const allTurnsCollapsed =
    collapsibleTurns.length > 0 &&
    collapsibleTurns.every((turn) => collapsedTurns.has(turn));
  const allCallsCollapsed =
    collapsibleAssistantIds.length > 0 &&
    collapsibleAssistantIds.every((index) => collapsedCalls.has(index));

  const toggleTurn = useCallback((turn: number) => {
    setCollapsedTurns((current) => {
      const next = new Set(current);
      if (next.has(turn)) next.delete(turn);
      else next.add(turn);
      return next;
    });
  }, []);
  const toggleCalls = useCallback((index: number) => {
    setCollapsedCalls((current) => {
      const next = new Set(current);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  }, []);
  const toggleAllTurns = useCallback(() => {
    setCollapsedTurns((current) => {
      const next = new Set(current);
      if (allTurnsCollapsed) collapsibleTurns.forEach((turn) => next.delete(turn));
      else collapsibleTurns.forEach((turn) => next.add(turn));
      return next;
    });
  }, [allTurnsCollapsed, collapsibleTurns]);
  const toggleAllCalls = useCallback(() => {
    setCollapsedCalls((current) => {
      const next = new Set(current);
      if (allCallsCollapsed) collapsibleAssistantIds.forEach((index) => next.delete(index));
      else collapsibleAssistantIds.forEach((index) => next.add(index));
      return next;
    });
  }, [allCallsCollapsed, collapsibleAssistantIds]);

  const revealCell = useCallback(
    (cell: TrajectoryCell) => {
      for (const turn of turns) {
        if (!turn.cells.some((candidate) => candidate.index === cell.index)) continue;
        setCollapsedTurns((current) => {
          if (!current.has(turn.turn)) return current;
          const next = new Set(current);
          next.delete(turn.turn);
          return next;
        });
        if (cell.kind === "tool") {
          const message = turn.cells.find(
            (candidate) =>
              candidate.kind === "message" &&
              candidate.request === cell.request &&
              candidate.index < cell.index &&
              collapsedCalls.has(candidate.index),
          );
          if (message) {
            setCollapsedCalls((current) => {
              if (!current.has(message.index)) return current;
              const next = new Set(current);
              next.delete(message.index);
              return next;
            });
          }
        }
        break;
      }
      followRef.current = false;
      followingRef.current = false;
      setFollowing(false);
      setSelectedIndex(cell.index);
      pendingReveal.current = cell.index;
    },
    [turns, collapsedCalls],
  );

  useLayoutEffect(() => {
    const index = pendingReveal.current;
    if (index == null) return;
    pendingReveal.current = null;
    const entry = layout.byKey.get(`cell-${index}`);
    const ledger = ledgerRef.current;
    if (!entry || !ledger) return;
    const target = Math.max(0, entry.offset - Math.max(0, (ledger.clientHeight - entry.height) / 2));
    ledger.scrollTo({ top: target, behavior: "smooth" });
  }, [layout]);

  const selectedCell = useMemo(
    () => (selectedIndex == null ? null : cells.find((cell) => cell.index === selectedIndex) ?? null),
    [cells, selectedIndex],
  );

  useEffect(() => {
    if (selectedIndex != null && !loading && !cells.some((cell) => cell.index === selectedIndex)) {
      setSelectedIndex(null);
    }
  }, [cells, selectedIndex, loading]);

  const renderItem = (item: LedgerItem) => {
    if (item.kind === "head") {
      return (
        <button
          type="button"
          className="traj-turn-head"
          aria-expanded={!item.collapsed}
          title={item.collapsed ? "展开本轮" : "折叠本轮"}
          onClick={() => toggleTurn(item.turn.turn)}
        >
          {item.collapsed ? (
            <ChevronRight size={12} aria-hidden="true" />
          ) : (
            <ChevronDown size={12} aria-hidden="true" />
          )}
          <span>第 {item.turn.turn} 轮</span>
        </button>
      );
    }
    if (item.kind === "tools") {
      return (
        <button type="button" className="traj-summary" onClick={() => toggleCalls(item.messageIndex)}>
          工具调用 × {item.count}
          {item.names ? ` · ${item.names}` : ""}
        </button>
      );
    }
    if (item.kind === "rest") {
      return (
        <button type="button" className="traj-summary" onClick={() => toggleTurn(item.turnId)}>
          其余 {item.rest} 条记录{item.toolCount ? ` · 工具调用 × ${item.toolCount}` : ""}（点击展开）
        </button>
      );
    }
    const { cell } = item;
    const content =
      cell.kind === "message" && !cell.text
        ? cell.running
          ? "正在生成…"
          : "（无输出）"
        : cell.text || "—";
    return (
      <div className="traj-row-wrap" data-selected={selectedIndex === cell.index || undefined}>
        <button
          type="button"
          className="traj-row"
          data-kind={cell.kind}
          data-selected={selectedIndex === cell.index || undefined}
          data-error={cell.isError || undefined}
          data-running={cell.running || undefined}
          data-request={cell.request}
          title={rowMeta(cell)}
          onClick={() => setSelectedIndex(cell.index)}
        >
          <span className="traj-pill" data-kind={cell.kind}>
            {KIND_LABEL[cell.kind]}
          </span>
          <span className="traj-row-text">
            {cell.kind === "tool" && cell.title && (
              <code className="traj-tool-name">{cell.title}</code>
            )}
            {cell.kind === "tool" && cell.title && content && " "}
            {content}
          </span>
        </button>
        {item.foldable && (
          <button
            type="button"
            className="traj-fold"
            aria-label={item.folded ? "展开工具调用" : "折叠工具调用"}
            onClick={() => toggleCalls(cell.index)}
          >
            {item.folded ? "展开" : "折叠"}
          </button>
        )}
      </div>
    );
  };

  const remainingTurns = Math.max(0, meta.totalTurns - turns.length);

  return (
    <div className="traj">
      <div className="traj-toolbar" role="toolbar" aria-label="轨迹工具栏">
        <div className="traj-actions">
          <button
            type="button"
            className="traj-tool"
            aria-pressed={durationMode}
            title={durationMode ? "按请求顺序显示等宽方块" : "按真实时长显示方块宽度"}
            onClick={() => setDurationMode((value) => !value)}
          >
            <Clock size={13} aria-hidden="true" />
            时长
          </button>
          <button
            type="button"
            className="traj-tool"
            aria-pressed={allTurnsCollapsed}
            disabled={!collapsibleTurns.length}
            title={allTurnsCollapsed ? "展开全部轮次" : "折叠全部轮次"}
            onClick={toggleAllTurns}
          >
            {allTurnsCollapsed ? (
              <ChevronRight size={13} aria-hidden="true" />
            ) : (
              <ChevronDown size={13} aria-hidden="true" />
            )}
            轮次
          </button>
          <button
            type="button"
            className="traj-tool"
            aria-pressed={allCallsCollapsed}
            disabled={!collapsibleAssistantIds.length}
            title={allCallsCollapsed ? "展开全部工具调用" : "折叠全部工具调用"}
            onClick={toggleAllCalls}
          >
            {allCallsCollapsed ? (
              <ChevronRight size={13} aria-hidden="true" />
            ) : (
              <ChevronDown size={13} aria-hidden="true" />
            )}
            调用
          </button>
        </div>
        <div className="traj-search">
          <Search size={12} aria-hidden="true" />
          <input
            type="search"
            value={query}
            placeholder="搜索"
            title="搜索已加载的记录"
            aria-label="搜索轨迹"
            onChange={(event) => setQuery(event.target.value)}
          />
        </div>
        <span
          className="traj-count"
          title={`已载入 ${layout.loadedCells} 条，本地共 ${meta.totalCells} 条，记录不限制条数`}
        >
          本地 {meta.totalCells} 条
        </span>
      </div>
      <TrajectoryTimeline
        turns={turns}
        durationMode={durationMode}
        selectedIndex={selectedIndex}
        searchMatches={searchMatches}
        onSelect={revealCell}
        hasOlder={hasOlder}
        loadingOlder={loadingOlder}
        onLoadEarlier={loadEarlier}
      />
      <div className="traj-ledger-wrap">
        <div
          className="traj-ledger"
          ref={ledgerRef}
          onScroll={(event) => {
            const ledger = event.currentTarget;
            const previousTop = lastScrollTop.current;
            lastScrollTop.current = ledger.scrollTop;
            const atBottom =
              ledger.scrollHeight - ledger.scrollTop - ledger.clientHeight <= FOLLOW_THRESHOLD;
            followRef.current = atBottom;
            if (followingRef.current !== atBottom) {
              followingRef.current = atBottom;
              setFollowing(atBottom);
            }
            if (
              initialScrolled.current &&
              ledger.scrollTop <= LOAD_EARLIER_THRESHOLD_PX &&
              ledger.scrollTop < previousTop &&
              ledger.scrollHeight > ledger.clientHeight + 1
            ) {
              loadEarlier();
            }
            cancelAnimationFrame(scrollFrame.current);
            scrollFrame.current = window.requestAnimationFrame(() => setScrollTop(ledger.scrollTop));
          }}
        >
          {error && <p className="traj-error">暂时无法读取轨迹记录</p>}
          {!turns.length ? (
            <p className="traj-empty">
              {loading ? "正在读取本地轨迹…" : "暂无轨迹记录；请求完成后会自动保存在本地。"}
            </p>
          ) : !items.length ? (
            <p className="traj-empty">没有匹配的记录</p>
          ) : (
            <div className="traj-virtual" style={{ height: layout.total }}>
              {layout.entries.slice(firstVisible, lastVisible).map((entry) => (
                <div
                  key={entry.key}
                  className="traj-vrow"
                  data-kind={entry.item ? entry.item.kind : "loader"}
                  style={{ top: entry.offset, height: entry.height }}
                >
                  {entry.item ? (
                    renderItem(entry.item)
                  ) : (
                    <button
                      type="button"
                      className="traj-loader"
                      disabled={loadingOlder}
                      aria-busy={loadingOlder || undefined}
                      onClick={loadEarlier}
                    >
                      {loadingOlder
                        ? "正在加载更早记录…"
                        : `加载更早记录（还有 ${remainingTurns} 轮）`}
                    </button>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
        {turns.length > 0 && !following && (
          <button
            type="button"
            className="traj-follow"
            title="回到轨迹最下方并继续跟随"
            onClick={resumeFollow}
          >
            跟随最新
          </button>
        )}
        {selectedCell && (
          <RecordInspector
            key={`${selectedCell.index}:${selectedCell.request}:${selectedCell.part ?? ""}`}
            provider={provider}
            cell={selectedCell}
            onClose={() => setSelectedIndex(null)}
          />
        )}
      </div>
    </div>
  );
}
