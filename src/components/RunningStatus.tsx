import { memo, useEffect, useState, type ReactNode } from "react";

/**
 * DeepSeek Harness 风格的运行状态：鲸尾图标、扫光文字与实时用时。
 * 计时器与列表轮询隔离，只在本组件内每秒刷新一次。
 */

const WHALE_REST_PATH =
  "M8.844 13.742C8.967 12.328 8.45 10.4 8.45 9.65C8.45 8.94 8.88 8.43 9.6 8.43C11.285 8.43 12.106 8.281 12.685 8.104C13.71 7.791 14.585 6.768 15.055 5.945C15.137 5.803 14.99 5.641 14.829 5.671C13.829 5.86 12.828 5.376 11.827 4.978C10.659 4.514 9.491 4.707 8.935 4.876C8.805 4.915 8.658 4.819 8.636 4.686C8.468 3.643 7.405 2.615 5.498 2.238C4.54 2.048 3.748 1.574 3.347 1.202C3.252 1.113 3.088 1.125 3.03 1.242C2.628 2.059 2.168 3.82 5.248 6.115C5.82 6.494 6.31 6.785 6.574 7.637C6.72 8.104 6.157 9.168 6.061 9.368C5.157 11.27 5.089 12.19 4.926 13.742";

const LIVE_CLOCK_INTERVAL_MS = 1000;

export function formatRunDuration(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor(total / 60) % 60;
  const seconds = total % 60;
  const parts: string[] = [];
  if (hours > 0) parts.push(`${hours}小时`);
  if (total >= 60) parts.push(`${minutes}分`);
  parts.push(`${seconds}秒`);
  return parts.join("");
}

function RunningWhaleTail() {
  return (
    <span className="ix-run-icon" aria-hidden="true">
      <span className="ix-run-whale" />
      <svg
        className="ix-run-whale-still"
        width="100%"
        height="100%"
        viewBox="0 0 16 16"
        fill="none"
      >
        <path d={WHALE_REST_PATH} stroke="currentColor" strokeWidth={1} />
      </svg>
    </span>
  );
}

function TextShimmer({ children }: { children: ReactNode }) {
  return (
    <span className="ix-shimmer">
      <span className="ix-shimmer-content">{children}</span>
      <span className="ix-shimmer-decoration" aria-hidden="true">
        <span className="ix-shimmer-sweep">
          <span className="ix-shimmer-content ix-shimmer-highlight">{children}</span>
        </span>
      </span>
    </span>
  );
}

export const RunningStatus = memo(function RunningStatus({
  started,
  phase,
}: {
  started: number;
  phase?: string;
}) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), LIVE_CLOCK_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [started]);
  const duration = formatRunDuration(Math.max(1000, now - started));
  return (
    <div className="ix-running">
      <span className="ix-sr-only" role="status" aria-live="polite" aria-atomic="true">
        深度求索中
      </span>
      <span className="ix-running-divider" aria-hidden="true" />
      <span className="ix-running-content">
        <RunningWhaleTail />
        <TextShimmer>深度求索中，用时 {duration} ···</TextShimmer>
        {phase && <span className="ix-running-phase">{phase}</span>}
      </span>
    </div>
  );
});
