import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { Chip, Dot } from "@/components/controls";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { StatusPill } from "@/components/primitives";
import { formatDateTime } from "@/lib/format";
import { readFactory } from "./api";
import { Attention, durationText, EVERY, runNumbers } from "./common";
import shared from "./factory.module.css";
import s from "./work.module.css";
import {
  type Only,
  type Work as WorkData,
  type WorkRun,
  type WorkStage,
  workAddress,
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

function RunCard({ run }: { run: WorkRun }) {
  const place = [run.project, run.workspace].filter(Boolean).join(" · ");
  const worker = [run.role, run.provider].filter(Boolean).join(" · ");
  const failed = run.state?.code === "failed";
  return (
    <Link className={s.card} to={"/run" as never} search={{ id: run.run_id } as never}>
      <span className={s.label}>{runNumbers(run)}</span>
      {run.title ? <span className={s.title}>{run.title}</span> : null}
      {place ? <span className={s.quiet}>{place}</span> : null}
      {worker ? <span className={s.quiet}>{worker}</span> : null}
      <span className={s.quiet}>Time in stage: {durationText(run.in_stage_seconds)}</span>
      {run.risk ? <Attention risk={run.risk} /> : null}
      {run.decision ? (
        <span className={s.held}>
          <StatusPill status="Waiting on you" tone="warn" />
          <span>{run.decision.sentence}</span>
        </span>
      ) : null}
      {run.held ? (
        <span className={s.held}>
          <StatusPill status="Held" tone="warn" />
          <span>{run.held.sentence}</span>
          {run.held.binds ? <span className={s.quiet}>{run.held.binds}</span> : null}
        </span>
      ) : null}
      {run.stuck ? (
        <span className={s.bad}>
          <StatusPill status="Stuck" tone="bad" />
          <span>{run.stuck.sentence}</span>
        </span>
      ) : null}
      {run.state ? (
        <span className={failed ? s.bad : s.held}>
          {failed ? <StatusPill status="Failed" tone="bad" /> : null}
          <span>{run.state.sentence}</span>
        </span>
      ) : null}
    </Link>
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
        <span className={s.quiet}>{stage.total}</span>
      </h2>
      {stage.items.map((run) => (
        <RunCard key={run.run_id} run={run} />
      ))}
      {stage.total === 0 ? <span className={s.note}>No runs</span> : null}
      {more > 0 ? <span className={s.note}>and {more} more</span> : null}
    </section>
  );
}

export function Work() {
  const { project, only, choose } = useFilters();
  const { data, error, refetch, isPlaceholderData } = useQuery({
    queryKey: ["factory", "work", project, only],
    queryFn: ({ signal }) => readFactory<WorkData>(workAddress(project, only), signal),
    refetchInterval: EVERY,
    // Another project's board stays, dimmed, until the chosen one has been read.
    placeholderData: keepPreviousData,
  });

  const work = data?.data;
  return (
    <Page
      title="Work"
      width="full"
      sub={work && !isPlaceholderData ? workSummary(work.stages, project, only) : undefined}
    >
      <div className={s.filters}>
        <Projects
          projects={work?.projects}
          chosen={project}
          onChoose={(next) => choose({ project: next, only })}
        />
        <States chosen={only} onChoose={(next) => choose({ project, only: next })} />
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
      {work?.not_shown ? (
        <p className={shared.quiet}>
          Not shown here: {work.not_shown.cancelled} cancelled, {work.not_shown.replaced} replaced.
        </p>
      ) : null}
      {data ? <p className={shared.quiet}>Read {formatDateTime(data.readAt)}</p> : null}
    </Page>
  );
}
