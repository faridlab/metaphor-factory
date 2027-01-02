import { Anchor } from "@mantine/core";
import { IconCheck, IconCircleDashed } from "@tabler/icons-react";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type ReactNode, useEffect, useState } from "react";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { StatusPill } from "@/components/primitives";
import { formatDateTime, formatDayTime } from "@/lib/format";
import { type Option, readFactory, type Who } from "./api";
import {
  CommandBox,
  durationText,
  FoldedCommand,
  MayDoAloneLink,
  NOT_KNOWN,
  PageLoadError,
  pageEvery,
  RunLink,
  runNumbers,
  sentences,
  timeText,
  words,
} from "./common";
import s from "./production.module.css";
import type {
  Fix,
  Followup,
  Incident,
  List,
  Production as ProductionData,
  Target,
  Watcher,
} from "./production.types";

const HEALTH = { healthy: "good", failing: "bad", settling: "warn" } as const;

/** The seconds passed since the answer arrived, on this device's clock: a page that stops hearing grows older. */
function useSecondsSince(arrivedAt: number): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return Math.max(0, Math.floor((now - arrivedAt) / 1000));
}

interface Watch {
  live: boolean;
  /** How old the watcher's last heartbeat is. Both times come from the program, so the clocks need not agree. */
  age: number | null;
}

function watchOf(watcher: Watcher, readAt: string, passed: number): Watch {
  const age = watcher.heartbeat_at
    ? (Date.parse(readAt) - Date.parse(watcher.heartbeat_at)) / 1000 + passed
    : null;
  const fresh =
    age !== null && watcher.stale_after_seconds !== null && age <= watcher.stale_after_seconds;
  return { live: watcher.state.code === "watching" && fresh, age };
}

const who = (person: Who | null) =>
  person?.name ?? (person?.role ? words(person.role) : `person ${NOT_KNOWN}`);

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
}

/** An action the program sent: what it does, and its command folded away when it can be done now. */
function Action({ option }: { option: Option }) {
  if (!option.command) {
    return <p className={s.quiet}>{sentences(option.label, option.sentence)}</p>;
  }
  return (
    <details className={s.fold}>
      <summary>{option.label}</summary>
      <p className={s.text}>{option.sentence}</p>
      <CommandBox command={option.command} label={`command: ${option.label}`} />
    </details>
  );
}

/** What an open incident means for customers, said in the page's first line. */
function Headline({ incident }: { incident: Incident }) {
  return (
    <>
      <span>
        {incident.answers_again_at
          ? `${incident.target} answers again since ${formatDateTime(incident.answers_again_at)}.`
          : `${incident.target} does not answer properly yet.`}
      </span>
      {incident.still_wrong ? (
        <span className={s.warn}>{incident.still_wrong.sentence}</span>
      ) : null}
    </>
  );
}

/** The page's first line: whether anything is being read, and what an open incident means right now. */
function WatcherLine({
  watcher,
  watch,
  open,
}: {
  watcher: Watcher;
  watch: Watch;
  open: Incident[];
}) {
  const age = watch.age === null ? NOT_KNOWN : `${durationText(watch.age)} ago`;
  const gap = watcher.gaps.items[0];
  const title = watch.live
    ? `Watching. Last reading ${age}.`
    : sentences(
        watcher.state.code === "watching" ? "The watcher has gone quiet" : watcher.state.sentence,
        `Last reading: ${age}`,
        "The state of every target is not known",
      );
  return (
    <section className={s.watcher} aria-label="Watcher">
      <p className={s.status} role="status">
        <span className={s.signal} data-tone={watch.live ? "good" : "bad"}>
          {title}
        </span>
        {watch.live
          ? open.map((incident) => <Headline key={incident.id} incident={incident} />)
          : null}
      </p>
      {watcher.off_reason ? <p className={s.text}>Switched off: {watcher.off_reason}</p> : null}
      {gap ? (
        <p className={s.quiet}>
          Nothing was measured from {formatDateTime(gap.started_at)} to{" "}
          {formatDateTime(gap.ended_at)}
          {watcher.gaps.total > 1 ? `, and in ${watcher.gaps.total - 1} other gaps` : ""}.
        </p>
      ) : null}
      {watcher.action ? <Action option={watcher.action} /> : null}
    </section>
  );
}

