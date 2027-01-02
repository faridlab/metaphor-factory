import { Anchor } from "@mantine/core";
import { IconRobot, IconUser } from "@tabler/icons-react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { type ReactNode, useEffect, useState } from "react";
import { Chip } from "@/components/controls";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime, toZonedInput } from "@/lib/format";
import {
  Attention,
  costNote,
  dollars,
  durationText,
  earlierRuns,
  FoldedCommand,
  NOT_KNOWN,
  RunLink,
  rangeText,
  runLabel,
  runNumbers,
  since,
  useNow,
  words,
} from "./common";
import s from "./now.module.css";
import type {
  Failed,
  Held,
  List,
  Moving,
  Now,
  Overlap,
  Provider,
  Queued,
  SharedWork,
  WaitingOnYou,
} from "./now.types";

/** Above this many runs that move or wait on the owner, the page shows counts and groups instead of cards. */
const BUSY_ABOVE = 12;

/** The seconds passed since the answer arrived, counted on this device's clock. Stands still unless `running`. */
function useSecondsSince(arrivedAt: number, running: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!running) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [running]);
  return running ? Math.max(0, Math.floor((now - arrivedAt) / 1000)) : 0;
}

function More({ list, what }: { list: List<unknown>; what?: string }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? (
    <p className={s.more}>
      and {rest} more{what ? ` ${what}` : ""}
    </p>
  ) : null;
}

/** One card holding a list, with what it says when the list is empty. */
function Section<T>({
  id,
  title,
  list,
  empty,
  children,
}: {
  id?: string;
  title: string;
  list: List<T>;
  empty: string;
  children: (item: T) => ReactNode;
}) {
  return (
    <Card id={id} aria-label={title}>
      <div className={s.section}>
        <h2 className={s.heading}>
          {title} {list.total > 0 ? <span className={s.count}>{list.total}</span> : null}
        </h2>
        {list.total === 0 ? (
          <p className={s.quiet}>{empty}</p>
        ) : (
          <>
            <ul className={s.list}>{list.items.map(children)}</ul>
            <More list={list} />
          </>
        )}
      </div>
    </Card>
  );
}

/** Both numbers of the run, linked to its page. */
function RunName({ run }: { run: { run_id: number; tracker: string; issue: number } }) {
  return <RunLink id={run.run_id}>{runNumbers(run)}</RunLink>;
}

function place(run: { project: string | null; workspace: string | null }): string {
  return `${run.project ?? "Project not known"} · ${run.workspace ?? "Workspace not known"}`;
}

function movingFacts(run: Moving, passed: number) {
  const inStep = run.in_step_seconds === null ? null : run.in_step_seconds + passed;
  return {
    step: `${run.stage.sentence} · ${run.step.sentence}`,
    who: `${run.role ?? "Role not known"} · ${run.provider ?? "Provider not known"}`,
    time: durationText(inStep, { seconds: true }),
    // The estimate is for the whole run and counts active work only, so it is held against the active work done,
    // never against the time since the run started: a run is not late because it waited.
    estimate: run.estimate
      ? [
          `Whole run: ${durationText(run.active_seconds)} of active work, estimate ${rangeText(run.estimate)} (${earlierRuns(run.estimate.runs_compared)})`,
          run.remaining ? `${rangeText(run.remaining)} left` : null,
        ]
          .filter(Boolean)
          .join("; ")
      : "Estimate of active work not known",
    cost: dollars(run.cost.usd),
    costNote: [
      run.cost_estimate
        ? `expected ${dollars(run.cost_estimate.low_usd)} to ${dollars(run.cost_estimate.high_usd)}`
        : "expected cost not known",
      costNote(run.cost),
    ]
      .filter(Boolean)
      .join(", "),
  };
}

function StuckMark({ run }: { run: Moving }) {
  if (!run.stuck) return null;
  return (
    <p className={s.stuck}>
      <StatusPill status="Stuck" tone="bad" /> {run.stuck.sentence}
    </p>
  );
}

function Cancel({ run }: { run: Moving }) {
  return (
    <FoldedCommand
      summary="Cancel this run"
      command={run.command}
      label={`cancel command for run ${run.run_id}`}
    />
  );
}

/** Who has the run, drawn as a card: an agent by its role and provider. */
function Who({ person, name, sub }: { person?: boolean; name: string; sub: string }) {
  const Icon = person ? IconUser : IconRobot;
  return (
    <div className={s.who}>
      <span className={s.icon} aria-hidden>
        <Icon size={16} stroke={1.5} />
      </span>
      <div>
        <h3 className={s.name}>{name}</h3>
        <p className={s.small}>{sub}</p>
      </div>
    </div>
  );
}

