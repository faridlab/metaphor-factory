/** The answer of the `team` data address: who does the work, and what they may do without asking. */
import type { Option, Said } from "./api";

export interface List<T> {
  items: T[];
  total: number;
}

/** What to run or which file to edit. `command` is null when a file is the only way, or there is none. */
export type Change = Pick<Option, "label" | "sentence" | "command"> & { file: string | null };

export interface Look {
  code: string;
  sentence: string;
  detail: string | null;
  /** When it is expected to change by itself, or null. */
  at: string | null;
  run_id: number | null;
  file: string | null;
  change: Change;
}

export interface Role {
  policy: string;
  file: string;
  projects: string[];
  role: Said;
  agent: {
    id: string;
    version: string;
    responsibilities: string | null;
    definition: string | null;
    origin: Said;
    sha256: string | null;
  } | null;
  agent_note: string | null;
  provider: { id: string; adapter: string };
  model: string | null;
  substitutes: List<{ provider: string; model: string | null; tools: string | null }>;
  substitute_in_use: {
    provider: string;
    model: string | null;
    instead_of: string;
    reason: Said;
    since: string | null;
    retry_at: string | null;
    run_id: number;
  } | null;
  tools: Said;
  writes: Said;
  write_paths: string[];
  network: string | null;
  limits: {
    timeout_seconds: number | null;
    attempts: number | null;
    repairs_after_checks: number | null;
    repairs_after_review: number | null;
  };
  change: Change;
}

export interface Limit {
  code: string;
  label: string;
  /** Null: no limit is set. */
  value: number | null;
  unit: "usd" | "calls" | "decisions";
  sentence: string;
  file: string;
  key: string;
}

export interface Action {
  code: string;
  action: string;
  /** No setting changes the answer. */
  locked: boolean;
  /** `always_owner`, `asks_when`, `no_ask`, `by_policy` (no recorded policy to read) or `not_done`. */
  answer: Said;
  condition: string | null;
  why: string;
  decided_by: { kind: Said; file: string | null; key: string | null };
  /** Which rule wins when two disagree, or null. */
  wins: string | null;
}

export interface Rule {
  code: string;
  /** Null: free text in a guidance file, which is not read as separate rules. */
  text: string | null;
  written_in: string | null;
  enforced: boolean;
  scope: string;
  change: Change;
}

export interface Team {
  configuration: { file: string; state: Said };
  /** Which policies the roles come from: those of recent runs and the queue, as no list is kept. */
  policies_sentence: string;
  looks: List<Look>;
  roles: List<Role>;
  limits: List<Limit>;
  actions: List<Action>;
  precedence: List<string>;
  rules: List<Rule>;
}
