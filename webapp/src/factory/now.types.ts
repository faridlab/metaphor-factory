/** The answer of the live view, `api/v1/now`. Unknown values are null. */

export interface Said {
  code: string;
  sentence: string;
}

export interface Money {
  usd: number | null;
  calls_with_cost: number;
  calls_without_cost: number;
}

export interface List<T> {
  items: T[];
  total: number;
}

export interface RunRef {
  run_id: number;
  tracker: string;
  issue: number;
  title: string | null;
  project: string | null;
  workspace: string | null;
}

export interface Moving extends RunRef {
  stage: Said;
  step: Said;
  role: string | null;
  provider: string | null;
  started_at: string | null;
  in_step_seconds: number | null;
  /** For the whole run, in seconds of active work: waiting for the owner, a limit or a free place is not counted. */
  estimate: { low_seconds: number; high_seconds: number; runs_compared: number } | null;
  /** Active work done so far: the number to hold against the estimate. */
  active_seconds: number | null;
  remaining: { low_seconds: number; high_seconds: number; runs_compared: number } | null;
  cost: Money;
  cost_estimate: { low_usd: number; high_usd: number; runs_compared: number } | null;
  command: string;
}

export interface WaitingOnYou extends RunRef {
  decision: Said;
  risk: "high" | "medium" | "low" | null;
  waiting_since: string | null;
  command: string;
}

export interface Queued extends RunRef {
  position: number | null;
  queued_at: string | null;
  reason: Said;
}

export interface Held extends RunRef {
  reason: Said;
  held_since: string | null;
  command: string;
}

export interface SharedWork extends Said {
  held_by_run_id: number | null;
  waiting_run_ids: number[];
  since: string | null;
}

export interface Now {
  summary: {
    sentence: string;
    moving: number | null;
    waiting_on_you: number | null;
    queued: number | null;
    held: number | null;
  };
  spend_today: Money;
  moving: List<Moving>;
  waiting_on_you: List<WaitingOnYou>;
  queued: List<Queued>;
  held: List<Held>;
  shared_work: List<SharedWork>;
}
