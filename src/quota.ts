/**
 * Unified remaining-quota scale used only for display and account sorting.
 * Raw provider balances, quotas and health checks stay untouched.
 *
 * Full is 2000; anything above 2000 is overflow.
 */
export const QUOTA_FULL = 2000;

export type QuotaMeasure = {
  /** Remaining quota rounded to cents; negative values count as zero. */
  balance: number;
  /** Portion counted toward the full 2000 mark. */
  counted: number;
  /** Portion above the full mark. */
  overflow: number;
  /** 0-100 fill of the unified scale. */
  percent: number;
  overflowing: boolean;
};

function roundCents(value: number) {
  return Math.round(value * 100) / 100;
}

/** Quantify one raw remaining-quota value against the 2000 full mark. */
export function quantifyQuota(value: number | null | undefined): QuotaMeasure | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  const balance = Math.max(0, roundCents(value));
  const counted = Math.min(balance, QUOTA_FULL);
  const overflow = Math.max(0, roundCents(balance - QUOTA_FULL));
  return {
    balance,
    counted,
    overflow,
    percent: (counted / QUOTA_FULL) * 100,
    overflowing: overflow > 0,
  };
}

/**
 * Comparable value for account sorting: the full portion plus the overflow,
 * so overflow accounts rank above full accounts and unknown values stay null.
 */
export function quotaSortValue(value: number | null | undefined): number | null {
  const quota = quantifyQuota(value);
  return quota ? roundCents(quota.counted + quota.overflow) : null;
}
