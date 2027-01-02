/** The answer of the releases view, `api/v1/releases`. Unknown values are null. */
import type { Said } from "./api";
import type { List } from "./now.types";

export interface ReleaseItem {
  issue: number;
  tracker: string | null;
  run_id: number | null;
  title: string | null;
  commit: string;
  kind: Said;
}

export interface GateResult {
  name: string;
  label: string;
  outcome: Said;
}

/** One of the two signatures a release needs before it reaches production. */
export interface SignedStep {
  code: "release_approval" | "deployment_approval";
  label: string;
  target: string | null;
  state: Said;
  by: string | null;
  signed_at: string | null;
}

export interface Fix {
  incident: number;
  run_id: number | null;
  title: string | null;
}

export interface Prepared {
  repository: string;
  project: string | null;
  workspace: string | null;
  version: string;
  previous_version: string | null;
  tag: string;
  commit: string;
  digest: string;
  state: Said;
  /** No time of verification is recorded: the evidence and signature are checked when a deployment starts. */
  checked_at: null;
  contents: List<ReleaseItem>;
  files: List<{ name: string; size_bytes: number; sha256: string }>;
  gates: List<GateResult>;
  /** Null until a deployment reads it. */
  database: Said | null;
  hotfixes: Said & List<Fix>;
  steps: SignedStep[];
  check_command: string;
}

export interface WayBack {
  /** True only when the program proposes it; it is then decided on "Needs you". */
  offered: boolean;
  sentence: string;
  returns: string;
  loses: string;
  /** Null when not known. */
  removes_fixes: List<Fix> | null;
}

export interface Deployment {
  target: string;
  kind: "production" | "test";
  environment: string | null;
  repository: string;
  project: string | null;
  workspace: string | null;
  version: string;
  previous_version: string | null;
  digest: string;
  phase: Said;
  started_at: string | null;
  duration_seconds: number | null;
  backup_finished_at: string | null;
  database: Said;
  approved_by: string | null;
  checked_at: null;
  /** Set for the newest deployment only. */
  way_back: WayBack | null;
}

export interface PastRelease {
  repository: string;
  version: string;
  approved_at: string | null;
  approved_by: string | null;
  outcome: Said;
}

export interface WeeklyRepository {
  repository: string;
  status: Said;
  revision: string | null;
  checked_at: string | null;
  gates: List<GateResult>;
}

export interface Releases {
  prepared: List<Prepared>;
  deployments: List<Deployment>;
  past: List<PastRelease>;
  weekly: { week_of: string; repositories: List<WeeklyRepository> } | null;
}
