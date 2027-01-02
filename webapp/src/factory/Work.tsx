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
import shared from "./factory.module.css";
import s from "./work.module.css";
import {
  durationText,
  runLabel,
  type Work as WorkData,
  type WorkRun,
  type WorkStage,
  workAddress,
  workSummary,
} from "./workData";

/** How often the page asks again while it is in view. */
const EVERY = 30_000;

const RISKS = {
  high: { tone: "bad", label: "High risk" },
  medium: { tone: "warn", label: "Medium risk" },
  low: { tone: "neutral", label: "Low risk" },
} as const;

/** The mark beside a stage's name. A stage the page does not know gets the quiet one. */
const DOTS: Record<string, string> = {
  in_progress: "var(--bb-good)",
  checks: "var(--bb-good)",
  review: "var(--bb-ink)",
  approval: "var(--bb-warn)",
  done: "var(--bb-ink)",
};

/** The project chosen in the page's own address. The router reads a name made of digits as a number. */
function useProject(): [string | null, (project: string | null) => void] {
  const { project } = useSearch({ strict: false }) as { project?: unknown };
  const navigate = useNavigate();
  const chosen = project === undefined || project === "" ? null : String(project);
  const choose = (next: string | null) =>
    void navigate({
      to: "/work" as never,
      search: (next === null ? {} : { project: next }) as never,
    });
  return [chosen, choose];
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
  const agent = [run.role, run.provider].filter(Boolean).join(" · ");
  const risk = run.risk ? RISKS[run.risk] : undefined;
  return (
    <Link className={s.card} to={"/run" as never} search={{ id: run.run_id } as never}>
      <span className={s.label}>{runLabel(run)}</span>
      {run.title ? <span className={s.title}>{run.title}</span> : null}
      {place ? <span className={s.quiet}>{place}</span> : null}
      {agent ? <span className={s.quiet}>{agent}</span> : null}
      <span className={s.quiet}>Time in stage: {durationText(run.in_stage_seconds)}</span>
      {risk ? <StatusPill status={risk.label} tone={risk.tone} /> : null}
      {run.decision ? (
        <span className={s.held}>
          <StatusPill status="Waits for you" tone="warn" />
          <span>{run.decision.sentence}</span>
        </span>
      ) : null}
      {run.held ? (
        <span className={s.held}>
          <StatusPill status="Held" tone="warn" />
          <span>{run.held.sentence}</span>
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
  const [project, choose] = useProject();
  const { data, error, refetch, isPlaceholderData } = useQuery({
    queryKey: ["factory", "work", project],
    queryFn: ({ signal }) => readFactory<WorkData>(workAddress(project), signal),
    refetchInterval: EVERY,
    // Another project's board stays, dimmed, until the chosen one has been read.
    placeholderData: keepPreviousData,
  });

  const work = data?.data;
  return (
    <Page
      title="Work"
      width="full"
      sub={work && !isPlaceholderData ? workSummary(work.stages, project) : undefined}
    >
      <Projects projects={work?.projects} chosen={project} onChoose={choose} />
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
      {data ? <p className={shared.quiet}>Read {formatDateTime(data.readAt)}</p> : null}
    </Page>
  );
}