function MovingTile({ run, passed }: { run: Moving; passed: number }) {
  const facts = movingFacts(run, passed);
  return (
    <li className={s.tile}>
      <Who
        name={run.role ? words(run.role) : "Role not known"}
        sub={run.provider ?? "Provider not known"}
      />
      <span className={s.pill}>
        <StatusPill status="Working" tone="good" />
      </span>
      <div>
        <p className={s.name}>{run.title ?? runLabel(run)}</p>
        <p className={s.small}>
          <RunName run={run} /> · {place(run)}
        </p>
        <p className={s.step}>{facts.step}</p>
      </div>
      <StuckMark run={run} />
      <dl className={s.facts}>
        <div>
          <dt>Time in this step</dt>
          <dd>{facts.time}</dd>
        </div>
        <div>
          <dt>Cost so far</dt>
          <dd>{facts.cost}</dd>
        </div>
      </dl>
      <p className={s.small}>{facts.costNote}</p>
      <p className={s.small}>{facts.estimate}</p>
      <div className={s.foot}>
        <Cancel run={run} />
      </div>
    </li>
  );
}

function WaitingTile({ run }: { run: WaitingOnYou }) {
  return (
    <li className={s.tile}>
      <Who person name="You" sub="A decision is yours" />
      <span className={s.pill}>
        <StatusPill status="Waiting on you" tone="warn" />
      </span>
      <div>
        <p className={s.name}>{run.title ?? runLabel(run)}</p>
        <p className={s.small}>
          <RunName run={run} /> · since {since(run.waiting_since)}
        </p>
        <p className={s.step}>{run.decision.sentence}</p>
      </div>
      <span className={s.pill}>
        <Attention risk={run.risk} />
      </span>
      <div className={s.foot}>
        <Link to={"/" as never} className={s.button}>
          Decide on Needs you
        </Link>
        <FoldedCommand
          summary="Read it in a terminal"
          command={run.command}
          label={`command for run ${run.run_id}`}
        />
      </div>
    </li>
  );
}

function MovingRow({ run, passed }: { run: Moving; passed: number }) {
  const facts = movingFacts(run, passed);
  return (
    <li className={s.row}>
      <div>
        <h3 className={s.name}>{run.title ?? runLabel(run)}</h3>
        <p className={s.small}>
          <RunName run={run} /> · {place(run)}
        </p>
      </div>
      <div>
        <p className={s.step}>{facts.step}</p>
        <p className={s.small}>{facts.who}</p>
        <StuckMark run={run} />
      </div>
      <div>
        <p className={s.value}>{facts.time} in step</p>
        <p className={s.small}>{facts.estimate}</p>
      </div>
      <div>
        <p className={s.value}>Cost {facts.cost}</p>
        <p className={s.small}>{facts.costNote}</p>
      </div>
      <div className={s.wide}>
        <Cancel run={run} />
      </div>
    </li>
  );
}

type Show = "working" | "stuck" | "waiting";

/** The one filter of the runs in hand, kept in the page's address. */
function useShow(): [Show | undefined, (next: Show | undefined) => void] {
  const { show } = useSearch({ strict: false }) as { show?: unknown };
  const navigate = useNavigate();
  const chosen = show === "working" || show === "stuck" || show === "waiting" ? show : undefined;
  return [
    chosen,
    (next) => void navigate({ to: "/now" as never, search: { show: next } as never }),
  ];
}

/** Chips that count the listed runs by state; a stuck chip stands only while a run is stuck. */
function Filters({ moving, waiting }: { moving: Moving[]; waiting: WaitingOnYou[] }) {
  const [show, choose] = useShow();
  const stuck = moving.filter((run) => run.stuck).length;
  const chips: { value: Show | undefined; label: string; count: number }[] = [
    { value: undefined, label: "All", count: moving.length + waiting.length },
    { value: "working", label: "Working", count: moving.length - stuck },
    ...(stuck || show === "stuck"
      ? [{ value: "stuck" as const, label: "Stuck", count: stuck }]
      : []),
    { value: "waiting", label: "Waiting on you", count: waiting.length },
  ];
  return (
    <fieldset className={s.chips}>
      <legend className={s.hidden}>Show</legend>
      {chips.map((chip) => (
        <Chip
          key={chip.label}
          active={show === chip.value}
          count={chip.count}
          onClick={() => choose(chip.value)}
        >
          {chip.label}
        </Chip>
      ))}
    </fieldset>
  );
}

