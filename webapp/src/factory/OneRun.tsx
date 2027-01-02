import { Anchor } from "@mantine/core";
import { IconRoute } from "@tabler/icons-react";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useRouterState } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { LoadError } from "@/components/LoadError";
import { Crumbs } from "@/components/PageHeading";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Columns } from "@/components/page/Columns";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { Timeline, type TimelineEntry } from "@/components/page/Timeline";
import { EmptyState, StatusPill } from "@/components/primitives";
import type { Tone } from "@/components/theme/tone";
import { formatDateTime, formatRelative } from "@/lib/format";
import { FactoryError, readFactory } from "./api";
import {
  Attention,
  CommandBox,
  costNote,
  dollars,
  durationText,
  EVERY,
  earlierRuns,
  NOT_KNOWN,
  OptionList,
  rangeText,
  runLabel,
  runNumbers,
  timeText,
  whoText,
  words,
} from "./common";
import s from "./oneRun.module.css";
import type { Evidence, Finding, Message, Run, RunAnswer, Step } from "./oneRun.types";

const SEVERITIES = ["critical", "high", "medium", "low"];
const SEVERITY_TONES: Record<string, Tone> = { critical: "bad", high: "bad", medium: "warn" };

const estimateText = (estimate: Run["estimate"]) =>
  estimate ? `${rangeText(estimate)}, from ${earlierRuns(estimate.runs_compared)}` : NOT_KNOWN;

const costEstimateText = (estimate: Run["cost_estimate"]) =>
  estimate
    ? `${dollars(estimate.low_usd)} to ${dollars(estimate.high_usd)}, from ${earlierRuns(estimate.runs_compared)}`
    : NOT_KNOWN;

function Fact({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div>
      <dt>{name}</dt>
      <dd>{children}</dd>
    </div>
  );
}

function Facts({ run }: { run: Run }) {
  const note = costNote(run.cost);
  return (
    <Card aria-label="About this run">
      <dl className={s.facts}>
        <Fact name="Run">{runNumbers(run)}</Fact>
        <Fact name="Project">{run.project ?? NOT_KNOWN}</Fact>
        <Fact name="Workspace">{run.workspace ?? NOT_KNOWN}</Fact>
        <Fact name="Stage">{run.stage?.sentence ?? NOT_KNOWN}</Fact>
        <Fact name="Started">{timeText(run.started_at)}</Fact>
        {run.finished_at ? <Fact name="Finished">{timeText(run.finished_at)}</Fact> : null}
        <Fact name="Elapsed">{durationText(run.elapsed_seconds)}</Fact>
        <Fact name="Active work so far">{durationText(run.active_seconds)}</Fact>
        <Fact name="Estimated active work">{estimateText(run.estimate)}</Fact>
        <Fact name="Active work left">{estimateText(run.remaining)}</Fact>
        <Fact name="Cost">
          {dollars(run.cost.usd)}
          {note ? <span className={s.note}>{note}</span> : null}
        </Fact>
        <Fact name="Cost estimate">{costEstimateText(run.cost_estimate)}</Fact>
      </dl>
    </Card>
  );
}

function DecisionBlock({ run }: { run: Run & { decision: NonNullable<Run["decision"]> } }) {
  const { decision } = run;
  const waited = decision.waiting_since
    ? `Waiting since ${formatDateTime(decision.waiting_since)} (${formatRelative(decision.waiting_since)})`
    : `Waiting since: ${NOT_KNOWN}`;
  const who = whoText(decision.who);
  return (
    <Card
      title="Waiting on you"
      aria-label="Waiting on you"
      actions={<Attention risk={decision.risk} />}
    >
      <p className={s.question}>{decision.question}</p>
      <p className={s.text}>{decision.sentence}</p>
      {decision.blocks ? <p className={s.text}>Blocks: {decision.blocks}</p> : null}
      <p className={s.quiet}>
        {waited}
        {who ? ` · ${who}` : ""}
      </p>
      <OptionList
        options={decision.options}
        note={decision.options_note}
        about={`run ${run.run_id}`}
      />
    </Card>
  );
}

/** The step that keeps failing, and the ways out of it. */
function StuckStep({ step }: { step: Step }) {
  const { stuck } = step;
  if (!stuck) return null;
  const facts = [
    stuck.since ? `First failure ${formatDateTime(stuck.since)}` : null,
    stuck.tries === null ? null : `${stuck.tries} failures`,
    stuck.cost ? `Cost ${dollars(stuck.cost.usd)}` : null,
    stuck.cost ? costNote(stuck.cost) : null,
  ].filter(Boolean);
  return (
    <section className={s.stuck} aria-label={`Stuck: ${step.sentence}`}>
      <div className={s.head}>
        <span>
          {step.sentence}: {stuck.sentence}
        </span>
        <StatusPill status="Stuck" tone="bad" />
      </div>
      {facts.length ? <p className={s.quiet}>{facts.join(" · ")}</p> : null}
      <OptionList options={stuck.options} about={`the stuck step ${step.code}`} />
    </section>
  );
}

