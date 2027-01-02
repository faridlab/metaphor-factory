/** What the Production page reads: the watcher, what it watches, and the incidents it recorded. Unknown is null. */
import type { Option, Said, Who } from "./api";

export interface List<T> {
  items: T[];
  total: number;
}

export interface Watcher {
  /** `never_started`, `watching`, `stopped` or `off`. */
  state: Said;
  heartbeat_at: string | null;
  /** A heartbeat older than this makes every target unknown. */
  stale_after_seconds: number | null;
  off_reason: string | null;
  /** Stretches with no watcher: nothing was measured in them. */
  gaps: List<{ started_at: string; ended_at: string }>;
  action: Option | null;
}

export interface Target {
  name: string;
  project: string | null;
  workspace: string | null;
  production: boolean;
  /** `healthy`, `failing` or `unknown`. */
  health: Said;
  last_reading_at: string | null;
  blind_since: string | null;
  version: string | null;
  deployed_at: string | null;
  /** `ask_every_time`, `standing_rule` or `watch_only`. */
  recovery: Said & { until: string | null };
}

export interface Signal {
  name: string;
  sentence: string;
  first_at: string;
  last_at: string;
  readings: number;
}

export interface Cause {
  /** `estimate` (a model's, unverified) or `test` (a test repeats the fault). */
  code: string;
  sentence: string;
  written_by: "model" | null;
  confidence: string | null;
  unknowns: string[];
}

/** The one restart or way back an incident can have. */
export interface RecoveryStep {
  code: string;
  /** `proposed`, `approved`, `running`, `confirming`, `recovered` or `stopped`. */
  state: Said;
  reason: Said;
  sentence: string;
  from: string | null;
  to: string | null;
  database: Said | null;
  /** Later fixes that the way back would also remove. Null when not known, and for a restart. */
  goes_with_it: List<{
    sentence: string;
    incident: number | null;
    run_id: number | null;
  }> | null;
  prepared_at: string | null;
  authority: "approval" | "standing_rule" | null;
  approved_by: Who | null;
  approved_at: string | null;
  started_at: string | null;
  finished_at: string | null;
  /** Going back with the database restored, which loses later data. */
  by_hand: Option | null;
}

export interface Fix {
  run_id: number;
  tracker: string;
  issue: number;
  stage: Said;
  steps: List<{ sentence: string; by: Who | null; at: string | null; method: string | null }>;
}

export interface Notice {
  kind: string;
  sentence: string;
  state: Said;
  attempts: number;
  created_at: string;
  sent_at: string | null;
}

export interface Followup {
  label: string;
  /** Null when the Factory does not read it, as for a ticket's state in the tracker. */
  state: Said | null;
  ticket: string | null;
  url: string | null;
  run_id: number | null;
  command: string | null;
}

export interface Incident {
  id: number;
  target: string;
  production: boolean;
  /** `open`, `settling` or `closed`. */
  state: Said;
  started_at: string;
  opened_at: string;
  answers_again_at: string | null;
  watching_until: string | null;
  closed_at: string | null;
  close_reason: string | null;
  /** How often it failed again while settling. */
  returns: number;
  signals: List<Signal>;
  cause: Cause | null;
  step: RecoveryStep | null;
  fix: Fix | null;
  /** What customers got that is still wrong. The watcher measures only whether the service answers. */
  still_wrong: { sentence: string } | null;
  notices: List<Notice>;
  followups: List<Followup>;
}

export interface Production {
  watcher: Watcher;
  targets: List<Target>;
  open: List<Incident>;
  /** Those closed in the last 7 days, newest first. */
  closed: List<Incident>;
}
