import { IconCircleCheck, IconRobot } from "@tabler/icons-react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { Chip, Dot } from "@/components/controls";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { formatDateTime } from "@/lib/format";
import { durationText, NewWorkNotice, runNumbers, useDecisions, useWork } from "./common";
import s from "./work.module.css";
import {
  type Only,
  type Work as WorkData,
  type WorkRun,
  type WorkStage,
  workSummary,
} from "./workData";

/** The mark beside a stage's name. A stage the page does not know gets the quiet one. */
const DOTS: Record<string, string> = {
  in_progress: "var(--bb-good)",
  checks: "var(--bb-good)",
  review: "var(--bb-ink)",
  approval: "var(--bb-warn)",
  approved: "var(--bb-ink)",
};

/** The filters chosen in the page's own address. The router reads a name made of digits as a number. */
function useFilters() {
  const search = useSearch({ strict: false }) as { project?: unknown; only?: unknown };
  const navigate = useNavigate();
  const project =
    search.project === undefined || search.project === "" ? null : String(search.project);
  const only: Only | null =
    search.only === "waiting_on_you" || search.only === "held" ? search.only : null;
  const choose = (next: { project: string | null; only: Only | null }) =>
    void navigate({
      to: "/work" as never,
      search: {
        ...(next.project === null ? {} : { project: next.project }),
        ...(next.only === null ? {} : { only: next.only }),
      } as never,
    });
  return { project, only, choose };
}

const STATES: [Only, string][] = [
  ["waiting_on_you", "Waiting on me"],
  ["held", "Held"],
];

function States({
  chosen,
  onChoose,
}: {
  chosen: Only | null;
  onChoose: (only: Only | null) => void;
}) {
  return (
    <fieldset className={s.filter}>
      <legend className={s.hidden}>State</legend>
      {STATES.map(([code, name]) => (
        <Chip
          key={code}
          active={chosen === code}
          onClick={() => onChoose(chosen === code ? null : code)}
        >
          {name}
        </Chip>
      ))}
    </fieldset>
  );
}

function Projects({
  projects,
  chosen,
  onChoose,
}: {
  projects: WorkData["projects"] | undefined;
  chosen: string | null;
  onChoose: (project: string | null) => void;
}) {
  const listed = projects?.items ?? [];
  // The chosen project stays in sight when the answer does not list it, or when nothing could be read.
  const names = chosen !== null && !listed.includes(chosen) ? [...listed, chosen] : listed;
  const more = projects ? projects.total - listed.length : 0;
  return (
    <fieldset className={s.filter}>
      <legend className={s.hidden}>Project</legend>
      <Chip active={chosen === null} onClick={() => onChoose(null)}>
        All projects
      </Chip>
      {names.map((name) => (
        <Chip key={name} active={chosen === name} onClick={() => onChoose(name)}>
          {name}
        </Chip>
      ))}
      {more > 0 ? <span className={s.quiet}>and {more} more</span> : null}
      {projects?.total === 0 ? <span className={s.quiet}>No projects recorded</span> : null}
    </fieldset>
  );
}

/** These two are read and decided where their evidence is, which the card itself opens. */
const DECIDED_ON_THE_RUN = ["approval", "technical_plan"];

const RISK = { high: s.bad, medium: s.warn, low: s.quiet };

