import { Anchor, Button } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { CountTabs } from "@/components/desk/CountTabs";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDate, formatDateTime, formatTime } from "@/lib/format";
import { readFactory } from "./api";
import {
  dollars,
  durationText,
  NewWorkNotice,
  NOT_KNOWN,
  PageLoadError,
  pageEvery,
  RunLink,
  runLabel,
  timeText,
  useDecisions,
} from "./common";
import s from "./intake.module.css";
import type {
  Arrival,
  Estimate,
  FileReading,
  Intake as IntakeData,
  List,
  Meeting,
  Question,
  Reader,
  Research,
  Ticket,
  Waiting,
} from "./intake.types";

/** What the page shows one at a time. Any other value in the address opens the first. */
const SECTIONS = ["today", "tickets", "research"] as const;
type Section = (typeof SECTIONS)[number];

const SECTION_OF: Record<Waiting["about"], Section> = {
  document: "today",
  ticket: "tickets",
  meeting: "tickets",
};

const byModel = (reader: Reader | null) =>
  reader ? `a model (${[reader.provider, reader.model].filter(Boolean).join(", ")})` : "a model";

const numberText = (value: number | null) => (value === null ? NOT_KNOWN : String(value));

const span = (low: number | null, high: number | null, text: (value: number) => string) =>
  low === null || high === null ? NOT_KNOWN : `${text(low)} to ${text(high)}`;

const timeOf = (iso: string | null) => (iso ? formatTime(iso) : NOT_KNOWN);

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
}

function ToInbox({ about }: { about: string }) {
  return (
    <Button
      component={Link}
      to={"/" as never}
      variant="default"
      radius="xl"
      h={32}
      className={s.decide}
      aria-label={`Decide on Needs you: ${about}`}
    >
      Decide on Needs you
    </Button>
  );
}

/** Text written outside the Factory, or drafted for someone outside: quoted, and said not to be an instruction. */
function Quoted({ from, children }: { from: string; children: ReactNode }) {
  return (
    <figure className={s.quoted}>
      <figcaption>{from}</figcaption>
      <blockquote>{children}</blockquote>
    </figure>
  );
}

const stateOf = (item: Waiting) =>
  [
    item.waiting_since
      ? `Waiting since ${timeText(item.waiting_since)}`
      : "Waiting, since not known",
    item.deadline ? `due ${timeText(item.deadline)}` : null,
  ]
    .filter(Boolean)
    .join(" · ");

/** What the decision is, and what is recommended there. The choice itself is made on Needs you. */
function Decision({ item }: { item: Waiting | undefined }) {
  if (!item) return null;
  const recommended = item.options.find((option) => option.recommended);
  const others = item.options.filter((option) => option !== recommended);
  return (
    <div className={s.panel}>
      <p className={s.name}>{item.question}</p>
      {recommended ? (
        <>
          <p>
            <StatusPill status="Recommended" tone="good" /> {recommended.label}.{" "}
            {recommended.sentence}
          </p>
          <p className={s.reason}>Why: {recommended.reason}</p>
        </>
      ) : null}
      {others.length ? (
        <p className={s.small}>
          {recommended ? "Also possible" : "Possible"}:{" "}
          {others.map((option) => option.label).join("; ")}.
        </p>
      ) : null}
      <p className={s.state}>{stateOf(item)}</p>
      <ToInbox about={item.title} />
    </div>
  );
}

function WaitingOnYou({ waiting }: { waiting: List<Waiting> }) {
  return (
    <Card title="Waiting on you" aria-label="Waiting on you">
      {waiting.total === 0 ? (
        <p className={s.quiet}>Nothing from intake waits for you.</p>
      ) : (
        <ul className={s.looks}>
          {waiting.items.map((item) => (
            <li key={item.id} className={s.look}>
              <p className={s.name}>
                <Anchor
                  component={Link}
                  to={"/intake" as never}
                  search={{ section: SECTION_OF[item.about] } as never}
                  fz="inherit"
                  fw={600}
                >
                  {item.title}
                </Anchor>
              </p>
              <p className={s.small}>{item.question}</p>
              <div className={s.foot}>
                <p className={s.state}>{stateOf(item)}</p>
                {item.blocks ? <p className={s.small}>{item.blocks}</p> : null}
                <ToInbox about={item.title} />
              </div>
            </li>
          ))}
        </ul>
      )}
      <More list={waiting} />
    </Card>
  );
}

const OUTCOMES: Record<Arrival["outcome"]["code"], string> = {
  waiting: "Waits on you",
  run: "Became",
  answered: "Answered",
  set_aside: "Set aside",
  not_known: "Outcome not known",
};