/** What the chosen filter keeps, the stuck runs first. */
function kept(moving: Moving[], waiting: WaitingOnYou[], show: Show | undefined) {
  const ordered = [...moving].sort((a, b) => Number(!!b.stuck) - Number(!!a.stuck));
  return {
    moving:
      show === "waiting"
        ? []
        : ordered.filter((run) => show === undefined || (show === "stuck") === !!run.stuck),
    waiting: show === undefined || show === "waiting" ? waiting : [],
  };
}

/** Each run that moves or waits on the owner, as a card. */
function Board({ now, passed }: { now: Now; passed: number }) {
  const [show] = useShow();
  const { moving, waiting_on_you: yours } = now;
  const shown = kept(moving.items, yours.items, show);
  return (
    <Card aria-label="Runs in hand">
      <div className={s.section}>
        <div className={s.head}>
          <h2 className={s.heading}>Runs in hand</h2>
          <Filters moving={moving.items} waiting={yours.items} />
        </div>
        {moving.total === 0 ? <EmptyState compact title="No runs are moving" py={8} /> : null}
        {yours.total === 0 ? <p className={s.quiet}>Nothing is waiting on you</p> : null}
        {shown.moving.length + shown.waiting.length ? (
          <ul className={s.tiles}>
            {shown.moving.map((run) => (
              <MovingTile key={run.run_id} run={run} passed={passed} />
            ))}
            {shown.waiting.map((run) => (
              <WaitingTile key={run.run_id} run={run} />
            ))}
          </ul>
        ) : null}
        <More list={moving} what="moving" />
        <More list={yours} what="waiting on you" />
      </div>
    </Card>
  );
}

/** Many moving runs: a row each, under the stage they are in. */
function MovingRows({ list, passed }: { list: List<Moving>; passed: number }) {
  const [show] = useShow();
  const shown = kept(list.items, [], show).moving;
  const stages = [...new Set(shown.map((run) => run.stage.sentence))];
  return (
    <Card aria-label="Moving now">
      <div className={s.section}>
        <h2 className={s.heading}>
          Moving now <span className={s.count}>{list.total}</span>
        </h2>
        {list.total === 0 ? <p className={s.quiet}>No runs are moving</p> : null}
        {stages.map((stage) => (
          <div key={stage}>
            {stages.length > 1 ? <p className={s.group}>{stage}</p> : null}
            <ul className={s.rows} aria-label={stage}>
              {shown
                .filter((run) => run.stage.sentence === stage)
                .map((run) => (
                  <MovingRow key={run.run_id} run={run} passed={passed} />
                ))}
            </ul>
          </div>
        ))}
        <More list={list} />
      </div>
    </Card>
  );
}

function waiting(item: WaitingOnYou) {
  return (
    <li key={item.run_id} className={s.item}>
      <p className={s.name}>{item.title ?? runLabel(item)}</p>
      <p className={s.step}>{item.decision.sentence}</p>
      <p className={s.small}>
        <RunName run={item} /> · since {since(item.waiting_since)}
      </p>
      <div className={s.inline}>
        <Attention risk={item.risk} />
        <FoldedCommand
          summary="Read it in a terminal"
          command={item.command}
          label={`command for run ${item.run_id}`}
        />
      </div>
    </li>
  );
}

function failed(item: Failed) {
  return (
    <li key={item.run_id} className={s.item}>
      <p className={s.name}>{item.title ?? runLabel(item)}</p>
      <p className={s.step}>{item.reason.sentence}</p>
      <p className={s.quiet}>
        <RunName run={item} /> · Failed: {since(item.failed_at)}
      </p>
      {item.command ? (
        <FoldedCommand
          summary="Read it in a terminal"
          command={item.command}
          label={`command for run ${item.run_id}`}
        />
      ) : null}
    </li>
  );
}

function overlap(item: Overlap) {
  return (
    <li key={item.sentence} className={s.well}>
      <p className={s.name}>{item.files === 1 ? "1 file" : `${item.files} files`} both change</p>
      <p className={s.step}>{item.sentence}</p>
      {item.advice ? <p className={s.small}>{item.advice}</p> : null}
      <p className={s.small}>
        {item.run_ids.map((id, index) => (
          <span key={id}>
            {index > 0 ? " · " : ""}
            <RunLink id={id}>run {id}</RunLink>
          </span>
        ))}
      </p>
    </li>
  );
}

const troubled = (providers: Provider[]) =>
  providers.filter((provider) => provider.state.code !== "available");

