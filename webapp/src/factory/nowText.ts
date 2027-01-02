import { formatRelative } from "@/lib/format";
import type { Money, RunRef } from "./now.types";

export const NOT_KNOWN = "not known";

/** "billing #212": enough to name a run that has no title. */
export function runLabel(run: Pick<RunRef, "tracker" | "issue">): string {
  return `${run.tracker} #${run.issue}`;
}

/** "45 s", "21 min 5 s", "2 h 5 min". */
export function durationText(seconds: number | null): string {
  if (seconds === null) return NOT_KNOWN;
  const whole = Math.max(0, Math.floor(seconds));
  if (whole < 60) return `${whole} s`;
  if (whole < 3600) return `${Math.floor(whole / 60)} min ${whole % 60} s`;
  return `${Math.floor(whole / 3600)} h ${Math.floor((whole % 3600) / 60)} min`;
}

/** An estimate is rounded to whole minutes: seconds would claim more than it knows. */
export function estimateText(low: number, high: number): string {
  const part = (seconds: number) =>
    seconds < 3600 ? `${Math.round(seconds / 60)} min` : durationText(seconds);
  return `${part(low)} to ${part(high)}`;
}

export function dollars(usd: number | null): string {
  return usd === null ? NOT_KNOWN : `$${usd.toFixed(2)}`;
}

/** What to say beside an amount that leaves some calls out, or nothing. */
export function missingCost(money: Money): string | null {
  const count = money.calls_without_cost;
  if (count === 0) return null;
  return count === 1 ? "1 call has no cost" : `${count} calls have no cost`;
}

export function since(moment: string | null): string {
  return moment ? formatRelative(moment) : NOT_KNOWN;
}
