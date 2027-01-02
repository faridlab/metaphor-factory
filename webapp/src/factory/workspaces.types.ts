/** What `/api/v1/workspaces` answers: every workspace and space in the registry. Unknown values are null. */
import type { Money, Option } from "./api";

export interface List<T> {
  items: T[];
  total: number;
}

export interface Counts {
  runs_moving: number | null;
  decisions_waiting: number | null;
  /** Calls started today. With no calls the amount is a known zero. */
  spend_today: Money;
}

export interface SignIn {
  /** Whose sign-in the space uses: its own folder, a connected space's, the machine's, or none it may use. */
  source: "own" | "shared" | "machine" | "refused";
  /** The space the selection belongs to, as "workspace/space". */
  space: string | null;
  message: string;
  /** Other spaces on the same sign-in, as "workspace/space". */
  also_used_by: string[];
}

export interface Space extends Counts {
  name: string;
  folder: string;
  folder_state: { code: string; sentence: string };
  tracker: string | null;
  sign_in: SignIn;
}

/** `from` uses `to`; both are space names of one workspace. */
export interface Connection {
  from: string;
  to: string;
  reason: string;
  shares_memory: boolean;
  shares_sign_in: boolean;
  disconnect: { command: string };
}

export interface Workspace extends Counts {
  name: string;
  /** Null for your own work. */
  client: string | null;
  spaces: List<Space>;
  connections: List<Connection>;
}

/** Codes for what is kept apart; the page puts them in words. */
export interface Separation {
  code: string;
  memory: string;
  sign_ins: string;
  rules: string;
  cost: string;
}

/** A provider pause. `name` is "codex" for the machine sign-in, "codex (harbour/invoices)" for a space's own. */
export interface Paused {
  name: string;
  sentence: string;
  retry_at: string | null;
}

/** Something on one space that the spaces using it may feel. */
export interface Reach {
  workspace: string;
  changed: string;
  used_by: string[];
  kind: "incident" | "release";
  incident: number | null;
  title: string;
  detail: string | null;
  /** Whether a space that uses it is affected; null while nobody knows. */
  affected: boolean | null;
}

export interface Change {
  code: string;
  label: string;
  sentence: string;
  command: string;
}

export interface Workspaces {
  workspaces: List<Workspace>;
  /** Work that no registered space can be given. */
  unassigned: Counts;
  separation: Separation;
  paused: List<Paused>;
  /** Null when this version does not work out which changes reach another space. */
  reaches: List<Reach> | null;
  /** The ways to add, each with the command to run in a terminal. */
  add: Option[];
  change: Change[];
}