function Providers({ providers }: { providers: Provider[] }) {
  const list = troubled(providers);
  return (
    <Section
      id="now-providers"
      title="Provider trouble"
      list={{ items: list, total: list.length }}
      empty="No provider trouble recorded"
    >
      {(provider) => (
        <li key={provider.name} className={s.well}>
          <p className={s.step}>
            {provider.name}: {provider.state.sentence}
            {provider.retry_at ? ` Tries again ${formatDateTime(provider.retry_at)}.` : null}
          </p>
        </li>
      )}
    </Section>
  );
}

function queued(item: Queued) {
  return (
    <li key={item.run_id} className={s.item}>
      <div className={s.queued}>
        <span className={s.position} title="Place in the queue">
          {item.position ?? NOT_KNOWN}
        </span>
        <div>
          <p className={s.step}>{item.reason.sentence}</p>
          <p className={s.quiet}>
            <RunName run={item} />
            {item.title ? ` · ${item.title}` : ""}
          </p>
        </div>
      </div>
    </li>
  );
}

function held(item: Held) {
  return (
    <li key={item.run_id} className={s.item}>
      <p className={s.name}>{item.title ?? runLabel(item)}</p>
      <p className={s.step}>{item.reason.sentence}</p>
      {item.reason.binds ? <p className={s.quiet}>{item.reason.binds}</p> : null}
      <p className={s.quiet}>
        <RunName run={item} /> · since {since(item.held_since)}
        {item.reason.code === "limit" ? (
          <>
            {" · "}
            <Anchor component={Link} to={"/" as never} fz="inherit">
              Decide it on Needs you
            </Anchor>
          </>
        ) : null}
      </p>
      <FoldedCommand
        summary="Command"
        command={item.command}
        label={`command for held run ${item.run_id}`}
      />
    </li>
  );
}

function shared(item: SharedWork) {
  return (
    <li key={`${item.code}:${item.held_by_run_id}:${item.since}`} className={s.item}>
      <p className={s.name}>{item.sentence}</p>
      <p className={s.quiet}>
        {item.held_by_run_id === null ? (
          "Holder not known"
        ) : (
          <>
            Held by <RunLink id={item.held_by_run_id}>run {item.held_by_run_id}</RunLink>
          </>
        )}
        {" · "}
        {item.waiting_run_ids.length === 0 ? "No run is waiting" : "Waiting: "}
        {item.waiting_run_ids.map((id, index) => (
          <span key={id}>
            {index > 0 ? ", " : ""}
            <RunLink id={id}>run {id}</RunLink>
          </span>
        ))}
        {" · "}Since: {since(item.since)}
      </p>
    </li>
  );
}

const count = (value: number | null) => (value === null ? NOT_KNOWN : String(value));

// The timeline's window: two hours, with the present near its right end so that what is expected has room.
const SPAN = 2 * 3600_000;
const AHEAD = 0.15;
const HALF_HOUR = 1800_000;
const NOW_AT = `${(1 - AHEAD) * 100}%`;

const clock = (ms: number) => toZonedInput(new Date(ms)).slice(11);

interface Scale {
  now: number;
  /** Where a moment falls in the window, in percent; what is older or later stands at the edge. */
  at: (ms: number) => number;
  ticks: number[];
}

function scaleAt(now: number): Scale {
  const start = now - SPAN * (1 - AHEAD);
  const at = (ms: number) => Math.min(100, Math.max(0, ((ms - start) / SPAN) * 100));
  const ticks: number[] = [];
  for (
    let tick = Math.ceil(start / HALF_HOUR) * HALF_HOUR;
    tick <= start + SPAN;
    tick += HALF_HOUR
  ) {
    ticks.push(tick);
  }
  return { now, at, ticks };
}

type Tone = "build" | "check" | "review" | "earlier" | "planned";

/** The colour of a stage; the row says the stage in words too. */
const toneOf = (stage: string): Tone =>
  stage.includes("review") ? "review" : /check|qa|test/.test(stage) ? "check" : "build";

type Mark =
  | { kind: "bar"; from: number; to: number; tone: Tone }
  | { kind: "wait"; from: number }
  | { kind: "point"; at: number };

