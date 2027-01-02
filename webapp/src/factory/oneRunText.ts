import { formatDateTime } from "@/lib/format";
import type { Money, Run } from "./oneRun.types";

export const NOT_KNOWN = "not known";

export const runLabel = (run: { tracker: string; issue: number }) => `${run.tracker} #${run.issue}`;

/** A program's code or role as words: `not_started` reads "Not started". */
export function words(code: string): string {
  const spaced = code.replaceAll("_", " ");
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

export const timeText = (iso: string | null) => (iso ? formatDateTime(iso) : NOT_KNOWN);

/** Whole seconds as "45 s", "7 min" or "1 h 40 min". */
export function durationText(seconds: number | null): string {
  if (seconds === null) return NOT_KNOWN;
  if (seconds < 60) return `${seconds} s`;
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes} min`;
  const rest = minutes % 60;
  return rest ? `${Math.floor(minutes / 60)} h ${rest} min` : `${Math.floor(minutes / 60)} h`;
}

const dollars = (usd: number) => `$${usd.toFixed(2)}`;

const earlier = (runs: number) => (runs === 1 ? "1 earlier run" : `${runs} earlier runs`);

export function estimateText(estimate: Run["estimate"]): string {
  if (!estimate) return NOT_KNOWN;
  const { low_seconds, high_seconds, runs_compared } = estimate;
  return `${durationText(low_seconds)} to ${durationText(high_seconds)}, from ${earlier(runs_compared)}`;
}

export const costText = (cost: Money) => (cost.usd === null ? NOT_KNOWN : dollars(cost.usd));

/** Said beside the amount when some calls have no cost, and null when all have one. */
export function costNote(cost: Money): string | null {
  if (cost.calls_without_cost === 0) return null;
  const calls = cost.calls_with_cost + cost.calls_without_cost;
  const has = cost.calls_without_cost === 1 ? "has" : "have";
  return `${cost.calls_without_cost} of ${calls} calls ${has} no cost`;
}

export function costEstimateText(estimate: Run["cost_estimate"]): string {
  if (!estimate) return NOT_KNOWN;
  const { low_usd, high_usd, runs_compared } = estimate;
  return `${dollars(low_usd)} to ${dollars(high_usd)}, from ${earlier(runs_compared)}`;
}
