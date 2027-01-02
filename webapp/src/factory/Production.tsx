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
import { type Option, readFactory, type Who } from "./api";
import {
  CommandBox,
  durationText,
  EVERY,
  FoldedCommand,
  MayDoAloneLink,
  NOT_KNOWN,
  RunLink,
  runNumbers,
  timeText,
  words,
} from "./common";
import s from "./production.module.css";
import type {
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
    return (
      <p className={s.quiet}>
        {option.label}. {option.sentence}
      </p>
    );
  }
  return (
    <details className={s.fold}>
      <summary>{option.label}</summary>
      <p className={s.text}>{option.sentence}</p>
      <CommandBox command={option.command} label={`command: ${option.label}`} />
    </details>
  );
}

function WatcherLine({
  watcher,
  watch,
  readAt,
}: {
  watcher: Watcher;
  watch: Watch;
  readAt: string;
}) {
  const age = watch.age === null ? NOT_KNOWN : `${durationText(watch.age)} ago`;
  const gap = watcher.gaps.items[0];
  const title = watch.live
    ? `Watching. Last reading ${age}.`
    : `${watcher.state.code === "watching" ? "The watcher has gone quiet" : watcher.state.sentence}. Last reading: ${age}. The state of every target is not known.`;
  return (
    <section aria-label="Watcher">
      <Callout tone={watch.live ? "neutral" : "bad"} title={title} role="status">
        {watcher.off_reason ? <p className={s.text}>Switched off: {watcher.off_reason}</p> : null}
        <p className={s.quiet}>
          Read {formatDateTime(readAt)}.
          {gap
            ? ` Nothing was measured from ${formatDateTime(gap.started_at)} to ${formatDateTime(gap.ended_at)}${
                watcher.gaps.total > 1 ? `, and in ${watcher.gaps.total - 1} other gaps` : ""
              }.`
            : ""}
        </p>
        {watcher.action ? <Action option={watcher.action} /> : null}
      </Callout>
    </section>
  );
}

function TargetCard({ target, watch }: { target: Target; watch: Watch }) {
  const health = watch.live ? target.health : { code: "unknown", sentence: "Not known" };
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
        {target.deployed_at ? `, deployed ${formatDateTime(target.deployed_at)}` : ""}.{" "}
        {watch.live ? "Read" : "Last read"} {timeText(target.last_reading_at)}
        {target.blind_since
          ? `. Readings not coming through since ${formatDateTime(target.blind_since)}`
          : ""}
      </p>
      {/* The rule for production is said once, under the cards. */}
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
      <h3 className={s.heading}>{title}</h3>
      {children}
    </section>
  );
}

function Known({ incident }: { incident: Incident }) {
  const { cause } = incident;
  return (
    <Part title="What is known">
      <p className={s.text}>
        {incident.closed_at ? "Failing from" : "Failing since"}{" "}
        {formatDateTime(incident.started_at)}; recorded as an incident{" "}
        {formatDateTime(incident.opened_at)}.
        {incident.returns > 0 ? ` It failed again ${incident.returns} times.` : ""}
      </p>
      <ul className={s.list}>
        {incident.signals.items.map((signal) => (
          <li key={signal.name} className={s.text}>
            {signal.sentence}{" "}
            <span className={s.quiet}>
              {signal.readings} failed readings, last {formatDateTime(signal.last_at)}
            </span>
          </li>
        ))}
      </ul>
      <More list={incident.signals} />
      {cause ? (
        <>
          <p className={s.label}>
            {cause.code === "estimate" ? "Cause: a model's estimate, not verified" : "Cause"}
          </p>
          <p className={s.text}>{cause.sentence}</p>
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
        </>
      ) : (
        <p className={s.quiet}>Cause not known.</p>
      )}
    </Part>
  );
}

const WAITING = "proposed";

/** What was prepared, and what was done and with whose approval. The two are never mixed. */
function Steps({ incident }: { incident: Incident }) {
  const { step, fix } = incident;
  const waiting = step?.state.code === WAITING;
  return (
    <>
      {step && waiting ? (
        <Part title="Waiting on you">
          <p className={s.label}>{step.sentence}</p>
          <p className={s.text}>
            {step.state.sentence} Nothing has been done
            {step.prepared_at ? `; prepared ${formatDateTime(step.prepared_at)}` : ""}.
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
        </Part>
      ) : null}
      <Part title="Done">
        {step && !waiting ? (
          <>
            <p className={s.text}>
              {step.sentence} {step.state.sentence}
            </p>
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
            <ul className={s.list}>
              {fix.steps.items.map((done) => (
                <li key={done.sentence} className={s.quiet}>
                  {done.sentence}
                  {done.by ? ` by ${who(done.by)}` : ""}
                  {done.method === "touch-id" ? " with Touch ID" : ""}, {timeText(done.at)}
                </li>
              ))}
            </ul>
            <More list={fix.steps} />
          </>
        ) : null}
        {!fix && (!step || waiting) ? (
          <p className={s.quiet}>Nothing has been done to the service.</p>
        ) : null}
      </Part>
    </>
  );
}