function stepEntry(step: Step, index: number): TimelineEntry {
  const waiting = step.state.code === "not_started";
  const running = step.state.code === "running";
  const stopped = step.state.code === "stopped" || step.state.code === "failed";
  // A step that has not started has no start and no duration to be unknown about.
  const facts = waiting
    ? [step.role && words(step.role), step.provider].filter(Boolean)
    : [
        step.role ? words(step.role) : `Role ${NOT_KNOWN}`,
        step.provider ?? `Provider ${NOT_KNOWN}`,
        `Started ${timeText(step.started_at)}`,
        `${running ? "So far" : "Took"} ${durationText(step.duration_seconds)}`,
      ];
  return {
    key: `${step.code}-${index}`,
    title: step.sentence,
    state: waiting ? "upcoming" : running ? "current" : stopped ? undefined : "done",
    tone: stopped ? "bad" : undefined,
    note: step.state.sentence,
    at: facts.length ? facts.join(" · ") : undefined,
    badge:
      step.attempts > 1 ? <StatusPill status={`${step.attempts} tries`} tone="warn" /> : undefined,
  };
}

/** A card for one list: its rows, "and N more" for those not sent, and a sentence when there are none. */
function Section({
  title,
  description,
  total,
  shown,
  empty,
  children,
}: {
  title: string;
  description?: string;
  total: number;
  shown: number;
  empty: string;
  children: ReactNode;
}) {
  return (
    <Card title={title} description={description} aria-label={title}>
      {total === 0 ? <p className={s.quiet}>{empty}</p> : children}
      {total > shown ? <p className={s.more}>and {total - shown} more</p> : null}
    </Card>
  );
}

const severityRank = (finding: Finding) => {
  const at = SEVERITIES.indexOf(finding.severity);
  return at === -1 ? SEVERITIES.length : at;
};

/** Open findings first, the most severe at the top. */
const byNeed = (a: Finding, b: Finding) =>
  Number(a.state !== "open") - Number(b.state !== "open") || severityRank(a) - severityRank(b);

function FindingRow({ finding, replies }: { finding: Finding; replies: Message[] }) {
  return (
    <li>
      <div className={s.head}>
        <span>{finding.title}</span>
        <span className={s.links}>
          <StatusPill
            status={`${words(finding.severity)} severity`}
            tone={SEVERITY_TONES[finding.severity] ?? "neutral"}
          />
          <StatusPill
            status={words(finding.state)}
            tone={finding.state === "open" ? "warn" : "neutral"}
          />
        </span>
      </div>
      <p className={s.text}>{finding.sentence ?? "no description"}</p>
      {replies.map((reply) => (
        <p key={reply.id} className={s.reply}>
          {words(reply.sender)}: {reply.reason ?? "no reason recorded"}
        </p>
      ))}
      {finding.decider ? <p className={s.decider}>{finding.decider}</p> : null}
      {finding.options ? (
        <OptionList options={finding.options} about={`the finding ${finding.title}`} />
      ) : null}
    </li>
  );
}

const RESULTS = {
  false: { rank: 0, tone: "bad", label: "Failed" },
  null: { rank: 1, tone: "neutral", label: "Not known" },
  true: { rank: 2, tone: "good", label: "Passed" },
} as const;

function EvidenceRow({ evidence }: { evidence: Evidence }) {
  const result = RESULTS[`${evidence.passed}`];
  return (
    <li>
      <div className={s.head}>
        <span>{evidence.sentence}</span>
        <StatusPill status={result.label} tone={result.tone} />
      </div>
      <p className={s.quiet}>Recorded {timeText(evidence.recorded_at)}</p>
    </li>
  );
}

/** A topic names a finding by its long id; on screen the finding's title stands for it. */
function topicText(topic: string, findings: Finding[]): string {
  const finding = findings.find((item) => topic === `finding:${item.id}`);
  return finding
    ? `about: ${finding.title}`
    : topic.startsWith("finding:")
      ? "about a finding"
      : topic;
}

function MessageRow({ message, findings }: { message: Message; findings: Finding[] }) {
  return (
    <li>
      <div className={s.head}>
        <span>
          {words(message.kind)}: {message.sender} to {message.receiver}
          {message.topic ? ` · ${topicText(message.topic, findings)}` : ""}
        </span>
        <StatusPill
          status={message.settled ? "Settled" : "Open"}
          tone={message.settled ? "neutral" : "warn"}
        />
      </div>
      <p className={s.text}>{message.reason ?? "no reason recorded"}</p>
      <p className={s.quiet}>{timeText(message.created_at)}</p>
    </li>
  );
}