function Track({ scale, marks }: { scale: Scale; marks: Mark[] }) {
  return (
    <svg className={s.track} aria-hidden="true" focusable="false">
      {scale.ticks.map((tick) => (
        <line
          key={tick}
          className={s.grid}
          x1={`${scale.at(tick)}%`}
          x2={`${scale.at(tick)}%`}
          y1="0"
          y2="100%"
        />
      ))}
      {marks.map((mark) => {
        if (mark.kind === "point") {
          return (
            <circle
              key="point"
              className={s.failedMark}
              cx={`${scale.at(mark.at)}%`}
              cy="50%"
              r="5"
            />
          );
        }
        if (mark.kind === "wait") {
          return (
            <line
              key="wait"
              className={s.waitLine}
              x1={`${scale.at(mark.from)}%`}
              x2={NOW_AT}
              y1="50%"
              y2="50%"
            />
          );
        }
        const from = scale.at(mark.from);
        return (
          <rect
            key={mark.tone}
            data-tone={mark.tone}
            x={`${from}%`}
            width={`${Math.max(0.6, scale.at(mark.to) - from)}%`}
            y="50%"
            height="12"
            rx="6"
          />
        );
      })}
      <line className={s.nowLine} x1={NOW_AT} x2={NOW_AT} y1="0" y2="100%" />
    </svg>
  );
}

const parse = (moment: string | null) => (moment === null ? null : Date.parse(moment));

/** The step now running, what ran before it, and what is expected to be left. */
function movingMarks(run: Moving, scale: Scale, passed: number): Mark[] {
  const marks: Mark[] = [];
  const stepStart =
    run.in_step_seconds === null ? null : scale.now - (run.in_step_seconds + passed) * 1000;
  const started = parse(run.started_at);
  if (started !== null && (stepStart === null || started < stepStart)) {
    marks.push({ kind: "bar", from: started, to: stepStart ?? scale.now, tone: "earlier" });
  }
  if (stepStart !== null) {
    marks.push({ kind: "bar", from: stepStart, to: scale.now, tone: toneOf(run.stage.code) });
  }
  if (run.remaining) {
    const to = scale.now + run.remaining.high_seconds * 1000;
    marks.push({ kind: "bar", from: scale.now, to, tone: "planned" });
  }
  return marks;
}

interface Line {
  id: number;
  name: string | null;
  run: { run_id: number; tracker: string; issue: number };
  sub: string;
  marks: Mark[];
  note: ReactNode;
}

const lineOf = (run: Moving | WaitingOnYou | Queued | Held | Failed) => ({
  id: run.run_id,
  name: run.title,
  run,
});

function waited(moment: string | null, now: number, word: string): string {
  const at = parse(moment);
  return at === null ? `${word}, since not known` : `${word} ${durationText((now - at) / 1000)}`;
}

function groups(now: Now, scale: Scale, passed: number) {
  const waitMarks = (moment: string | null): Mark[] => {
    const at = parse(moment);
    return at === null ? [] : [{ kind: "wait", from: at }];
  };
  const moving: Line[] = now.moving.items.map((run) => ({
    ...lineOf(run),
    sub: `${run.stage.sentence} · ${run.step.sentence}`,
    marks: movingMarks(run, scale, passed),
    note: run.stuck ? (
      <StatusPill status="Stuck" tone="bad" />
    ) : run.remaining ? (
      `${rangeText(run.remaining)} to go`
    ) : (
      "Time left not known"
    ),
  }));
  const yours: Line[] = now.waiting_on_you.items.map((run) => ({
    ...lineOf(run),
    sub: run.decision.sentence,
    marks: waitMarks(run.waiting_since),
    note: <span className={s.warnText}>{waited(run.waiting_since, scale.now, "Waiting")}</span>,
  }));
  const held: Line[] = now.held.items.map((run) => ({
    ...lineOf(run),
    sub: run.reason.sentence,
    marks: waitMarks(run.held_since),
    note: waited(run.held_since, scale.now, "Held"),
  }));
  const queued: Line[] = now.queued.items.map((run) => ({
    ...lineOf(run),
    sub: run.reason.sentence,
    marks: [],
    note: run.position === null ? "Place not known" : `Place ${run.position} in the queue`,
  }));
  const failed: Line[] = now.failed.items.map((run) => {
    const at = parse(run.failed_at);
    return {
      ...lineOf(run),
      sub: run.reason.sentence,
      marks: at === null ? [] : [{ kind: "point", at }],
      note: (
        <span className={s.badText}>
          {at === null
            ? "Failed, when not known"
            : `Failed ${durationText((scale.now - at) / 1000)} ago`}
        </span>
      ),
    };
  });
  return [
    { title: "Running", total: now.summary.moving, lines: moving },
    { title: "Waiting for you", total: now.summary.waiting_on_you, lines: yours },
    { title: "Held back", total: now.summary.held, lines: held },
    { title: "Not started", total: now.summary.queued, lines: queued },
    { title: "Ended in failure", total: now.summary.failed, lines: failed },
  ];
}

