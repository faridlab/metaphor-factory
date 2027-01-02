/** The answer of the `work` address, and the words the Work page makes from it. */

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
  held: { code: string; sentence: string } | null;
  /** Set when the run waits for the owner. */
  decision: { code: string; sentence: string } | null;
  risk: "high" | "medium" | "low" | null;
}

export interface WorkStage {
  code: string;
  label: string;
  items: WorkRun[];
  total: number;
}

export interface Work {
  filter: { project: string | null };
  projects: { items: string[]; total: number };
  stages: WorkStage[];
}

/** The address of the board, for all projects or one. */
export function workAddress(project: string | null): string {
  return project === null ? "work" : `work?project=${encodeURIComponent(project)}`;
}

export function runLabel(run: Pick<WorkRun, "tracker" | "issue">): string {
  return `${run.tracker} #${run.issue}`;
}

/** Whole seconds as the two largest units: "12 min", "2 h 32 min", "3 d 4 h". */
export function durationText(seconds: number | null): string {
  if (seconds === null) return "not known";
  if (seconds < 60) return "under a minute";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return minutes % 60 ? `${hours} h ${minutes % 60} min` : `${hours} h`;
  const days = Math.floor(hours / 24);
  return hours % 24 ? `${days} d ${hours % 24} h` : `${days} d`;
}

/** The line under the title. The totals count every run, also those the answer does not list. */
export function workSummary(stages: WorkStage[], project: string | null): string {
  let open = 0;
  let done = 0;
  for (const stage of stages) {
    if (stage.code === "done") done += stage.total;
    else open += stage.total;
  }
  return `${open} open, ${done} done${project === null ? "" : ` in ${project}`}.`;
}
