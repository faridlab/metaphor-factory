/**
 * The answer of the `tools` data address: which access the Factory holds and when it ends, how much a build may do
 * without asking, and what was held back. It never carries a secret or a sign-in value, only facts about them.
 * Null means the program does not record it.
 */
import type { Said } from "./api";
import type { List } from "./team.types";

export type { List };

/** One way to answer. The page only shows it; it is decided on Needs you. */
export interface Choice {
  label: string;
  sentence: string;
  recommended: boolean;
  /** Why it is recommended; null on the others. */
  reason: string | null;
}

export interface Recommendation {
  label: string;
  reason: string;
}

/** Something on this page that also waits on Needs you. The most urgent comes first. */
export interface Look {
  code: string;
  sentence: string;
  detail: string | null;
  section: "signins" | "held";
  recommended: Recommendation | null;
}

export interface SignIn {
  id: string;
  service: string;
  workspace: string;
  /** Null: every project of the workspace. */
  project: string | null;
  /** Where the sign-in comes from: own, shared, machine or refused. */
  source: Said;
  /** Set while the provider is paused for this sign-in. */
  paused: { sentence: string; until: string | null } | null;
  given_by: string | null;
  given_at: string | null;
  /** Null: the end is not known. */
  ends_at: string | null;
  /** How often it has been used; null when uses are not counted. */
  uses: number | null;
  /** What stops when it ends. */
  on_end: string | null;
  may: { action: string; allowed: boolean }[];
  /** The roles whose work it was used for; null when that is not recorded. */
  used_by: List<{ role: string; provider: string | null; uses: number | null }> | null;
  /** The last uses, newest first. */
  recent: List<{
    at: string;
    sentence: string;
    run_id: number | null;
    tracker: string | null;
    issue: number | null;
  }>;
  /** The ways to answer when it is about to end, else empty. */
  options: Choice[];
}

export interface RoleAccess {
  role: string;
  /** One entry for each sign-in the role has something to say about; `sentence` is "No" or "Never" when shut. */
  access: { sign_in: string; sentence: string; allowed: boolean }[];
}

export type ModeCode = "ask_first" | "edit_files" | "full_access";

export interface Mode {
  code: ModeCode;
  label: string;
  sentence: string;
  /** How often a build would have stopped in the run the estimate is from; null without one. */
  stops: number | null;
  recommended: boolean;
  reason: string | null;
}

/** `code` is `goes_on`, `asks`, `asks_owner`, `off` or `never`. */
export type Answer = Said;

export interface ModeAction {
  code: string;
  action: string;
  by_mode: Record<ModeCode, Answer>;
  /** What applies now, after the other settings. */
  now: Answer;
}

export interface AccessMode {
  /** Null: not known. */
  current: ModeCode | null;
  modes: Mode[];
  estimate: {
    run_id: number;
    tracker: string;
    issue: number;
    steps: number;
    waited: number;
    sentence: string;
  } | null;
  actions: List<ModeAction>;
  /** What asks a person in every mode. */
  locked: List<string>;
  precedence: List<string>;
}

export interface Tool {
  code: string;
  label: string;
  sentence: string;
  state: "on" | "off" | "locked";
  /** What it can change; null when that is not recorded. */
  access: "read" | "read_write" | "write" | null;
  asks: boolean | null;
  warning: string | null;
}

export interface RoleTools {
  role: Said;
  note: string | null;
  /** Empty: the role has no tools. */
  groups: { code: string; label: string; tools: Tool[] }[];
}

export interface Connection {
  code: string;
  name: string;
  sentence: string;
  /** Null: not known. */
  connected: boolean | null;
  open_items: number | null;
}

export interface ToolServer {
  code: string;
  name: string;
  state: "on" | "off" | "locked" | null;
  tools: number | null;
  /** How many of them can change something. */
  writes: number | null;
  note: string | null;
}

export interface Finder {
  name: string | null;
  role: string | null;
}

/** An output stopped before it left. It carries the kind, the place and at most a masked tail, never the value. */
export interface HeldOutput {
  id: string;
  kind: "secret" | "personal_data";
  label: string;
  found_by: Finder;
  found_at: string;
  run_id: number | null;
  tracker: string | null;
  issue: number | null;
  location: { file: string; line: number | null } | null;
  /** The last characters, at most four; null when none may be shown. */
  masked_tail: string | null;
  /** How many records it holds, for personal data. */
  count: number | null;
  destination: { sentence: string; warning: string | null } | null;
  left_machine: boolean | null;
  blocks: string | null;
  options: Choice[];
}

/** Text in something an agent read that tried to tell it what to do. It is never released. */
export interface PlantedInstruction {
  id: string;
  found_by: Finder;
  found_at: string;
  run_id: number | null;
  tracker: string | null;
  issue: number | null;
  source: string;
  /** The text around the passage, and the passage itself, all drawn as plain text. */
  before: string;
  passage: string;
  after: string;
  hidden_as: string | null;
  sender: string | null;
  state: Said;
  risks: { label: string; sentence: string }[];
  /** What is left to check; decided on Needs you. */
  follow_up: { sentence: string; recommended: Recommendation | null } | null;
}

export interface AccessRequest {
  id: string;
  asks: string;
  who: Finder;
  run_id: number | null;
  tracker: string | null;
  issue: number | null;
  purpose: string;
  /** Where the reason comes from, such as written by a model and not checked. */
  reason_source: string;
  reads: string | null;
  cannot: string | null;
  how: string | null;
  durations: { label: string; recommended: boolean; reason: string | null }[];
  options: Choice[];
}

export interface Tools {
  looks: List<Look> | null;
  sign_ins: List<SignIn>;
  role_access: List<RoleAccess>;
  access_mode: AccessMode | null;
  role_tools: List<RoleTools>;
  connections: List<Connection>;
  tool_servers: List<ToolServer>;
  held: {
    window_hours: number;
    /** How many were reviewed in that window; null when not counted. */
    reviewed: number | null;
    outputs: List<HeldOutput>;
    instructions: List<PlantedInstruction>;
  } | null;
  requests: {
    waiting: List<AccessRequest>;
    /** What every request must say. */
    requirements: List<{ part: string; rule: string }>;
    unanswered: string;
    ending_early: string;
    /** Requests in the last 30 days; null when none are recorded yet. */
    last_30_days: number | null;
  } | null;
}
