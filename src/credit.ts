/** Official per-model credit consumption multiplier. */
export function creditMultiplierLabel(value: number | null | undefined): string | null {
  if (value == null || !Number.isFinite(value) || value < 0) return null;
  return value.toFixed(2) + "×";
}

export function creditMultiplierTitle(value: number | null | undefined): string | undefined {
  const label = creditMultiplierLabel(value);
  return label ? `官方积分倍率：${label}（每消耗 1 积分按此倍率计算）` : undefined;
}