function TargetCard({ target, watch }: { target: Target; watch: Watch }) {
  const health = watch.live ? target.health : { code: "unknown", sentence: "Not known" };
  const last = timeText(target.last_reading_at);
  return (
    <li className={s.target} aria-label={target.name}>
      <p className={s.head}>
        <span className={s.name}>{target.name}</span>
        <StatusPill
          status={health.sentence}
          tone={HEALTH[health.code as keyof typeof HEALTH] ?? "neutral"}
        />
      </p>
      <p className={s.quiet}>
        {target.production ? "Production" : "Test"} · version {target.version ?? NOT_KNOWN}
        {target.deployed_at ? `, deployed ${formatDateTime(target.deployed_at)}` : ""}
      </p>
      <p className={s.quiet}>
        {watch.live
          ? `Read ${last}`
          : target.health.code === "unknown"
            ? `No fresh reading. Last read ${last}`
            : `No fresh reading. Last seen ${target.health.sentence.replace(/\.$/, "").toLowerCase()}, ${last}`}
        {target.blind_since
          ? `. Readings not coming through since ${formatDateTime(target.blind_since)}`
          : ""}
      </p>
      {/* The rule for production is said once, in the limits card. */}
      {target.recovery.code === "ask_every_time" ? null : (
        <p className={s.quiet}>
          {target.recovery.sentence}
          {target.recovery.until ? ` Ends ${formatDateTime(target.recovery.until)}.` : ""}
        </p>
      )}
    </li>
  );
}

function Part({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className={s.part} aria-label={title}>
      <h3 className={s.label}>{title}</h3>
      {children}
    </section>
  );
}

function Panel({
  title,
  description,
  actions,
  children,
}: {
  title: string;
  description?: string;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <Card title={title} aria-label={title} description={description} actions={actions}>
      {children}
    </Card>
  );
}

function Known({ incident }: { incident: Incident }) {
  const { cause } = incident;
  return (
    <Panel title="What is known">
      {cause ? (
        <div className={s.cause}>
          {cause.code === "estimate" ? (
            <IconCircleDashed className={s.warn} size={18} stroke={1.5} aria-hidden />
          ) : (
            <IconCheck className={s.good} size={18} stroke={1.5} aria-hidden />
          )}
          <div>
            <p className={s.name}>{cause.sentence}</p>
            <p className={cause.code === "estimate" ? s.warn : s.quiet}>
              {cause.code === "estimate" ? "Cause: a model's estimate, not verified" : "Cause"}
            </p>
            {cause.written_by === "model" ? (
              <p className={s.quiet}>
                Written by a model from logs that cannot be trusted
                {cause.confidence ? `; it calls its own confidence ${cause.confidence}` : ""}.
              </p>
            ) : null}
            {cause.unknowns.map((unknown) => (
              <p key={unknown} className={s.quiet}>
                Not known: {unknown}
              </p>
            ))}
          </div>
        </div>
      ) : (
        <p className={s.quiet}>Cause not known.</p>
      )}
      <ul className={s.rows}>
        {incident.signals.items.map((signal) => (
          <li key={signal.name}>
            <p className={s.text}>{signal.sentence}</p>
            <p className={s.quiet}>
              {signal.readings} failed readings, last {formatDateTime(signal.last_at)}
            </p>
          </li>
        ))}
      </ul>
      <More list={incident.signals} />
    </Panel>
  );
}

const WAITING = "proposed";

/** One step of a fix: when who or how follows, the step's sentence does not end before it. */
function stepText(done: Fix["steps"]["items"][number]): string {
  const by = done.by ? ` by ${who(done.by)}` : "";
  const how = done.method === "touch-id" ? " with Touch ID" : "";
  return by || how ? `${done.sentence.replace(/\.$/, "")}${by}${how}` : done.sentence;
}

