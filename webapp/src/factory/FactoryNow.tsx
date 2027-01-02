import { Anchor } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type ReactNode, useEffect, useState } from "react";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime } from "@/lib/format";
import { readFactory, type Stuck } from "./api";
import {
  Attention,
  costNote,
  dollars,
  durationText,
  EVERY,
  earlierRuns,
  FoldedCommand,
  NewWorkNotice,
  NOT_KNOWN,
  RunLink,
  rangeText,
  runLabel,
  runNumbers,
  since,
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

/** Above this many moving runs, each takes a row instead of a card. */
const CARDS_UP_TO = 4;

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

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.more}>and {rest} more</p> : null;
}

/** One of the lower lists, with what it says when it is empty. */
function Section<T>({
  title,
  list,
  empty,
  children,
}: {
  title: string;
  list: List<T>;
  empty: string;
  children: (item: T) => ReactNode;
}) {
  return (
    <section className={s.section} aria-label={title}>
      <h2 className={s.heading}>{title}</h2>
      {list.total === 0 ? (
        <p className={s.quiet}>{empty}</p>
      ) : (
        <>
          <ul className={s.list}>{list.items.map(children)}</ul>
          <More list={list} />
        </>
      )}
    </section>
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

function StuckMark({ stuck }: { stuck: Stuck | null }) {
  if (!stuck) return null;
  return (
    <p className={s.stuck}>
      <StatusPill status="Stuck" tone="bad" /> {stuck.sentence}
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

function MovingCard({ run, passed }: { run: Moving; passed: number }) {
  const facts = movingFacts(run, passed);
  return (
    <Card
      title={run.title ?? runLabel(run)}
      description={
        <>
          <RunName run={run} /> · {place(run)}
        </>
      }
    >
      <div className={s.inline}>
        <p className={s.step}>{facts.step}</p>
        <p className={s.quiet}>{facts.who}</p>
      </div>
      <StuckMark stuck={run.stuck} />
      <dl className={s.facts}>
        <div>
          <dt>Time in this step</dt>
          <dd className={s.value}>{facts.time}</dd>
        </div>
        <div>
          <dt>Cost so far</dt>
          <dd className={s.value}>{facts.cost}</dd>
          <dd className={s.quiet}>{facts.costNote}</dd>
        </div>
      </dl>
      <p className={s.quiet}>{facts.estimate}</p>
      <Cancel run={run} />
    </Card>
  );
}

function MovingRow({ run, passed }: { run: Moving; passed: number }) {
  const facts = movingFacts(run, passed);
  return (
    <li className={s.row}>
      <div>
        <p className={s.name}>{run.title ?? runLabel(run)}</p>
        <p className={s.quiet}>
          <RunName run={run} /> · {place(run)}
        </p>
      </div>
      <div>
        <p className={s.step}>{facts.step}</p>
        <p className={s.quiet}>{facts.who}</p>
        <StuckMark stuck={run.stuck} />
      </div>
      <div>
        <p className={s.value}>{facts.time} in step</p>
        <p className={s.quiet}>{facts.estimate}</p>
      </div>
      <div>
        <p className={s.value}>Cost {facts.cost}</p>
        <p className={s.quiet}>{facts.costNote}</p>
      </div>
      <div className={s.wide}>
        <Cancel run={run} />
      </div>
    </li>
  );
}

function MovingNow({ list, passed }: { list: List<Moving>; passed: number }) {
  const dense = list.items.length > CARDS_UP_TO;
  return (
    <section className={s.moving} aria-label="Moving now">
      {dense ? (
        <Card title="Moving now">
          <ul className={s.rows}>
            {list.items.map((run) => (
              <MovingRow key={run.run_id} run={run} passed={passed} />
            ))}
          </ul>
          <More list={list} />
        </Card>
      ) : (
        <>
          <h2 className={s.heading}>Moving now</h2>
          {list.total === 0 ? (
            <Card>
              <EmptyState compact title="No runs are moving" py={8} />
            </Card>
          ) : (
            <div className={s.cards}>
              {list.items.map((run) => (
                <MovingCard key={run.run_id} run={run} passed={passed} />
              ))}
            </div>
          )}
          <More list={list} />
        </>
      )}
    </section>
  );
}

function waiting(item: WaitingOnYou) {
  return (
    <li key={item.run_id} className={s.item}>
      <p className={s.name}>{item.title ?? runLabel(item)}</p>
      <p className={s.step}>{item.decision.sentence}</p>
      <p className={s.quiet}>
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
    <li key={item.sentence} className={s.item}>
      <p className={s.step}>{item.sentence}</p>
      {item.advice ? <p className={s.quiet}>{item.advice}</p> : null}
      <p className={s.quiet}>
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

function Providers({ providers }: { providers: Provider[] }) {
  const troubled = providers.filter((provider) => provider.state.code !== "available");
  return (
    <Section
      title="Provider trouble"
      list={{ items: troubled, total: troubled.length }}
      empty="No provider trouble recorded"
    >
      {(provider) => (
        <li key={provider.name} className={s.item}>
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

/** The four counts and today's spend in one low strip, so that the lists stay on the first screen. */
function Totals({ now }: { now: Now }) {
  const count = (value: number | null) => (value === null ? NOT_KNOWN : String(value));
  const figures = [
    { label: "Moving", value: count(now.summary.moving) },
    { label: "Waiting on you", value: count(now.summary.waiting_on_you) },
    { label: "Queued", value: count(now.summary.queued) },
    { label: "Held", value: count(now.summary.held) },
    { label: "Failed", value: count(now.summary.failed) },
    {
      label: "Spent today",
      value: dollars(now.spend_today.usd),
      note: costNote(now.spend_today),
    },
  ];
  return (
    <section aria-label="Totals">
      <dl className={s.totals}>
        {figures.map((figure) => (
          <div key={figure.label}>
            <dt>{figure.label}</dt>
            <dd className={s.total}>{figure.value}</dd>
            {figure.note ? <dd className={s.quiet}>{figure.note}</dd> : null}
          </div>
        ))}
      </dl>
    </section>
  );
}

export function FactoryNow() {
  const { data, error, refetch, dataUpdatedAt } = useQuery({
    queryKey: ["factory", "now"],
    queryFn: ({ signal }) => readFactory<Now>("now", signal),
    refetchInterval: EVERY,
  });
  // After a failed refresh a run may have left its step, so the times stay as they were read.
  const passed = useSecondsSince(dataUpdatedAt, Boolean(data) && !error);

  const now = data?.data;
  return (
    <Page title="Factory now" width="full">
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <LoadError error={error} what="live view" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading what is moving" /> : null}
      {now ? (
        <>
          <NewWorkNotice newWork={now.new_work} />
          <Totals now={now} />
          <MovingNow list={now.moving} passed={passed} />
          <Card aria-label="Lists">
            <div className={s.lists}>
              <div>
                <Section
                  title="Waiting on you"
                  list={now.waiting_on_you}
                  empty="Nothing is waiting on you"
                >
                  {waiting}
                </Section>
                <Section title="Overlaps" list={now.overlaps} empty="No overlapping files recorded">
                  {overlap}
                </Section>
              </div>
              <div>
                <Section title="Failed" list={now.failed} empty="No failed runs recorded">
                  {failed}
                </Section>
                <Section title="Held" list={now.held} empty="Nothing is held">
                  {held}
                </Section>
                <Providers providers={now.providers} />
              </div>
              <div>
                <Section title="Queued" list={now.queued} empty="Nothing is queued">
                  {queued}
                </Section>
                <Section title="Shared work" list={now.shared_work} empty="No shared work is held">
                  {shared}
                </Section>
              </div>
            </div>
          </Card>
        </>
      ) : null}
      {data ? <p className={s.read}>Read {formatDateTime(data.readAt)}</p> : null}
    </Page>
  );
}