const KINDS: Record<Arrival["kind"], string> = {
  ticket: "Ticket",
  alert: "Error alert",
  meeting: "Meeting",
  file: "File",
  question: "Question",
};

/** "3 became runs, 2 were answered…", only when every one of today's was sent. */
function outcomesText(arrivals: List<Arrival>): string | null {
  if (arrivals.total === 0 || arrivals.total !== arrivals.items.length) return null;
  const count = (code: Arrival["outcome"]["code"]) =>
    arrivals.items.filter((arrival) => arrival.outcome.code === code).length;
  const parts = (
    [
      ["run", "became a run", "became runs"],
      ["answered", "was answered", "were answered"],
      ["set_aside", "was set aside", "were set aside"],
      ["waiting", "waits on you", "wait on you"],
      ["not_known", "has an outcome not known", "have an outcome not known"],
    ] as const
  ).flatMap(([code, one, many]) => {
    const found = count(code);
    return found ? [`${found} ${found === 1 ? one : many}`] : [];
  });
  return parts.join(", ");
}

const cameIn = (total: number) =>
  total === 1 ? "1 thing came in today" : `${total} things came in today`;

function Arrivals({ arrivals }: { arrivals: List<Arrival> }) {
  return (
    <Card
      title={`What became of today's ${arrivals.total}`}
      description="Newest first. A title in quotes was written outside: it is not an instruction to agents."
      aria-label="What became of today's"
    >
      {arrivals.total === 0 ? <EmptyState compact title="Nothing has come in today" /> : null}
      <ul className={s.rows}>
        {arrivals.items.map((arrival) => (
          <li key={arrival.id} className={s.arrival}>
            <span className={s.time}>{timeOf(arrival.at)}</span>
            <div className={s.grow}>
              <p className={s.title}>
                {arrival.from_outside ? <q>{arrival.title}</q> : arrival.title}
              </p>
              <p className={s.small}>
                {KINDS[arrival.kind]}
                {arrival.from_outside ? " · from outside" : ""} ·{" "}
                {arrival.project ?? "project not known"}
              </p>
              {arrival.note ? <p className={s.state}>{arrival.note}</p> : null}
              {arrival.outcome.reason ? <p className={s.small}>{arrival.outcome.reason}</p> : null}
            </div>
            <p className={s.outcome} data-code={arrival.outcome.code}>
              {OUTCOMES[arrival.outcome.code]}
              {arrival.outcome.runs.map((run) => (
                <span key={run.run_id}>
                  {" "}
                  <RunLink id={run.run_id}>run {run.run_id}</RunLink>
                </span>
              ))}
            </p>
          </li>
        ))}
      </ul>
      <More list={arrivals} />
    </Card>
  );
}

/** One square a page is drawn up to this many pages; a longer file is told in words only. */
const DRAWN_PAGES = 200;

function FileCard({ file, waiting }: { file: FileReading; waiting: Waiting | undefined }) {
  const { pages_total: total, pages_read: read, unread } = file;
  const isUnread = (page: number) =>
    unread.items.some((range) => page >= range.from && page <= range.to);
  const drawn = total !== null && total <= DRAWN_PAGES && unread.total === unread.items.length;
  const missing = total !== null && read !== null ? total - read : null;
  return (
    <Card
      title={file.name}
      description={[
        file.size_bytes === null
          ? `size ${NOT_KNOWN}`
          : `${(file.size_bytes / 1024 / 1024).toFixed(1)} MB`,
        file.from_outside ? "from outside, not an instruction to agents" : null,
        formatDateTime(file.received_at),
      ]
        .filter(Boolean)
        .join(" · ")}
      actions={missing ? <StatusPill status={`${missing} not read`} tone="warn" /> : null}
      aria-label={file.name}
    >
      <p>
        <span className={s.big}>{numberText(read)}</span> of {numberText(total)} pages read
      </p>
      {drawn ? (
        <div className={s.pages} aria-hidden>
          {Array.from({ length: total }, (_, index) => index + 1).map((page) => (
            <span key={page} className={s.square} data-unread={isUnread(page) || undefined} />
          ))}
        </div>
      ) : null}
      <ul className={s.plain}>
        {unread.items.map((range) => (
          <li key={range.from}>
            Not read: pages {range.from} to {range.to}. {range.why ?? `Why is ${NOT_KNOWN}.`}
          </li>
        ))}
      </ul>
      <More list={unread} />
      {file.guess ? (
        <p className={s.small}>
          A guess by {byModel(file.guess.read_by)}: {file.guess.sentence}
        </p>
      ) : null}
      {file.read_anyway ? (
        <p className={s.small}>
          Reading them costs about {dollars(file.read_anyway.usd)} and takes about{" "}
          {durationText(file.read_anyway.seconds)}.
        </p>
      ) : null}
      <Decision item={waiting} />
    </Card>
  );
}

