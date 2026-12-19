import { useEffect, useState } from "react";
import { Check, CircleAlert, Copy } from "lucide-react";

type Props = { value: string; label: string; compact?: boolean; text?: string };

export function CopyButton({ value, label, compact, text }: Props) {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = window.setTimeout(() => setState("idle"), 1800);
    return () => window.clearTimeout(timer);
  }, [state]);

  async function copy() {
    try {
      await navigator.clipboard.writeText(value);
      setState("copied");
    } catch {
      setState("failed");
    }
  }

  const Icon = state === "copied" ? Check : state === "failed" ? CircleAlert : Copy;
  const feedback = state === "copied" ? "已复制" : state === "failed" ? "复制失败" : "";
  const idle = text ?? "复制";
  return (
    <button type="button" className={`button button-quiet${compact ? " icon-copy" : ""}`}
      data-copy-state={state} aria-label={label} title={feedback || label} onClick={() => void copy()}>
      <Icon size={14} aria-hidden="true" />
      <span role="status" className={compact ? "sr-only" : undefined}>
        {feedback || idle}
      </span>
    </button>
  );
}