/** Every run on one line of time: what ran, what waits and since when. The cards below say the same in words. */
function Timeline({
  now,
  readAt,
  passed,
  stale,
}: {
  now: Now;
  readAt: string;
  passed: number;
  stale: boolean;
}) {
  const scale = scaleAt(Date.parse(readAt) + passed * 1000);
  const tones = new Set<Tone>();
  const shown = groups(now, scale, passed);
  for (const line of shown.flatMap((group) => group.lines)) {
    for (const mark of line.marks) if (mark.kind === "bar") tones.add(mark.tone);
  }
  const legend: [Tone, string][] = [
    ["build", "Build"],
    ["check", "Checks"],
    ["review", "Review"],
    ["earlier", "Earlier in the run"],
    ["planned", "Expected to be left"],
  ];
  return (
    <Card aria-label="Live timeline">
      <div className={s.timeline}>
        <div className={s.live} data-stale={stale || undefined}>
          <h2 className={s.heading}>
            <span className={s.hidden}>Timeline at </span>
            {clock(scale.now)}
          </h2>
          <span className={s.quiet}>{stale ? "Not refreshed" : "Live"}</span>
        </div>
        <div className={s.line} data-axis>
          <span />
          <svg className={s.axis} aria-hidden="true" focusable="false">
            {scale.ticks
              .filter((tick) => Math.abs(scale.at(tick) - scale.at(scale.now)) > 7)
              .map((tick) => (
                <text
                  key={tick}
                  x={`${scale.at(tick)}%`}
                  y="16"
                  textAnchor={scale.at(tick) < 4 ? "start" : scale.at(tick) > 96 ? "end" : "middle"}
                >
                  {clock(tick)}
                </text>
              ))}
            <svg x={NOW_AT} y="0" className={s.marker} aria-hidden="true">
              <rect x="-22" y="3" width="44" height="18" rx="9" />
              <text y="16" textAnchor="middle">
                {clock(scale.now)}
              </text>
            </svg>
          </svg>
          <span />
        </div>
        {shown.map((group) => (
          <div key={group.title}>
            <h3 className={s.group}>
              {group.title} <span className={s.count}>{count(group.total)}</span>
            </h3>
            <ul className={s.list}>
              {group.lines.map((line) => (
                <li key={line.id} className={s.line}>
                  <div className={s.label}>
                    <p>
                      {line.name ? `${line.name} ` : null}
                      <span className={line.name ? s.quiet : undefined}>
                        <RunLink id={line.run.run_id}>{runLabel(line.run)}</RunLink>
                      </span>
                    </p>
                    <p className={s.small}>{line.sub}</p>
                  </div>
                  <Track scale={scale} marks={line.marks} />
                  <div className={s.note}>{line.note}</div>
                </li>
              ))}
            </ul>
          </div>
        ))}
        <ul className={s.legend} aria-label="Legend">
          {legend
            .filter(([tone]) => tones.has(tone))
            .map(([tone, name]) => (
              <li key={tone}>
                <span className={s.swatch} data-tone={tone} aria-hidden />
                {name}
              </li>
            ))}
          <li>
            <span className={s.dashes} aria-hidden />
            Waiting
          </li>
          <li className={s.quiet}>Older than the window is cut off at the left</li>
        </ul>
      </div>
    </Card>
  );
}

function StuckCard({ list }: { list: Moving[] }) {
  const stuck = list.filter((run) => run.stuck);
  if (stuck.length === 0) return null;
  return (
    <Card aria-label="Stuck runs">
      <div className={s.section}>
        <h2 className={s.heading}>
          Stuck: {stuck.length === 1 ? "1 run" : `${stuck.length} runs`}
        </h2>
        <ul className={s.list}>
          {stuck.map((run) => (
            <li key={run.run_id} className={s.well}>
              <p className={s.name}>{run.title ?? runLabel(run)}</p>
              <p className={s.small}>
                <RunName run={run} />
              </p>
              <p className={s.small}>{run.stuck?.sentence}</p>
              <p className={s.badText}>
                {run.stuck?.tries === 1 ? "1 try" : `${run.stuck?.tries} tries`} ·{" "}
                {dollars(run.stuck?.cost?.usd ?? null)} · since {since(run.stuck?.since ?? null)}
              </p>
            </li>
          ))}
        </ul>
      </div>
    </Card>
  );
}

function Spend({ money }: { money: Now["spend_today"] }) {
  const note = costNote(money);
  return (
    <Card aria-label="Spent today">
      <div className={s.section}>
        <h2 className={s.heading}>Spent today</h2>
        <p className={s.figure}>{dollars(money.usd)}</p>
        {note ? <p className={s.warnText}>{note}</p> : null}
        <Anchor component={Link} to={"/cost" as never} fz="inherit">
          By role and by project on Cost
        </Anchor>
      </div>
    </Card>
  );
}