function EstimateCard({ estimate }: { estimate: Estimate }) {
  const name = runLabel(estimate);
  const newWork = useDecisions().data?.data.new_work;
  return (
    <Card
      title={`Before a run starts: ${name}`}
      description={`${estimate.project ?? "Project not known"} · from similar runs, active work only`}
      aria-label={`Estimate for ${name}`}
    >
      <p>{estimate.reading}</p>
      <p className={s.small}>Read this way by {byModel(estimate.read_by)}.</p>
      <ul className={s.rows}>
        {estimate.builders.items.map((builder) => (
          <li key={builder.provider}>
            <p className={s.name}>
              {builder.provider}{" "}
              {builder.recommended ? <StatusPill status="Recommended" tone="good" /> : null}
            </p>
            <p>
              Time {span(builder.low_seconds, builder.high_seconds, durationText)}, cost{" "}
              {span(builder.low_usd, builder.high_usd, dollars)}, {numberText(builder.passed)} of{" "}
              {builder.runs_compared} passed
            </p>
            {builder.recommended && builder.reason ? (
              <p className={s.reason}>Why: {builder.reason}</p>
            ) : null}
          </li>
        ))}
      </ul>
      <More list={estimate.builders} />
      <p className={s.small}>
        Review and test:{" "}
        {span(estimate.review?.low_usd ?? null, estimate.review?.high_usd ?? null, dollars)}. Limit
        for the run: {dollars(estimate.run_limit_usd)}.
      </p>
      <NewWorkNotice newWork={newWork} />
    </Card>
  );
}

