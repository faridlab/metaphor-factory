/** What `spend` answers: the calls of two periods, grouped four ways, and the limits the operator set. */
import type { Money, Said } from "./api";

export interface List<T> {
  items: T[];
  total: number;
}

export interface Sum {
  cost: Money;
  running: number;
  /** Input and output tokens. Null when no call reported any. */
  tokens: number | null;
  calls_without_tokens: number;
}

/** `agent` is the id of a named agent, never a provider; null when the policy names none. */
export type RoleSum = Sum & { role: string | null; agent: string | null };
export type ModelSum = Sum & {
  provider: string | null;
  model: string | null;
  model_source: "requested" | "reported" | null;
};
export type ProjectSum = Sum & { workspace: string | null; project: string | null };
export type IssueSum = Sum & {
  tracker: string;
  issue: number;
  title: string | null;
  runs: number;
};

export interface Period {
  kind: "day" | "month";
  value: string;
  from: string;
  until: string;
  total: Sum;
  /** Calls that only ask whether a paused provider is back. In no total and under no limit. */
  account_checks: Sum;
  by_role: List<RoleSum>;
  by_model: List<ModelSum>;
  by_project: List<ProjectSum>;
  by_issue: List<IssueSum>;
}

export interface Limit {
  scope: "run" | "issue" | "project" | "day";
  /** Set when the limit is for one provider entry only. */
  provider: string | null;
  metric: "cost_usd" | "attempts" | "wall_seconds" | "tokens" | "sessions";
  limit: number;
  /** Null when no usage can be named, such as a limit for each run with no run to compare. */
  used: number | null;
  /** False when calls without a reported price or token count are left out of `used`. */
  complete: boolean;
  reached: boolean | null;
  /** The run whose usage `used` is, for a limit that holds for each run. */
  run: { run_id: number; tracker: string; issue: number } | null;
}

export interface Spend {
  periods: { today: Period; month: Period };
  limits: List<Limit>;
  /** Null when no limit is set. */
  when_reached: Said | null;
}
