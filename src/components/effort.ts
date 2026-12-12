import type { ActiveRequest, ReasoningEffort } from "../bindings";

export const effortLabels: Record<ReasoningEffort, string> = {
  auto: "跟随客户端",
  none: "关闭",
  minimal: "极低",
  low: "低",
  medium: "中",
  high: "高",
  xhigh: "超高",
  max: "最大",
};

export function effortLabel(level: NonNullable<ActiveRequest["effort"]>) {
  if (level === "light") return "轻量";
  if (level === "extra_high") return "超高";
  return effortLabels[level];
}