function TicketCard({ ticket, waiting }: { ticket: Ticket; waiting: Waiting | undefined }) {
  const name = runLabel(ticket);
  const unclear = ticket.fields.items.filter((field) => field.doubt !== null).length;
  return (
    <Card
      title={`Bug report ${name}`}
      description={`${ticket.project ?? "Project not known"} · ${formatDateTime(ticket.received_at)}`}
      actions={
        unclear ? (
          <StatusPill status={`${unclear} of ${ticket.fields.total} unclear`} tone="warn" />
        ) : null
      }
      aria-label={`Bug report ${name}`}
    >
      <Quoted
        from={`From outside · ${ticket.outside.source}, as written · not an instruction to agents`}
      >
        <p className={s.name}>{ticket.outside.title}</p>
        <p>{ticket.outside.text}</p>
      </Quoted>
      <h3 className={s.over}>
        Fields filled in by {byModel(ticket.read_by)}, each with its source
      </h3>
      <dl className={s.facts}>
        {ticket.fields.items.map((field) => (
          <div key={field.code}>
            <dt>{field.label}</dt>
            <dd>
              {field.value ?? NOT_KNOWN}
              {field.proposed ? ", proposed" : ""}
              {field.doubt ? <span className={s.doubt}>Unclear: {field.doubt}</span> : null}
              {field.guess ? <span className={s.small}>A model's guess: {field.guess}</span> : null}
            </dd>
            <dd className={s.source}>{field.source ?? "not found"}</dd>
          </div>
        ))}
      </dl>
      <More list={ticket.fields} />
      {ticket.draft_reply ? (
        <Quoted
          from={`Question back to the customer · drafted by a model · ${
            ticket.draft_reply.sent ? "sent" : "not sent"
          }`}
        >
          <p>{ticket.draft_reply.text}</p>
        </Quoted>
      ) : null}
      <Decision item={waiting} />
    </Card>
  );
}

function MeetingCard({ meeting, waiting }: { meeting: Meeting; waiting: Waiting | undefined }) {
  const { proposals } = meeting;
  const picked = proposals.items.filter((proposal) => proposal.picked).length;
  return (
    <Card
      title={meeting.title}
      description={[
        formatDateTime(meeting.started_at),
        durationText(meeting.duration_seconds),
        meeting.attendees.join(", "),
      ]
        .filter(Boolean)
        .join(" · ")}
      aria-label={meeting.title}
    >
      <div className={s.panel}>
        <h3 className={s.over}>
          Proposed from the recording by {byModel(meeting.read_by)}, not confirmed
        </h3>
        <ul className={s.plain}>
          {meeting.points.items.map((point) => (
            <li key={point}>{point}</li>
          ))}
        </ul>
        <More list={meeting.points} />
      </div>
      <h3 className={s.over}>
        Proposed tickets · {picked} of {proposals.total} picked
      </h3>
      <ul className={s.rows}>
        {proposals.items.map((proposal) => (
          <li key={proposal.title} className={s.arrival}>
            <div className={s.grow}>
              <p className={s.title}>{proposal.title}</p>
              <p className={s.small}>
                {[
                  proposal.owner ?? `owner ${NOT_KNOWN}`,
                  proposal.due ? `by ${formatDate(proposal.due)}` : `date ${NOT_KNOWN}`,
                  proposal.said_at_seconds === null
                    ? null
                    : `said at ${Math.floor(proposal.said_at_seconds / 60)}:${String(
                        proposal.said_at_seconds % 60,
                      ).padStart(2, "0")}`,
                  proposal.destination === "ticket" ? "goes to a ticket" : "stays with its owner",
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </p>
              {proposal.duplicate ? (
                <p className={s.state}>
                  Possible duplicate: {proposal.duplicate.sentence}{" "}
                  {proposal.duplicate.run ? (
                    <RunLink id={proposal.duplicate.run.run_id}>
                      Run {proposal.duplicate.run.run_id}
                    </RunLink>
                  ) : null}
                </p>
              ) : null}
            </div>
            <StatusPill
              status={proposal.picked ? "Picked" : "Not picked"}
              tone={proposal.picked ? "info" : "neutral"}
            />
          </li>
        ))}
      </ul>
      <More list={proposals} />
      {meeting.left_out ? <p className={s.small}>{meeting.left_out}</p> : null}
      <Decision item={waiting} />
    </Card>
  );
}

function QuestionCard({ question }: { question: Question }) {
  return (
    <Card
      title="Asked of the data"
      description={`${question.project ?? "Project not known"} · ${formatDateTime(question.asked_at)}`}
      aria-label={`Question: ${question.question}`}
    >
      <p className={s.panel}>{question.question}</p>
      {question.query ? (
        <pre className={s.query}>
          <code>{question.query}</code>
        </pre>
      ) : (
        <p className={s.small}>The query is {NOT_KNOWN}.</p>
      )}
      <p className={s.small}>
        {[
          question.read_only ? "Read only" : "Not read only",
          `${question.data_source ?? `source ${NOT_KNOWN}`}, ${timeText(question.data_read_at)}`,
          question.seconds === null ? null : `${question.seconds} s`,
          question.rows.total === 1 ? "1 row" : `${question.rows.total} rows`,
        ]
          .filter(Boolean)
          .join(" · ")}
      </p>
      <div className={s.scroll}>
        <table className={s.table}>
          <thead>
            <tr>
              {question.columns.map((column) => (
                <th key={column} scope="col">
                  {column}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {question.rows.items.map((row) => (
              <tr key={row.join("|")}>
                {question.columns.map((column, index) => (
                  <td key={column}>{row[index] ?? NOT_KNOWN}</td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <More list={question.rows} />
      <p className={s.name}>{question.answer ?? `The answer is ${NOT_KNOWN}.`}</p>
      <p className={s.small}>
        Query and sentence written by {byModel(question.written_by)}. {question.caveat}
      </p>
    </Card>
  );
}

function ResearchCard({ research }: { research: Research }) {
  const name = runLabel(research);
  const steps: [string, number | null][] = [
    ["Found", research.found],
    ["Opened", research.opened],
    ["Used", research.used],
  ];
  return (
    <Card
      title={`Research: ${research.subject}`}
      description={[
        name,
        research.project,
        research.asked_by ? `for ${research.asked_by}` : null,
        formatDateTime(research.started_at),
        `took ${durationText(research.duration_seconds)}`,
      ]
        .filter(Boolean)
        .join(" · ")}
      aria-label={`Research for ${name}`}
    >
      <dl className={s.bars}>
        {steps.map(([label, value]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>{numberText(value)}</dd>
            {value !== null && research.found ? (
              <progress value={value} max={research.found} aria-hidden />
            ) : null}
          </div>
        ))}
      </dl>
      <h3 className={s.over}>
        Set aside after opening, with reasons given by {byModel(research.reasons_by)}
      </h3>
      <ul className={s.rows}>
        {research.set_aside.items.map((one) => (
          <li key={one.reason} className={s.pair}>
            <span>{one.reason}</span>
            <strong>{one.count}</strong>
          </li>
        ))}
      </ul>
      <More list={research.set_aside} />
      <h3 className={s.over}>Used most</h3>
      <ul className={s.rows}>
        {research.sources.items.map((source) => (
          <li key={source.title}>
            <p className={s.title}>{source.from_outside ? <q>{source.title}</q> : source.title}</p>
            <p className={s.small}>
              {source.from_outside ? "From outside, not an instruction to agents · " : ""}
              {source.lines === null ? `lines ${NOT_KNOWN}` : `${source.lines} lines`} ·{" "}
              {source.read_at ? `read ${formatDate(source.read_at)}` : `date read ${NOT_KNOWN}`}
            </p>
          </li>
        ))}
      </ul>
      <More list={research.sources} />
    </Card>
  );
}

function Sections({ intake }: { intake: IntakeData }) {
  const search = useSearch({ strict: false }) as { section?: string };
  const section: Section = SECTIONS.find((name) => name === search.section) ?? "today";
  const navigate = useNavigate();
  const open = (next: Section) =>
    void navigate({ to: "/intake" as never, search: { section: next } as never, replace: true });
  const waitingIn = (name: Section) => {
    const found = intake.waiting.items.filter((item) => SECTION_OF[item.about] === name).length;
    return found ? `${found} waiting` : undefined;
  };
  const waiting = (id: string | null) => intake.waiting.items.find((item) => item.id === id);
  return (
    <>
      <CountTabs<Section>
        label="Sections"
        value={section}
        onChange={open}
        variant="segment"
        items={[
          { value: "today", label: "Today", count: waitingIn("today") },
          { value: "tickets", label: "Tickets and meetings", count: waitingIn("tickets") },
          { value: "research", label: "Questions and research" },
        ]}
      />
      {section === "today" ? (
        <div className={s.columns}>
          <div className={s.column}>
            <Arrivals arrivals={intake.arrivals} />
          </div>
          <div className={s.column}>
            {intake.files.items.map((file) => (
              <FileCard key={file.name} file={file} waiting={waiting(file.waiting_id)} />
            ))}
            <More list={intake.files} />
            {intake.estimates.items.map((estimate) => (
              <EstimateCard key={runLabel(estimate)} estimate={estimate} />
            ))}
            <More list={intake.estimates} />
          </div>
        </div>
      ) : null}
      {section === "tickets" ? (
        <div className={s.columns}>
          <div className={s.column}>
            {intake.tickets.total === 0 ? (
              <EmptyState compact title="No ticket has come in today" />
            ) : null}
            {intake.tickets.items.map((ticket) => (
              <TicketCard
                key={runLabel(ticket)}
                ticket={ticket}
                waiting={waiting(ticket.waiting_id)}
              />
            ))}
            <More list={intake.tickets} />
          </div>
          <div className={s.column}>
            {intake.meetings.total === 0 ? (
              <EmptyState compact title="No meeting has been recapped today" />
            ) : null}
            {intake.meetings.items.map((meeting) => (
              <MeetingCard
                key={meeting.started_at}
                meeting={meeting}
                waiting={waiting(meeting.waiting_id)}
              />
            ))}
            <More list={intake.meetings} />
          </div>
        </div>
      ) : null}
      {section === "research" ? (
        <div className={s.columns}>
          <div className={s.column}>
            {intake.questions.total === 0 ? (
              <EmptyState compact title="No question has been asked today" />
            ) : null}
            {intake.questions.items.map((question) => (
              <QuestionCard key={question.asked_at} question={question} />
            ))}
            <More list={intake.questions} />
          </div>
          <div className={s.column}>
            {intake.research.total === 0 ? (
              <EmptyState compact title="No research is recorded" />
            ) : null}
            {intake.research.items.map((research) => (
              <ResearchCard key={runLabel(research)} research={research} />
            ))}
            <More list={intake.research} />
          </div>
        </div>
      ) : null}
    </>
  );
}

export function Intake() {
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "intake"],
    queryFn: ({ signal }) => readFactory<IntakeData>("intake", signal),
    refetchInterval: pageEvery,
  });
  const intake = data?.data;
  const outcomes = intake ? outcomesText(intake.arrivals) : null;
  return (
    <Page
      title="Intake"
      width="full"
      sub={
        intake
          ? `${cameIn(intake.arrivals.total)}${outcomes ? `: ${outcomes}` : ""}.`
          : "What came in, and what became of it?"
      }
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <PageLoadError error={error} what="intake" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading what came in" /> : null}
      {intake ? (
        <>
          <WaitingOnYou waiting={intake.waiting} />
          <Sections intake={intake} />
        </>
      ) : null}
      {data ? (
        <p className={s.quiet}>
          Read {formatDateTime(data.readAt)}. This page only reads: what waits for you is decided on
          Needs you.
        </p>
      ) : null}
    </Page>
  );
}