/** What was prepared, and what was done and with whose approval. The two are never mixed. */
function Steps({ incident }: { incident: Incident }) {
  const { step, fix } = incident;
  const waiting = step?.state.code === WAITING;
  return (
    <>
      {step && waiting ? (
        <Panel title="Waiting on you" actions={<StatusPill status="Not done" tone="warn" />}>
          <p className={s.name}>{step.sentence}</p>
          <p className={s.text}>
            {sentences(
              step.state.sentence,
              `Nothing has been done${step.prepared_at ? `; prepared ${formatDateTime(step.prepared_at)}` : ""}`,
            )}
          </p>
          {step.database ? <p className={s.text}>{step.database.sentence}</p> : null}
          {step.goes_with_it?.items.map((later) => (
            <p key={later.sentence} className={s.warn}>
              {later.sentence}
              {later.run_id === null ? null : (
                <>
                  {" "}
                  <RunLink id={later.run_id}>Run {later.run_id}</RunLink>
                </>
              )}
            </p>
          ))}
          {step.code === "rollback" && step.goes_with_it === null ? (
            <p className={s.warn}>Which later fixes would be removed is not known.</p>
          ) : null}
          <p className={s.text}>
            <Anchor component={Link} to="/" fz="inherit">
              Decide it on Needs you
            </Anchor>
          </p>
          {step.by_hand ? (
            <details className={s.fold}>
              <summary>Going back by hand loses data</summary>
              <Action option={step.by_hand} />
            </details>
          ) : null}
        </Panel>
      ) : null}
      <Panel title="Done">
        {step && !waiting ? (
          <>
            <p className={s.text}>{sentences(step.sentence, step.state.sentence)}</p>
            <p className={s.quiet}>
              {step.authority === "standing_rule"
                ? `Without a new approval, under the standing rule of ${who(step.approved_by)}`
                : `Approved by ${who(step.approved_by)}, ${timeText(step.approved_at)}`}
              {step.started_at ? `; started ${formatDateTime(step.started_at)}` : ""}
              {step.finished_at ? `; finished ${formatDateTime(step.finished_at)}` : ""}
            </p>
            {step.state.code === "stopped" ? (
              <p className={s.warn}>{step.reason.sentence}</p>
            ) : null}
          </>
        ) : null}
        {fix ? (
          <>
            <p className={s.text}>
              Fix: <RunLink id={fix.run_id}>{runNumbers(fix)}</RunLink>. {fix.stage.sentence}
            </p>
            <ol className={s.rows}>
              {fix.steps.items.map((done) => (
                <li key={done.sentence} className={s.step}>
                  <IconCheck className={s.good} size={16} stroke={2} aria-hidden />
                  <span className={s.grow}>{stepText(done)}</span>
                  <span className={s.when}>{done.at ? formatDayTime(done.at) : NOT_KNOWN}</span>
                </li>
              ))}
            </ol>
            <More list={fix.steps} />
          </>
        ) : null}
        {!fix && (!step || waiting) ? (
          <p className={s.quiet}>Nothing has been done to the service.</p>
        ) : null}
      </Panel>
    </>
  );
}

/** "The service answers again" and "customers are fine again" are different claims. */
function Customers({ incident, live }: { incident: Incident; live: boolean }) {
  const answers = !live ? "neutral" : incident.answers_again_at ? "good" : "bad";
  return (
    <Part title="For customers">
      <div className={s.well}>
        <p className={s.signal} data-tone={answers}>
          {!live
            ? `Whether the service answers now is ${NOT_KNOWN}.`
            : incident.answers_again_at
              ? `The service answers again since ${formatDateTime(incident.answers_again_at)}.`
              : "The service does not answer properly yet."}
          {incident.state.code === "settling"
            ? ` Watched until ${incident.watching_until ? `${formatDateTime(incident.watching_until)} at the earliest` : `a time ${NOT_KNOWN}`}.`
            : ""}
        </p>
        <p className={s.signal} data-tone={incident.still_wrong ? "warn" : "neutral"}>
          Still wrong for customers: {incident.still_wrong?.sentence ?? `${NOT_KNOWN}.`}
        </p>
        {incident.still_wrong ? null : (
          <p className={s.quiet}>
            The watcher measures whether the service answers, not whether what it produced is right.
          </p>
        )}
        <p className={s.quiet}>
          No message to customers is recorded: the Factory sends notices to you only.
        </p>
      </div>
    </Part>
  );
}

function Told({ incident }: { incident: Incident }) {
  return (
    <Panel title="Notices to you">
      {incident.notices.total === 0 ? <p className={s.quiet}>No notice recorded.</p> : null}
      <ul className={s.rows}>
        {incident.notices.items.map((notice) => (
          <li key={notice.kind} className={s.notice}>
            <span className={s.when}>{formatDayTime(notice.created_at)}</span>
            <span className={s.grow}>{notice.sentence.replace(/\.$/, "")}</span>
            <span className={notice.state.code === "sent" ? s.sent : s.unsent}>
              {notice.state.sentence}
              {notice.sent_at ? ` ${formatDayTime(notice.sent_at)}` : ""}
              {notice.attempts > 1 ? `, ${notice.attempts} tries` : ""}
            </span>
          </li>
        ))}
      </ul>
      <More list={incident.notices} />
    </Panel>
  );
}

