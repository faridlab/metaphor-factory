/** The answer of the `work` address, and the words the Work page makes from it. */
import type { Said, Stuck } from "./api";

export interface WorkRun {
  run_id: number;
  tracker: string;
  issue: number;
  title: string | null;
  project: string | null;
  workspace: string | null;
  role: string | null;
  provider: string | null;
  in_stage_seconds: number | null;
  updated_at: string | null;
  /** Set only when the Factory or a limit stopped the run. */
  held: Said | null;
  /** Set when the run waits for the owner. */
  decision: Said | null;
  risk: "high" | "medium" | "low" | null;
  stuck: Stuck | null;
  /** A state the other fields do not say: failed, or what an approved run has ready. */
  state: Said | null;
}

export interface WorkStage {
  code: string;
  label: string;
  items: WorkRun[];
  total: number;
}

/** The board narrowed to the runs in one state. */
export type Only = "waiting_on_you" | "held";

export interface Work {
  filter: { project: string | null; only: Only | null };
  projects: { items: string[]; total: number };
  stages: WorkStage[];
  /** Runs the board leaves out. */
  not_shown: { cancelled: number; replaced: number } | null;
}

/** The address of the board, for all projects or one, and for all runs or those in one state. */
export function workAddress(project: string | null, only: Only | null = null): string {
  const query = [
    project === null ? null : `project=${encodeURIComponent(project)}`,
    only === null ? null : `only=${only}`,
  ].filter(Boolean);
  return query.length ? `work?${query.join("&")}` : "work";
}

/** The runs that are not yet approved. */
export const openRuns = (stages: WorkStage[]) =>
  stages.reduce((sum, stage) => sum + (stage.code === "approved" ? 0 : stage.total), 0);

/** The line under the title. The totals count every run, also those the answer does not list. */
export function workSummary(
  stages: WorkStage[],
  project: string | null,
  only: Only | null,
): string {
  const open = openRuns(stages);
  const approved = stages.find((stage) => stage.code === "approved")?.total ?? 0;
  const where = project === null ? "" : ` in ${project}`;
  if (only === "waiting_on_you") return `${open} waiting on you${where}.`;
  if (only === "held") return `${open} held${where}.`;
  return `${open} open, ${approved} approved${where}.`;
}