/** On a busy day: how many are in each state, before any single run. */
function Counts({ now }: { now: Now }) {
  const figures = [
    { label: "Moving", value: now.summary.moving },
    { label: "Waiting on you", value: now.summary.waiting_on_you },
    { label: "Queued", value: now.summary.queued },
    { label: "Held", value: now.summary.held },
    { label: "Failed", value: now.summary.failed },
  ];
  return (
    <section aria-label="Totals">
      <dl className={s.totals}>
        {figures.map((figure) => (
          <div key={figure.label}>
            <dt>{figure.label}</dt>
            <dd className={s.figure}>{count(figure.value)}</dd>
          </div>
        ))}
      </dl>
    </section>
  );
}

const median = (values: number[]) => {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted.length ? sorted[Math.floor((sorted.length - 1) / 2)] : null;
};

/** The listed moving runs by stage, with how long the middle one has been in its step. */
function Flow({ list, passed }: { list: List<Moving>; passed: number }) {
  const stages = [...new Set(list.items.map((run) => run.stage.sentence))].map((name) => {
    const runs = list.items.filter((run) => run.stage.sentence === name);
    const middle = median(runs.flatMap((run) => run.in_step_seconds ?? []));
    return { name, runs: runs.length, middle: middle === null ? null : middle + passed };
  });
  const most = Math.max(1, ...stages.map((stage) => stage.runs));
  return (
    <Card aria-label="Flow by stage">
      <div className={s.section}>
        <h2 className={s.heading}>Flow by stage</h2>
        <p className={s.small}>
          {list.items.length} of {list.total} moving runs are listed · middle time in step
        </p>
        {list.total === 0 ? <p className={s.quiet}>No runs are moving</p> : null}
        <ul className={s.list}>
          {stages.map((stage) => (
            <li key={stage.name} className={s.stage}>
              <span>{stage.name}</span>
              <svg className={s.bar} aria-hidden="true" focusable="false">
                <rect className={s.barGround} width="100%" height="100%" rx="6" />
                <rect width={`${(stage.runs / most) * 100}%`} height="100%" rx="6" />
              </svg>
              <span className={s.value}>{stage.runs}</span>
              <span className={s.small}>{durationText(stage.middle)}</span>
            </li>
          ))}
        </ul>
      </div>
    </Card>
  );
}

interface Cause {
  tone: "you" | "bad" | "warn";
  title: string;
  detail: string;
  action: ReactNode;
}

const runs = (n: number) => (n === 1 ? "1 run" : `${n} runs`);

/** What needs a person, grouped by cause, the worst first. */
function causes(now: Now): Cause[] {
  const out: Cause[] = [];
  const jump = (id: string, name: string) => (
    <a href={`#${id}`} className={s.button}>
      {name}
    </a>
  );
  const yours = now.waiting_on_you;
  if (yours.total > 0) {
    const oldest = yours.items.flatMap((run) => run.waiting_since ?? []).sort()[0];
    const high = yours.items.filter((run) => run.risk === "high").length;
    out.push({
      tone: "you",
      title: `${runs(yours.total)} waiting for your decision`,
      detail: [
        high ? `${high} of those listed need attention urgently` : null,
        oldest ? `the oldest listed since ${since(oldest)}` : null,
      ]
        .filter(Boolean)
        .join(" · "),
      action: (
        <Link to={"/" as never} className={s.button}>
          Decide on Needs you
        </Link>
      ),
    });
  }
  if (now.failed.total > 0) {
    out.push({
      tone: "bad",
      title: `${runs(now.failed.total)} ended in failure`,
      detail: now.failed.items[0]?.reason.sentence ?? "",
      action: jump("now-failed", "See the failures"),
    });
  }
  const stuck = now.moving.items.filter((run) => run.stuck).length;
  if (stuck > 0) {
    out.push({
      tone: "bad",
      title: `${runs(stuck)} stuck`,
      detail: "Among the moving runs that are listed",
      action: (
        <Link to={"/now" as never} search={{ show: "stuck" } as never} className={s.button}>
          Show them
        </Link>
      ),
    });
  }
  for (const provider of troubled(now.providers)) {
    out.push({
      tone: "warn",
      title: `Provider trouble: ${provider.name}`,
      detail: provider.retry_at
        ? `Tries again ${formatDateTime(provider.retry_at)}`
        : provider.state.sentence,
      action: jump("now-providers", "See the provider"),
    });
  }
  if (now.held.total > 0) {
    out.push({
      tone: "warn",
      title: `${runs(now.held.total)} held back`,
      detail: now.held.items[0]?.reason.sentence ?? "",
      action: jump("now-held", "See what holds them"),
    });
  }
  if (now.overlaps.total > 0) {
    out.push({
      tone: "warn",
      title:
        now.overlaps.total === 1
          ? "1 overlap in changed files"
          : `${now.overlaps.total} overlaps in changed files`,
      detail: now.overlaps.items[0]?.advice ?? "",
      action: jump("now-overlaps", "See the files"),
    });
  }
  return out;
}

