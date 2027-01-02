/** The answer of `runs/<id>`. Unknown values are null; a list says its total beside the items it carries. */
import type { Money, Option, Said, Stuck, Who } from "./api";

export interface Listed<T> {
  items: T[];
  total: number;
}

export interface Run {
  run_id: number;
  tracker: string;
  issue: number;
  title: string | null;
  project: string | null;
  workspace: string | null;
  state: Said;
  stage: Said | null;
  started_at: string | null;
  finished_at: string | null;
  elapsed_seconds: number | null;
  /** For the whole run, in seconds of active work: waiting for the owner, a limit or a free place is not counted. */
  estimate: { low_seconds: number; high_seconds: number; runs_compared: number } | null;
  /** Active work done so far: the number to hold against the estimate. */
  active_seconds: number | null;
  remaining: { low_seconds: number; high_seconds: number; runs_compared: number } | null;
  cost: Money;
  cost_estimate: { low_usd: number; high_usd: number; runs_compared: number } | null;
  held: Said | null;
  decision:
    | (Said & {
        question: string;
        risk: "high" | "medium" | "low" | null;
        waiting_since: string | null;
        who: Who | null;
        blocks: string | null;
        options: Option[];
        options_note?: string | null;
      })
    | null;
}

export interface Step {
  code: string;
  sentence: string;
  state: Said;
  role: string | null;
  provider: string | null;
  started_at: string | null;
  duration_seconds: number | null;
  attempts: number;
  /** Set on the step that keeps failing, with the ways out. */
  stuck: (Stuck & { options: Option[] }) | null;
}

export interface Finding {
  id: string;
  title: string;
  severity: string;
  state: string;
  sentence: string | null;
  /** Who decides, on a finding the reviewers disagree on. */
  decider: string | null;
  /** The ways to decide it, when the owner is the one. */
  options: Option[] | null;
}

export interface Evidence {
  kind: string;
  sentence: string;
  passed: boolean | null;
  recorded_at: string | null;
}

export interface Message {
  id: number;
  kind: string;
  sender: string;
  receiver: string;
  reason: string | null;
  settled: boolean;
  created_at: string | null;
  /** What the message is about, such as `finding:3`. */
  topic: string | null;
  reply_to: number | null;
}

export interface RunAnswer {
  run: Run;
  steps: Listed<Step>;
  findings: Listed<Finding>;
  evidence: Listed<Evidence>;
  messages: Listed<Message> & { open_disagreements: number };
  commands: { label: string; sentence: string; command: string }[];
}