/** "The service answers again" and "customers are fine again" are different claims. */
function Customers({ incident, live }: { incident: Incident; live: boolean }) {
  return (
    <Part title="For customers">
      <p className={s.text}>
        {!live
          ? `Whether the service answers now is ${NOT_KNOWN}.`
          : incident.answers_again_at
            ? `The service answers again since ${formatDateTime(incident.answers_again_at)}.`
            : "The service does not answer properly yet."}
        {incident.state.code === "settling"
          ? ` Watched until ${incident.watching_until ? `${formatDateTime(incident.watching_until)} at the earliest` : `a time ${NOT_KNOWN}`}.`
          : ""}
      </p>
      <p className={s.text}>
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
    </Part>
  );
}

function Told({ incident }: { incident: Incident }) {
  return (
    <Part title="Notices to you">
      {incident.notices.total === 0 ? <p className={s.quiet}>No notice recorded.</p> : null}
      <ul className={s.list}>
        {incident.notices.items.map((notice) => (
          <li key={notice.kind} className={s.quiet}>
            {notice.sentence.replace(/\.$/, "")}
            {" · "}
            <span className={notice.state.code === "sent" ? undefined : s.warn}>
              {notice.state.sentence}
              {notice.sent_at ? ` ${formatDateTime(notice.sent_at)}` : ""}
              {notice.attempts > 1 ? `, ${notice.attempts} tries` : ""}.
            </span>
          </li>
        ))}
      </ul>
      <More list={incident.notices} />
    </Part>
  );
}

function FollowupRow({ item }: { item: Followup }) {
  return (
    <li>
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
        <FoldedCommand summary="Command" command={item.command} label={`command: ${item.label}`} />
      ) : null}
    </li>
  );
}

function After({ incident }: { incident: Incident }) {
  return (
    <Part title="After this incident">
      {incident.followups.total === 0 ? <p className={s.quiet}>No follow-up recorded.</p> : null}
      <ul className={s.list}>
        {incident.followups.items.map((item) => (
          <FollowupRow key={item.label} item={item} />
        ))}
      </ul>
      <More list={incident.followups} />
    </Part>
  );
}

const titleOf = (incident: Incident) => `Incident ${incident.id} · ${incident.target}`;

function Details({ incident, live }: { incident: Incident; live: boolean }) {
  return (
    <div className={s.columns}>
      <div>
        <Known incident={incident} />
      </div>
      <div>
        <Steps incident={incident} />
      </div>
      <div>
        <Customers incident={incident} live={live} />
        <Told incident={incident} />
        <After incident={incident} />
      </div>
    </div>
  );
}

function OpenIncident({ incident, live }: { incident: Incident; live: boolean }) {
  return (
    <Card
      title={titleOf(incident)}
      aria-label={titleOf(incident)}
      description={
        live ? incident.state.sentence : "Open when last recorded. Its state now is not known."
      }
      actions={
        <StatusPill
          status={!live ? "Not known" : incident.state.code === "settling" ? "Settling" : "Open"}
          tone={!live ? "neutral" : incident.state.code === "settling" ? "warn" : "bad"}
        />
      }
    >
      <Details incident={incident} live={live} />
    </Card>
  );
}

/** A closed incident takes one line; the rest opens under it. */
function Closed({ incident }: { incident: Incident }) {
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
        <Details incident={incident} live />
      </details>
    </li>
  );
}

function Body({ data, watch }: { data: ProductionData; watch: Watch }) {
  const { targets, open, closed } = data;
  if (targets.total === 0 && open.total === 0 && closed.total === 0) {
    return (
      <EmptyState
        title="Nothing is watched yet"
        body="Name the services to watch in the Factory's configuration, then start the watcher."
      />
    );
  }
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
        <p className={s.quiet}>
          In production every step waits for a signed approval. Nothing is automatic there, and
          nothing switches a feature off. <MayDoAloneLink />
        </p>
      </section>
      {open.total === 0 ? (
        <p className={s.text}>
          {watch.live
            ? "No incident is open."
            : "No incident was open when last read; one may have started since."}
        </p>
      ) : null}
      {open.items.map((incident) => (
        <OpenIncident key={incident.id} incident={incident} live={watch.live} />
      ))}
      <More list={open} />
      <Card aria-label="Closed incidents">
        <h2 className={s.heading}>Closed incidents</h2>
        <p className={s.quiet}>
          {closed.total === 0
            ? "No incident was closed in the last 7 days."
            : "Closed in the last 7 days, newest first."}
        </p>
        <ul className={s.closed}>
          {closed.items.map((incident) => (
            <Closed key={incident.id} incident={incident} />
          ))}
        </ul>
        <More list={closed} />
      </Card>
    </>
  );
}

export function Production() {
  const { data, error, refetch, dataUpdatedAt } = useQuery({
    queryKey: ["factory", "production"],
    queryFn: ({ signal }) => readFactory<ProductionData>("production", signal),
    refetchInterval: EVERY,
  });
  const passed = useSecondsSince(dataUpdatedAt);
  const watch = data ? watchOf(data.data.watcher, data.readAt, passed) : null;
  return (
    <Page
      title="Production"
      width="full"
      sub="Is what customers use working, and if not, what was done and what waits for you?"
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <LoadError error={error} what="production view" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the watcher's records" /> : null}
      {data && watch ? (
        <>
          <WatcherLine watcher={data.data.watcher} watch={watch} readAt={data.readAt} />
          <Body data={data.data} watch={watch} />
        </>
      ) : null}
    </Page>
  );
}