function Needs({ now }: { now: Now }) {
  const list = causes(now);
  return (
    <Card aria-label="Needs attention">
      <div className={s.section}>
        <h2 className={s.heading}>Needs attention</h2>
        <p className={s.small}>Grouped by cause, worst first</p>
        {list.length === 0 ? <p className={s.quiet}>Nothing listed needs attention</p> : null}
        <ul className={s.causes}>
          {list.map((cause) => (
            <li key={cause.title} className={s.cause}>
              <span className={s.dot} data-tone={cause.tone} aria-hidden />
              <div>
                <p className={s.name}>{cause.title}</p>
                {cause.detail ? <p className={s.small}>{cause.detail}</p> : null}
              </div>
              {cause.action}
            </li>
          ))}
        </ul>
      </div>
    </Card>
  );
}

/** The runs that are held, not started or ended: what each says and the command for it. */
function Waits({ now }: { now: Now }) {
  return (
    <div className={s.lists}>
      <Section id="now-held" title="Held" list={now.held} empty="Nothing is held">
        {held}
      </Section>
      <Section title="Queued" list={now.queued} empty="Nothing is queued">
        {queued}
      </Section>
      <Section id="now-failed" title="Failed" list={now.failed} empty="No failed runs recorded">
        {failed}
      </Section>
    </div>
  );
}

function Aside({ now, busy }: { now: Now; busy: boolean }) {
  return (
    <div className={s.side}>
      <Section
        id="now-overlaps"
        title="Overlaps"
        list={now.overlaps}
        empty="No overlapping files recorded"
      >
        {overlap}
      </Section>
      <Providers providers={now.providers} />
      {busy ? null : <StuckCard list={now.moving.items} />}
      <Spend money={now.spend_today} />
      <Section title="Shared work" list={now.shared_work} empty="No shared work is held">
        {shared}
      </Section>
    </div>
  );
}

function PausedNotice({ newWork }: { newWork: Now["new_work"] }) {
  if (!newWork?.paused) return null;
  return (
    <Callout
      tone="warn"
      title={`New work is paused: ${newWork.sentence}`}
      role="status"
      action={
        newWork.code === "decisions_open" ? (
          <Link to={"/" as never} className={s.button}>
            Decide on Needs you
          </Link>
        ) : undefined
      }
    />
  );
}

export function FactoryNow() {
  const { data, error, refetch, dataUpdatedAt } = useNow();
  const [show] = useShow();
  // After a failed refresh a run may have left its step, so the times stay as they were read.
  const passed = useSecondsSince(dataUpdatedAt, Boolean(data) && !error);

  const now = data?.data;
  const busy = now ? now.moving.total + now.waiting_on_you.total > BUSY_ABOVE : false;
  return (
    <Page title="Factory now" width="full" sub={now?.summary.sentence}>
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <LoadError error={error} what="live view" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading what is moving" /> : null}
      {data && now ? (
        <div className={s.frame}>
          <PausedNotice newWork={now.new_work} />
          {busy ? (
            <>
              <Counts now={now} />
              <Needs now={now} />
              <Flow list={now.moving} passed={passed} />
            </>
          ) : (
            <Timeline now={now} readAt={data.readAt} passed={passed} stale={Boolean(error)} />
          )}
          <div className={s.columns} data-busy={busy || undefined}>
            <div className={s.main}>
              {busy ? (
                <>
                  <Filters moving={now.moving.items} waiting={now.waiting_on_you.items} />
                  {show === "waiting" ? null : <MovingRows list={now.moving} passed={passed} />}
                  {show === undefined || show === "waiting" ? (
                    <Section
                      title="Waiting on you"
                      list={now.waiting_on_you}
                      empty="Nothing is waiting on you"
                    >
                      {waiting}
                    </Section>
                  ) : null}
                </>
              ) : (
                <Board now={now} passed={passed} />
              )}
              <Waits now={now} />
            </div>
            <Aside now={now} busy={busy} />
          </div>
        </div>
      ) : null}
      {data ? <p className={s.read}>Read {formatDateTime(data.readAt)}</p> : null}
    </Page>
  );
}
