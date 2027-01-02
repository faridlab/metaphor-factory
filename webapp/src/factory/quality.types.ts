/** What `/api/v1/quality` sends: how each role's instructions score on the same cases. Null means not known. */
import type { Option, Said } from "./api";

export interface List<T> {
  items: T[];
  total: number;
}

export type Section = "scores" | "versions" | "grading";

export interface Look {
  code: string;
  sentence: string;
  detail: string | null;
  /** The section of this page with the facts. */
  section: Section;
  /** Decided on Needs you, not here. */
  needs_you: boolean;
  /** Null where nothing may be suggested, as before a person grades. */
  recommendation: { label: string; reason: string } | null;
  note: string | null;
}

export interface RoleScore {
  code: string;
  name: string;
  provider: string | null;
  version: number | null;
  passed: number | null;
  cases: number | null;
  scored_at: string | null;
  /** The version compared against, and what it passed of the same cases. */
  previous_version: number | null;
  previous_passed: number | null;
  /** Whether the difference is larger than chance explains. */
  beyond_chance: boolean | null;
}

export interface Metric {
  code: string;
  label: string;
  /** What the value is counted over: "20 of 22 graded". */
  detail: string | null;
  unit: "percent" | "seconds" | "usd";
  value: number | null;
  previous: number | null;
  better: "higher" | "lower";
  beyond_chance: boolean | null;
}

export interface FailedCase {
  case: number;
  name: string;
  expected: string | null;
  got: string | null;
}

export type Outcome = "pass" | "fail" | null;

export interface Version {
  version: number;
  summary: string | null;
  changed_by: string | null;
  changed_at: string | null;
  passed: number | null;
  cases: number | null;
  live: boolean;
}

export interface Focus {
  /** The `code` of the role in `roles` that everything below is about. */
  role: string;
  version: number;
  previous_version: number | null;
  model: string | null;
  scored_at: string | null;
  /** How many times each case was run. */
  runs_per_case: number | null;
  /** What the difference in score may be, in words. */
  chance: string | null;
  metrics: Metric[];
  sample: string | null;
  failures: List<FailedCase>;
  rerun: { cost_per_case_usd: number | null; options: Option[] };
  sources: {
    since: string | null;
    total: number | null;
    items: { code: string; label: string; count: number | null }[];
  };
  proposed_case: {
    sentence: string;
    from: string;
    change: string | null;
    cause: string | null;
    incident: number | null;
    options: Option[];
  } | null;
  versions: List<Version>;
  versions_note: string | null;
  /** The instructions' text, from the previous version to this one. */
  changes: {
    words_added: number | null;
    words_removed: number | null;
    parts: { change: "same" | "added" | "removed"; text: string }[];
    complete: boolean;
  } | null;
  change_rule: { sentence: string; today: string | null };
  comparison: {
    cases: List<{ name: string; before: Outcome; after: Outcome }>;
    note: string | null;
    options: Option[];
    related: string | null;
  } | null;
}

export interface Practice {
  name: string;
  /** Rounds of review until it ended. */
  rounds: number | null;
  caught: boolean | null;
  story: { builder: string | null; reviewer: string | null; expected: string | null } | null;
}

export interface Grading {
  total: number;
  /** One verdict for each finding graded so far, in the order graded. */
  verdicts: ("good" | "bad" | "skip")[];
  /** The next one to grade. It carries no suggested grade: the person grades first. */
  next: {
    run_id: number;
    tracker: string;
    issue: number;
    title: string | null;
    project: string | null;
    role: string;
    version: number | null;
    asked: string | null;
    finding: string;
    happened: string | null;
  } | null;
  how: Said & { command: string | null };
}

export interface Quality {
  headline: string | null;
  looks: List<Look>;
  roles: List<RoleScore>;
  not_scored: { name: string; sentence: string }[];
  focus: Focus | null;
  grading: Grading | null;
  practice: {
    role: string;
    version: number | null;
    run_at: string | null;
    changes: List<Practice>;
    note: string | null;
    rerun_missed_usd: number | null;
    rerun_all_usd: number | null;
  } | null;
}
