import { Anchor } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type ReactNode, useEffect, useState } from "react";
import { CopyIconButton } from "@/components/form/CopyField";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Columns } from "@/components/page/Columns";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime } from "@/lib/format";
import { readFactory } from "./api";
import s from "./now.module.css";
import type { Held, List, Moving, Now, Queued, SharedWork, WaitingOnYou } from "./now.types";
import {
  dollars,
  durationText,
  estimateText,
  missingCost,
  NOT_KNOWN,
  runLabel,
  since,
} from "./nowText";

/** How often the page asks again while it is in view. */
const EVERY = 30_000;

/** Above this many moving runs, each takes a row instead of a card. */
const CARDS_UP_TO = 4;

const RISKS = {
  high: { tone: "bad", label: "High risk" },
  medium: { tone: "warn", label: "Medium risk" },
  low: { tone: "neutral", label: "Low risk" },
  unknown: { tone: "neutral", label: "Risk not known" },
} as const;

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

function Command({ command, what }: { command: string; what: string }) {
  return (
    <div className={s.command}>
      <code>{command}</code>
      <CopyIconButton value={command} label={what} size={32} />
    </div>
  );
}

function RunLink({ id, children }: { id: number; children: ReactNode }) {
  return (
    <Anchor component={Link} to={"/run" as never} search={{ id } as never} fz="inherit">
      {children}
    </Anchor>
  );
}

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.more}>and {rest} more</p> : null;
}

/** One of the lower lists in its card, with what it says when it is empty. */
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
    <Card title={title} aria-label={title}>
      {list.total === 0 ? (
        <EmptyState compact title={empty} py={8} />
      ) : (
        <>
          <ul className={s.list}>{list.items.map(children)}</ul>
          <More list={list} />
        </>
      )}
    </Card>
  );
}

/** The title when there is one, linked to the run; the label "billing #212" is always shown. */
function RunName({ run }: { run: { run_id: number; tracker: string; issue: number } }) {
  return (
    <RunLink id={run.run_id}>
      Run {run.run_id} · {runLabel(run)}
    </RunLink>
  );
}

function place(run: { project: string | null; workspace: string | null }): string {
  return `${run.project ?? "Project not known"} · ${run.workspace ?? "Workspace not known"}`;
}

function movingFacts(run: Moving, passed: number) {
  const inStep = run.in_step_seconds === null ? null : run.in_step_seconds + passed;
  const missing = missingCost(run.cost);
  return {
    step: `${run.stage.sentence} · ${run.step.sentence}`,
    who: `${run.role ?? "Role not known"} · ${run.provider ?? "Provider not known"}`,
    time: durationText(inStep),
    // The estimate is for the whole run and counts active work only, so it is held against the active work done,
    // never against the time since the run started: a run is not late because it waited.
    estimate: run.estimate
      ? [
          `Whole run: ${durationText(run.active_seconds)} of active work, estimated ${estimateText(run.estimate.low_seconds, run.estimate.high_seconds)} from ${run.estimate.runs_compared} earlier runs`,
          run.remaining
            ? `${estimateText(run.remaining.low_seconds, run.remaining.high_seconds)} of active work left`
            : null,
        ]
          .filter(Boolean)
          .join("; ")
      : "Estimate of active work not known",
    cost: dollars(run.cost.usd),
    costNote: [
      run.cost_estimate
        ? `expected ${dollars(run.cost_estimate.low_usd)} to ${dollars(run.cost_estimate.high_usd)}`
        : "expected cost not known",
      missing,
    ]
      .filter(Boolean)
      .join(", "),
  };
}

function Fact({ label, value, note }: { label: string; value: string; note: string }) {
  return (
    <div>
      <dt>{label}</dt>
      <dd className={s.value}>{value}</dd>
      <dd className={s.quiet}>{note}</dd>
    </div>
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
      <p className={s.step}>{facts.step}</p>
      <p className={s.quiet}>{facts.who}</p>
      <dl className={s.facts}>
        <Fact label="Time in this step" value={facts.time} note={facts.estimate} />
        <Fact label="Cost so far" value={facts.cost} note={facts.costNote} />
      </dl>
      <Command command={run.command} what={`cancel command for run ${run.run_id}`} />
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
        <Command command={run.command} what={`cancel command for run ${run.run_id}`} />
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
  const risk = RISKS[item.risk ?? "unknown"];
  return (
    <li key={item.run_id} className={s.item}>
      <div className={s.itemHead}>
        <p className={s.name}>{item.decision.sentence}</p>
        <StatusPill status={risk.label} tone={risk.tone} />
      </div>
      <p className={s.quiet}>
        <RunName run={item} />
        {item.title ? ` · ${item.title}` : ""} · Waiting since: {since(item.waiting_since)}
      </p>
      <Command command={item.command} what={`command for run ${item.run_id}`} />
    </li>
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
          <p className={s.name}>{item.reason.sentence}</p>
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
      <p className={s.name}>{item.reason.sentence}</p>
      <p className={s.quiet}>
        <RunName run={item} />
        {item.title ? ` · ${item.title}` : ""} · Held since: {since(item.held_since)}
      </p>
      <Command command={item.command} what={`resume command for run ${item.run_id}`} />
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
    {
      label: "Spent today",
      value: dollars(now.spend_today.usd),
      note: missingCost(now.spend_today),
    },
  ];
  return (
    <Card aria-label="Totals">
      <dl className={s.totals}>
        {figures.map((figure) => (
          <div key={figure.label}>
            <dt>{figure.label}</dt>
            <dd className={s.total}>{figure.value}</dd>
            {figure.note ? <dd className={s.quiet}>{figure.note}</dd> : null}
          </div>
        ))}
      </dl>
    </Card>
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
    <Page title="Factory now" sub={now?.summary.sentence} width="full">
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
          <Totals now={now} />
          <MovingNow list={now.moving} passed={passed} />
          <Columns
            asideWidth={440}
            main={
              <Section
                title="Waiting on you"
                list={now.waiting_on_you}
                empty="Nothing is waiting for you"
              >
                {waiting}
              </Section>
            }
            aside={
              <>
                <Section title="Queued" list={now.queued} empty="Nothing is queued">
                  {queued}
                </Section>
                <Section title="Held" list={now.held} empty="Nothing is held">
                  {held}
                </Section>
                <Section title="Shared work" list={now.shared_work} empty="No shared work is held">
                  {shared}
                </Section>
              </>
            }
          />
        </>
      ) : null}
      {data ? <p className={s.read}>Read {formatDateTime(data.readAt)}</p> : null}
    </Page>
  );
}