function FollowupRow({ item }: { item: Followup }) {
  const done = item.state?.code === "done";
  return (
    <li className={s.followup}>
      {/* The state is in the words beside it; the box only repeats it for the eye. */}
      <span className={s.box} data-done={done || undefined} aria-hidden>
        {done ? <IconCheck size={11} stroke={3} /> : null}
      </span>
      <div className={s.grow}>
        <p className={s.text}>
          {item.label}: {item.state?.sentence ?? `state ${NOT_KNOWN}`}
        </p>
        <p className={s.quiet}>
          {item.run_id === null ? null : <RunLink id={item.run_id}>Run {item.run_id}</RunLink>}
          {item.ticket === null ? null : item.url ? (
            <Anchor href={item.url} fz="inherit">
              Ticket {item.ticket}
            </Anchor>
          ) : (
            `Ticket ${item.ticket} in the tracker`
          )}
        </p>
        {item.command ? (
          <FoldedCommand
            summary="Command"
            command={item.command}
            label={`command: ${item.label}`}
          />
        ) : null}
      </div>
    </li>
  );
}

function After({ incident }: { incident: Incident }) {
  return (
    <Part title="After this incident">
      {incident.followups.total === 0 ? <p className={s.quiet}>No follow-up recorded.</p> : null}
      <ul className={s.followups}>
        {incident.followups.items.map((item) => (
          <FollowupRow key={item.label} item={item} />
        ))}
      </ul>
      <More list={incident.followups} />
    </Part>
  );
}

const titleOf = (incident: Incident) => `Incident ${incident.id} · ${incident.target}`;

/** How long the service has failed: to its answer, or so far while it is still being read. */
function Lasted({ incident, live, readAt }: { incident: Incident; live: boolean; readAt: string }) {
  const until = incident.answers_again_at ?? (live && !incident.closed_at ? readAt : null);
  if (until === null) return null;
  return (
    <p className={s.figure}>
      <strong>{durationText((Date.parse(until) - Date.parse(incident.started_at)) / 1000)}</strong>{" "}
      <span className={s.quiet}>
        {incident.answers_again_at ? "until it answered again" : "failing so far"}
      </span>
    </p>
  );
}

interface Shown {
  incident: Incident;
  live: boolean;
  readAt: string;
}

/** Three columns: how it stands, what is known, and what waits or was done. */
function Details({
  incident,
  live,
  readAt,
  title,
  description,
  actions,
}: Shown & { title: string; description?: string; actions?: ReactNode }) {
  return (
    <div className={s.columns}>
      <div>
        <Card title={title} description={description} actions={actions}>
          <div className={s.overview}>
            <div>
              <Lasted incident={incident} live={live} readAt={readAt} />
              <p className={s.quiet}>
                {incident.closed_at ? "Failing from" : "Failing since"}{" "}
                {formatDateTime(incident.started_at)}; recorded as an incident{" "}
                {formatDateTime(incident.opened_at)}.
                {incident.returns > 0 ? ` It failed again ${incident.returns} times.` : ""}
              </p>
            </div>
            <Customers incident={incident} live={live} />
            <After incident={incident} />
          </div>
        </Card>
      </div>
      <div>
        <Known incident={incident} />
        <Told incident={incident} />
      </div>
      <div>
        <Steps incident={incident} />
      </div>
    </div>
  );
}

function OpenIncident({ incident, live, readAt }: Shown) {
  return (
    <section aria-label={titleOf(incident)}>
      <Details
        incident={incident}
        live={live}
        readAt={readAt}
        title={titleOf(incident)}
        description={
          live ? incident.state.sentence : "Open when last recorded. Its state now is not known."
        }
        actions={
          <StatusPill
            status={!live ? "Not known" : incident.state.code === "settling" ? "Settling" : "Open"}
            tone={!live ? "neutral" : incident.state.code === "settling" ? "warn" : "bad"}
          />
        }
      />
    </section>
  );
}

/** A closed incident takes one line; the rest opens under it. */
function Closed({ incident, readAt }: { incident: Incident; readAt: string }) {
  const { step, fix } = incident;
  const done = fix
    ? `Fixed by run ${fix.run_id}, approved`
    : step?.started_at
      ? `${step.code === "restart" ? "Restarted" : "Went back"} ${step.authority === "standing_rule" ? "under the standing rule" : "after approval"}`
      : "Nothing was done to the service";
  return (
    <li>
      <details>
        <summary>
          {titleOf(incident)} · {formatDateTime(incident.started_at)} ·{" "}
          {incident.close_reason ??
            (incident.answers_again_at
              ? `answered again ${formatDateTime(incident.answers_again_at)}`
              : "recovery was not measured")}
          {" · "}
          {done}
        </summary>
        {/* What a closed incident holds is history: a quiet watcher does not make it unknown. */}
        <Details incident={incident} live readAt={readAt} title="How it went" />
      </details>
    </li>
  );
}

