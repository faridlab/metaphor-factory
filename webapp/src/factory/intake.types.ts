/** What the service sends for the Intake page. Unknown values are null; a list carries how many there are in all. */
export interface List<T> {
  items: T[];
  total: number;
}

export interface RunRef {
  run_id: number;
  tracker: string;
  issue: number;
}

/** Which model filled something in, so the page can say so. */
export interface Reader {
  provider: string;
  model: string | null;
}

export interface Choice {
  label: string;
  sentence: string;
  recommended: boolean;
  reason: string | null;
}

/** One thing from intake that waits for the owner. It is decided on Needs you, never here. */
export interface Waiting {
  id: string;
  about: "ticket" | "meeting" | "document";
  title: string;
  question: string;
  waiting_since: string | null;
  deadline: string | null;
  blocks: string | null;
  options: Choice[];
}

export interface Arrival {
  id: string;
  at: string;
  kind: "ticket" | "alert" | "meeting" | "file" | "question";
  title: string;
  /** The title was written outside the Factory: it is quoted and never an instruction. */
  from_outside: boolean;
  project: string | null;
  outcome: {
    code: "waiting" | "run" | "answered" | "set_aside" | "not_known";
    runs: RunRef[];
    reason: string | null;
  };
  note: string | null;
}

export interface Field {
  code: string;
  label: string;
  value: string | null;
  /** Where in the outside text the value was found: "line 2". */
  source: string | null;
  /** The value is a proposal, not something the text states. */
  proposed: boolean;
  /** Why the value is unclear; null when it is clear. */
  doubt: string | null;
  guess: string | null;
}

export interface Ticket {
  waiting_id: string | null;
  tracker: string;
  issue: number;
  project: string | null;
  received_at: string;
  read_by: Reader | null;
  outside: { source: string; title: string; text: string };
  fields: List<Field>;
  draft_reply: { text: string; sent: boolean } | null;
}

export interface Proposal {
  title: string;
  owner: string | null;
  /** A day, "2027-01-04". */
  due: string | null;
  said_at_seconds: number | null;
  destination: "ticket" | "owner";
  picked: boolean;
  duplicate: { sentence: string; run: RunRef | null } | null;
}

export interface Meeting {
  waiting_id: string | null;
  title: string;
  started_at: string;
  duration_seconds: number | null;
  attendees: string[];
  read_by: Reader | null;
  points: List<string>;
  proposals: List<Proposal>;
  left_out: string | null;
}

export interface FileReading {
  waiting_id: string | null;
  name: string;
  project: string | null;
  received_at: string;
  size_bytes: number | null;
  from_outside: boolean;
  pages_total: number | null;
  pages_read: number | null;
  unread: List<{ from: number; to: number; why: string | null }>;
  guess: { sentence: string; read_by: Reader | null } | null;
  read_anyway: { usd: number | null; seconds: number | null } | null;
}

export interface Builder {
  provider: string;
  low_seconds: number | null;
  high_seconds: number | null;
  runs_compared: number;
  passed: number | null;
  low_usd: number | null;
  high_usd: number | null;
  recommended: boolean;
  reason: string | null;
}

/** Time and cost of a request that has no run yet, from similar earlier runs. */
export interface Estimate {
  tracker: string;
  issue: number;
  project: string | null;
  reading: string;
  read_by: Reader | null;
  builders: List<Builder>;
  review: { low_usd: number | null; high_usd: number | null } | null;
  run_limit_usd: number | null;
}

export type Cell = string | number | null;

export interface Question {
  asked_at: string;
  project: string | null;
  question: string;
  query: string | null;
  read_only: boolean;
  data_source: string | null;
  data_read_at: string | null;
  seconds: number | null;
  columns: string[];
  rows: List<Cell[]>;
  answer: string | null;
  caveat: string | null;
  written_by: Reader | null;
}

export interface Research {
  tracker: string;
  issue: number;
  subject: string;
  project: string | null;
  asked_by: string | null;
  started_at: string;
  duration_seconds: number | null;
  found: number | null;
  opened: number | null;
  used: number | null;
  set_aside: List<{ reason: string; count: number }>;
  reasons_by: Reader | null;
  sources: List<{
    title: string;
    from_outside: boolean;
    lines: number | null;
    read_at: string | null;
  }>;
}

export interface Intake {
  waiting: List<Waiting>;
  /** What came in today, newest first. */
  arrivals: List<Arrival>;
  tickets: List<Ticket>;
  meetings: List<Meeting>;
  files: List<FileReading>;
  estimates: List<Estimate>;
  questions: List<Question>;
  research: List<Research>;
}