function RunCard({ run, approved }: { run: WorkRun; approved: boolean }) {
  const place = [run.project, run.workspace].filter(Boolean).join(" · ");
  const worker = [run.role, run.provider].filter(Boolean).join(" · ");
  const failed = run.state?.code === "failed";
  const onNeedsYou = run.decision
    ? !DECIDED_ON_THE_RUN.includes(run.decision.code)
    : run.held?.code === "limit";
  return (
    <li className={s.card}>
      <Link className={s.open} to={"/run" as never} search={{ id: run.run_id } as never}>
        <span className={s.title}>
          {approved ? <IconCircleCheck className={s.tick} size={15} aria-hidden /> : null}
          <span>{run.title ?? runNumbers(run)}</span>
        </span>
        {run.title ? <span className={s.meta}>{runNumbers(run)}</span> : null}
        {place ? <span className={s.meta}>{place}</span> : null}
        <span className={s.meta}>Time in stage: {durationText(run.in_stage_seconds)}</span>
        {run.risk ? <span className={RISK[run.risk]}>Needs attention: {run.risk}</span> : null}
        {run.decision ? (
          <span className={s.warn}>Waiting on you: {run.decision.sentence}</span>
        ) : null}
        {run.held ? <span className={s.warn}>Held: {run.held.sentence}</span> : null}
        {run.held?.binds ? <span className={s.meta}>{run.held.binds}</span> : null}
        {run.stuck ? <span className={s.bad}>Stuck: {run.stuck.sentence}</span> : null}
        {run.state ? (
          <span className={failed ? s.bad : s.meta}>
            {failed ? "Failed: " : null}
            {run.state.sentence}
          </span>
        ) : null}
        {worker ? (
          <span className={s.worker}>
            <span className={s.bot} aria-hidden>
              <IconRobot size={13} stroke={1.5} />
            </span>
            <span>{worker}</span>
          </span>
        ) : null}
      </Link>
      {onNeedsYou ? (
        <Link className={s.decide} to={"/" as never}>
          Decide on Needs you
        </Link>
      ) : null}
    </li>
  );
}

function Stage({ stage }: { stage: WorkStage }) {
  const more = stage.total - stage.items.length;
  return (
    <section className={s.column} aria-label={stage.label}>
      <h2 className={s.head}>
        <span className={s.name}>
          <Dot color={DOTS[stage.code] ?? "var(--bb-muted)"} />
          {stage.label}
        </span>
        <span className={s.count}>{stage.total}</span>
      </h2>
      {stage.items.length ? (
        <ul className={s.cards}>
          {stage.items.map((run) => (
            <RunCard key={run.run_id} run={run} approved={stage.code === "approved"} />
          ))}
        </ul>
      ) : null}
      {stage.total === 0 ? <span className={s.note}>No runs</span> : null}
      {more > 0 ? <span className={s.note}>and {more} more</span> : null}
    </section>
  );
}

/** How many runs the board counts, and how many it leaves out. */
function shownText(work: WorkData): string {
  const total = work.stages.reduce((sum, stage) => sum + stage.total, 0);
  const narrowed = work.filter.project !== null || work.filter.only !== null;
  const left = work.not_shown
    ? ` · not shown: ${work.not_shown.cancelled} cancelled, ${work.not_shown.replaced} replaced`
    : "";
  return `Showing ${narrowed ? "" : "all "}${total}${left}`;
}

export function Work() {
  const { project, only, choose } = useFilters();
  const { data, error, refetch, isPlaceholderData } = useWork(project, only);

  const newWork = useDecisions().data?.data.new_work;

  const work = data?.data;
  return (
    <Page
      title="Work"
      width="full"
      sub={work && !isPlaceholderData ? workSummary(work.stages, project, only) : undefined}
      actions={data ? <p className={s.read}>Read {formatDateTime(data.readAt)}</p> : undefined}
    >
      <NewWorkNotice newWork={newWork} />
      <div className={s.filters}>
        <Projects
          projects={work?.projects}
          chosen={project}
          onChoose={(next) => choose({ project: next, only })}
        />
        <States chosen={only} onChoose={(next) => choose({ project, only: next })} />
        {work && !isPlaceholderData ? <p className={s.shown}>{shownText(work)}</p> : null}
      </div>
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <LoadError error={error} what="work" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the work" /> : null}
      {work ? (
        <div className={s.frame} aria-busy={isPlaceholderData}>
          <div className={s.board}>
            {work.stages.map((stage) => (
              <Stage key={stage.code} stage={stage} />
            ))}
          </div>
        </div>
      ) : null}
      {work?.stages.some((stage) => stage.code === "approved") ? (
        <p className={s.read}>Approved means accepted, not released.</p>
      ) : null}
    </Page>
  );
}