/** What the page cannot tell while the watcher is not heard, so a calm page is not read as a healthy one. */
function Unread({ open }: { open: Incident[] }) {
  const waiting = open.filter((incident) => incident.step?.state.code === WAITING).length;
  return (
    <Panel title="While nothing is read">
      <ul className={s.rules}>
        <li>
          <span>No service is shown as healthy</span>
          <span className={s.warn}>Not known</span>
        </li>
        <li>
          <span>New incidents</span>
          <span className={s.warn}>Cannot be noticed</span>
        </li>
        {waiting ? (
          <li>
            <span>Steps last seen waiting for your approval</span>
            <span className={s.when}>{waiting}, listed below</span>
          </li>
        ) : null}
      </ul>
    </Panel>
  );
}

function Limits() {
  return (
    <Panel title="What happens in production" actions={<MayDoAloneLink />}>
      <ul className={`${s.rules} ${s.across}`}>
        <li>
          <span>Any production step</span>
          <span className={s.when}>Waits for a signed approval</span>
        </li>
        <li>
          <span>Acting without a person</span>
          <span className={s.when}>Nothing is automatic</span>
        </li>
        <li>
          <span>Switching a feature off</span>
          <span className={s.when}>Never</span>
        </li>
      </ul>
    </Panel>
  );
}

const SETUP = [
  "Name the service in the Factory's configuration and say if it is production or a test",
  "Say how to check it and what counts as failing",
  "Start the watcher",
];

function NothingWatched() {
  return (
    <Panel title="Nothing is watched yet" description="No incident does not mean healthy.">
      <ol className={s.rules}>
        {SETUP.map((step, index) => (
          <li key={step}>
            <span>
              {index + 1} · {step}
            </span>
          </li>
        ))}
      </ol>
    </Panel>
  );
}

function Body({ data, watch, readAt }: { data: ProductionData; watch: Watch; readAt: string }) {
  const { targets, open, closed } = data;
  if (targets.total === 0 && open.total === 0 && closed.total === 0) return <NothingWatched />;
  return (
    <>
      <section aria-label="What is watched">
        {targets.total === 0 ? <p className={s.quiet}>Nothing is watched now.</p> : null}
        <ul className={s.targets}>
          {targets.items.map((target) => (
            <TargetCard key={target.name} target={target} watch={watch} />
          ))}
        </ul>
        <More list={targets} />
      </section>
      {watch.live ? null : <Unread open={open.items} />}
      {open.total === 0 ? (
        <p className={s.text}>
          {watch.live
            ? "No incident is open."
            : "No incident was open when last read; one may have started since."}
        </p>
      ) : null}
      {open.items.map((incident) => (
        <OpenIncident key={incident.id} incident={incident} live={watch.live} readAt={readAt} />
      ))}
      <More list={open} />
      <Panel
        title="Closed incidents"
        description={
          closed.total === 0
            ? "No incident was closed in the last 7 days."
            : "Closed in the last 7 days, newest first."
        }
      >
        <ul className={s.closed}>
          {closed.items.map((incident) => (
            <Closed key={incident.id} incident={incident} readAt={readAt} />
          ))}
        </ul>
        <More list={closed} />
      </Panel>
      <Limits />
    </>
  );
}

export function Production() {
  const { data, error, refetch, dataUpdatedAt } = useQuery({
    queryKey: ["factory", "production"],
    queryFn: ({ signal }) => readFactory<ProductionData>("production", signal),
    refetchInterval: pageEvery,
  });
  const passed = useSecondsSince(dataUpdatedAt);
  const watch = data ? watchOf(data.data.watcher, data.readAt, passed) : null;
  return (
    <Page
      title="Production"
      width="full"
      actions={data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}</p> : undefined}
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <PageLoadError error={error} what="production view" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the watcher's records" /> : null}
      {data && watch ? (
        <>
          <WatcherLine watcher={data.data.watcher} watch={watch} open={data.data.open.items} />
          <Body data={data.data} watch={watch} readAt={data.readAt} />
        </>
      ) : null}
    </Page>
  );
}
