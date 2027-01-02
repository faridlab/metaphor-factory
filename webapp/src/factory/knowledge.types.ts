/** What `/api/v1/knowledge` sends: what agents read, remember, looked up and claimed, for one project. */
import type { Option } from "./api";

export interface List<T> {
  items: T[];
  total: number;
}

export interface Said {
  code: string;
  sentence: string;
}

/** One thing on Needs you that comes from here. It is decided there, never on this page. */
export interface Waiting {
  code: string;
  /** Which card it belongs to; `notes` has no card of its own. */
  about: "report" | "sources" | "memories" | "gaps" | "notes";
  kind: "blocking" | "suggestion";
  urgency: "high" | "medium" | "low" | null;
  since: string | null;
  title: string;
  detail: string;
  question: string;
  options: Option[];
}

export interface Source {
  code: string;
  name: string;
  /** "workspace/project", or null when the record does not say. */
  project: string | null;
  /** What is in it, as words: "38 pages". Null when not counted. */
  holds: string | null;
  read_at: string | null;
  /** Null when it is not known whether the source changed since it was read. */
  stale: boolean | null;
  changes_since_read: number | null;
  /** Null when nothing switches the source on or off. */
  on: boolean | null;
}

export interface Passage {
  source: string;
  quote: string;
  used: boolean;
  /** As judged by the search. */
  closeness: Said;
  /** 0 to 100, or null when the search gives none. */
  score: number | null;
  /** Set when the passage comes from a copy that is out of date. */
  from_read_at: string | null;
}

export interface Lookup {
  run_id: number;
  tracker: string;
  issue: number;
  title: string | null;
  at: string | null;
  question: string;
  passages: List<Passage>;
  answer: { text: string; written_by: "model" | "person"; rests_on: string[] } | null;
}

export interface Memory {
  code: string;
  text: string;
  project: string | null;
  status: {
    code: "confirmed" | "old" | "in_doubt" | "suggestion" | "unreadable";
    sentence: string;
  };
  learned_by: "agent" | "person";
  agent: string | null;
  learned_at: string | null;
  /** Null: no person has accepted it, so agents are given it marked as a guess. */
  accepted_by: string | null;
  times_used: number | null;
  run_id: number | null;
  tracker: string | null;
  issue: number | null;
  used_by: { who: string; times: number }[] | null;
  came_from: { relation: string; label: string; detail: string }[];
  /** The check that would enforce it; null when none is planned. */
  check: Said | null;
  note: string | null;
  options: Option[];
}

/** What one role told another when it passed work on. */
export interface Handover {
  run_id: number;
  tracker: string;
  issue: number;
  project: string | null;
  from: string;
  to: string;
  at: string | null;
  summary: string;
}

export interface Claim {
  text: string;
  verdict: "supported" | "contradicted" | "no_source";
  source: string;
}

export interface Report {
  incident: number;
  title: string;
  written_by: string | null;
  written_at: string | null;
  checked_by: "model" | "person" | null;
  checked_by_person: string | null;
  claims: List<Claim>;
  blocks: string | null;
}

export interface Gaps {
  since: string | null;
  lookups: number | null;
  questions: List<{ question: string; times: number; asked_by: string[] }>;
}

export interface Start {
  reading: List<{
    code: string;
    name: string;
    holds: string | null;
    warning: string | null;
    /** Where in the console it can be read; null when the console has no page for it. */
    opens: "sources" | "memories" | "claims" | "team" | null;
  }>;
  may: List<{ what: string; allowed: boolean; who: string | null }>;
  /** A null name is the owner. `waiting` is what waits on the person; null when not known. */
  people: List<{ name: string | null; about: string; waiting: string[] | null }>;
  today: List<{ tone: "bad" | "warn"; sentence: string; detail: string | null }>;
}

export interface Knowledge {
  /** Null when the entries belong to more than one project, or it is not recorded. */
  scope: { workspace: string; project: string } | null;
  /** Null when nothing records what waits on the owner from here. */
  waiting: List<Waiting> | null;
  sources: List<Source>;
  lookup: Lookup | null;
  memories: List<Memory> & { new_this_week: number | null };
  handovers: List<Handover>;
  report: Report | null;
  gaps: Gaps | null;
  start: Start | null;
}