function Details({ answer }: { answer: RunAnswer }) {
  const { run, steps, findings, evidence, messages, commands } = answer;
  const open = messages.open_disagreements;
  return (
    <>
      <Facts run={run} />
      {run.decision ? <DecisionBlock run={{ ...run, decision: run.decision }} /> : null}
      {run.held ? (
        <Callout tone="warn" title="Held">
          {run.held.sentence}
          {run.held.binds ? ` ${run.held.binds}` : null}
        </Callout>
      ) : null}
      <Columns
        asideWidth={420}
        main={
          <>
            <Section
              title="Steps"
              total={steps.total}
              shown={steps.items.length}
              empty="No steps recorded."
            >
              <Timeline label="Steps" entries={steps.items.map(stepEntry)} />
              {steps.items.map((step) => (
                <StuckStep key={step.code} step={step} />
              ))}
            </Section>
            <Section
              title="Findings"
              total={findings.total}
              shown={findings.items.length}
              empty="Checked: there are no findings."
            >
              <ul className={s.rows}>
                {[...findings.items].sort(byNeed).map((finding) => (
                  <FindingRow
                    key={finding.id}
                    finding={finding}
                    replies={messages.items.filter((m) => m.topic === `finding:${finding.id}`)}
                  />
                ))}
              </ul>
            </Section>
            <Section
              title="Evidence"
              total={evidence.total}
              shown={evidence.items.length}
              empty="No evidence recorded."
            >
              <ul className={s.rows}>
                {[...evidence.items]
                  .sort((a, b) => RESULTS[`${a.passed}`].rank - RESULTS[`${b.passed}`].rank)
                  .map((item, index) => (
                    // biome-ignore lint/suspicious/noArrayIndexKey: evidence carries no id
                    <EvidenceRow key={index} evidence={item} />
                  ))}
              </ul>
            </Section>
          </>
        }
        aside={
          <>
            <Section
              title="Team messages"
              description={
                open === 0
                  ? "No open disagreements"
                  : `${open} open ${open === 1 ? "disagreement" : "disagreements"}`
              }
              total={messages.total}
              shown={messages.items.length}
              empty="No messages between the team."
            >
              <ul className={s.rows}>
                {[...messages.items]
                  .sort((a, b) => Number(a.settled) - Number(b.settled))
                  .map((message) => (
                    <MessageRow key={message.id} message={message} findings={findings.items} />
                  ))}
              </ul>
            </Section>
            <Section
              title="What you can do"
              description="Only what the program accepts now. Copy a command and run it in a terminal."
              total={commands.length}
              shown={commands.length}
              empty="There is nothing to do for this run."
            >
              <ul className={s.rows}>
                {commands.map((entry) => (
                  <li key={entry.label}>
                    <div className={s.head}>{entry.label}</div>
                    <p className={s.text}>{entry.sentence}</p>
                    <CommandBox command={entry.command} label={`command: ${entry.label}`} />
                  </li>
                ))}
              </ul>
            </Section>
          </>
        }
      />
    </>
  );
}

function OtherPages() {
  return (
    <div className={s.links}>
      {[
        ["/", "Needs you"],
        ["/now", "Factory now"],
        ["/work", "Work"],
      ].map(([to, name]) => (
        <Anchor key={to} component={Link} to={to as never} fz="inherit">
          {name}
        </Anchor>
      ))}
    </div>
  );
}

function Found({ id }: { id: string }) {
  const navigate = useNavigate();
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "run", id],
    queryFn: ({ signal }) => readFactory<RunAnswer>(`runs/${id}`, signal),
    refetchInterval: EVERY,
  });

  const run = data?.data.run;
  // An answer the program wrote itself, as opposed to one that did not arrive or could not be read.
  const refused =
    error instanceof FactoryError && !["unreachable", "unreadable"].includes(error.code)
      ? error
      : null;
  return (
    <Page
      title={run ? (run.title ?? runLabel(run)) : `Run ${id}`}
      sub={run?.state.sentence}
      breadcrumb={
        run ? (
          <Crumbs
            items={[
              { label: "Work", onClick: () => void navigate({ to: "/work" as never }) },
              { label: runNumbers(run) },
            ]}
          />
        ) : undefined
      }
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          {refused ? `${refused.message} ` : null}
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {refused && !data ? (
        <>
          <Callout
            tone="warn"
            title={
              refused.code === "not_found" ? "Run not found" : "The Factory could not show this"
            }
            role="alert"
          >
            {refused.message}
          </Callout>
          <OtherPages />
        </>
      ) : null}
      {error && !refused && !data ? (
        <LoadError error={error} what="run" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the run" /> : null}
      {data ? <Details answer={data.data} /> : null}
      {data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}</p> : null}
    </Page>
  );
}

export function OneRun() {
  const search = useRouterState({ select: (state) => state.location.searchStr });
  const id = new URLSearchParams(search).get("id");
  if (id !== null && /^\d+$/.test(id)) return <Found key={id} id={id} />;
  return (
    <Page title="One run">
      {id === null ? (
        <EmptyState
          icon={IconRoute}
          title="No run chosen"
          body="Open a run from Needs you, Factory now or Work."
          actions={<OtherPages />}
        />
      ) : (
        <>
          <Callout tone="warn" title="This is not a run number" role="alert">
            The address must name a run by a whole number.
          </Callout>
          <OtherPages />
        </>
      )}
    </Page>
  );
}
