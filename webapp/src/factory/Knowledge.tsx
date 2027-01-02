import { Anchor, TextInput } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { useState } from "react";
import { CountTabs } from "@/components/desk/CountTabs";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime } from "@/lib/format";
import { type Option, readFactory } from "./api";
import {
  NOT_KNOWN,
  PageLoadError,
  pageEvery,
  RunLink,
  runNumbers,
  timeText,
  words,
} from "./common";
import s from "./knowledge.module.css";
import type {
  Gaps,
  Handover,
  Knowledge as KnowledgeData,
  List,
  Lookup,
  Memory,
  Report,
  Source,
  Start,
  Waiting,
} from "./knowledge.types";

const SECTIONS = ["sources", "memories", "claims", "start"] as const;
type Section = (typeof SECTIONS)[number];

const NOT_RECORDED = "The Factory does not record this yet.";

const NOT_YET = "not yet";

const NOTHING: List<Waiting> = { items: [], total: 0 };

/** In place of a whole section the program records nothing for. */
const Missing = ({ title }: { title: string }) => (
  <Card title={title} aria-label={title}>
    <p className={s.quiet}>{NOT_RECORDED}</p>
  </Card>
);

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
}

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

function ToNeedsYou() {
  return (
    <Anchor component={Link} to={"/" as never} className={s.button} underline="never">
      Decide on Needs you
    </Anchor>
  );
}

/** The one recommended way, with its reason. The other ways are named, never offered as buttons. */
function Recommended({ options }: { options: Option[] }) {
  const best = options.find((option) => option.recommended);
  const others = options.filter((option) => option !== best).map((option) => option.label);
  if (!best) return <p className={s.small}>Ways to decide: {others.join(", ") || NOT_KNOWN}.</p>;
  return (
    <div>
      <p className={s.choice}>
        <StatusPill status="Recommended" tone="good" /> {best.label}
      </p>
      {best.reason ? <p className={s.small}>Why: {best.reason}</p> : null}
      {others.length ? <p className={s.small}>Also possible: {others.join(", ")}.</p> : null}
    </div>
  );
}

function waitingState(item: Waiting): string {
  if (item.kind === "suggestion") return "Suggestion";
  const since = item.since ? `Waiting since ${timeText(item.since)}` : "Waiting on you";
  return `${since} · urgency ${item.urgency ?? NOT_KNOWN}`;
}

function WaitingStrip({ waiting }: { waiting: List<Waiting> }) {
  return (
    <Card title="Waiting on you" aria-label="Waiting on you">
      {waiting.total === 0 ? (
        <p className={s.quiet}>Nothing from here waits on you.</p>
      ) : (
        <ul className={s.waiting}>
          {waiting.items.map((item) => (
            <li key={item.code} className={s.tile}>
              <h3 className={s.dot} data-tone={item.kind === "blocking" ? "bad" : "warn"}>
                {item.title}
              </h3>
              <p className={s.small}>{item.detail}</p>
              <Recommended options={item.options} />
              <div className={s.foot}>
                <ToNeedsYou />
                <p className={s.warn}>{waitingState(item)}</p>
              </div>
            </li>
          ))}
        </ul>
      )}
      <More list={waiting} />
    </Card>
  );
}

/** The question a card raises, said where its evidence is. */
function Asked({ waiting, about }: { waiting: List<Waiting>; about: Waiting["about"] }) {
  return waiting.items
    .filter((item) => item.about === about)
    .map((item) => (
      <div key={item.code} className={s.panel}>
        <p>{item.question}</p>
        <p className={s.warn}>{waitingState(item)}</p>
        <ToNeedsYou />
      </div>
    ));
}

/** `named` says each entry's project, for a list that spans more than one. */
function SourceItem({ source, named }: { source: Source; named: boolean }) {
  const read = source.read_at ? `Read ${formatDateTime(source.read_at)}` : `Last read ${NOT_KNOWN}`;
  const freshness =
    source.stale === null
      ? null
      : source.stale
        ? `out of date, changed ${source.changes_since_read === null ? "since" : plural(source.changes_since_read, "time")}`
        : "up to date";
  return (
    <li className={s.line}>
      <div className={s.grow}>
        <p className={s.name}>{source.name}</p>
        <p className={s.small}>
          {[named ? source.project : null, source.holds ?? `Contents ${NOT_KNOWN}`]
            .filter(Boolean)
            .join(" · ")}
        </p>
        <p className={source.stale ? s.warn : s.small}>
          {[read, freshness].filter(Boolean).join(" · ")}
        </p>
      </div>
      {source.on === null ? null : (
        <StatusPill status={source.on ? "On" : "Off"} tone={source.on ? "info" : "neutral"} />
      )}
    </li>
  );
}

function Sources({
  sources,
  waiting,
  named,
}: {
  sources: List<Source>;
  waiting: List<Waiting>;
  named: boolean;
}) {
  const current = sources.items.filter((source) => source.stale === false).length;
  const known = sources.items.some((source) => source.stale !== null);
  const count = plural(sources.total, "source");
  return (
    <Card
      title="What agents read"
      description={[
        known ? `${current} of ${count} known to be up to date` : count,
        named ? null : "this project only",
      ]
        .filter(Boolean)
        .join(" · ")}
      aria-label="What agents read"
    >
      {sources.total === 0 ? <EmptyState compact title="No sources are recorded yet" /> : null}
      <ul className={s.rows}>
        {sources.items.map((source) => (
          <SourceItem key={source.code} source={source} named={named} />
        ))}
      </ul>
      <More list={sources} />
      {sources.items.some((source) => source.on !== null) ? (
        <p className={s.note}>
          Switching a source off is decided on Needs you, which names who loses it. It can be
          switched on again.
        </p>
      ) : null}
      <Asked waiting={waiting} about="sources" />
    </Card>
  );
}

function Handovers({ notes, named }: { notes: List<Handover>; named: boolean }) {
  return (
    <Card title="Hand-over notes" aria-label="Hand-over notes">
      {notes.total === 0 ? <EmptyState compact title="No hand-over note is recorded yet" /> : null}
      <ul className={s.rows}>
        {notes.items.map((note, index) => (
          // Two notes of a run can read the same, so the place in the list tells them apart.
          // biome-ignore lint/suspicious/noArrayIndexKey: the list is only read
          <li key={index} className={s.line}>
            <div className={s.grow}>
              <p className={s.name}>
                <RunLink id={note.run_id}>{runNumbers(note)}</RunLink>
              </p>
              <p className={s.small}>
                {[
                  `${words(note.from)} to ${words(note.to)}`,
                  note.at ? formatDateTime(note.at) : null,
                  named ? note.project : null,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </p>
              <p>{note.summary}</p>
            </div>
          </li>
        ))}
      </ul>
      <More list={notes} />
    </Card>
  );
}

function LookupCard({ lookup }: { lookup: Lookup }) {
  const { passages, answer } = lookup;
  const used = passages.items.filter((passage) => passage.used).length;
  return (
    <Card
      title="What it looked up"
      description={`${lookup.title ?? `${lookup.tracker} #${lookup.issue}`} · ${timeText(lookup.at)}`}
      aria-label="What it looked up"
    >
      <p className={s.panel}>{lookup.question}</p>
      <p className={s.small}>
        <RunLink id={lookup.run_id}>Run {lookup.run_id}</RunLink> ·{" "}
        {plural(passages.total, "passage")} found · {used} used · closeness as judged by the search
      </p>
      <ul className={s.tiles}>
        {passages.items.map((passage) => (
          <li key={passage.source} className={s.tile} data-unused={!passage.used || undefined}>
            <div className={s.between}>
              <h3>{passage.source}</h3>
              <span className={passage.used ? s.good : s.small}>
                {passage.used ? "Used" : "Not used"}
              </span>
            </div>
            <blockquote className={s.quote}>"{passage.quote}"</blockquote>
            {passage.from_read_at ? (
              <p className={s.warn}>From the copy read {formatDateTime(passage.from_read_at)}</p>
            ) : null}
            <div className={s.between}>
              {passage.score === null ? (
                <span className={s.small}>Score {NOT_KNOWN}</span>
              ) : (
                <progress className={s.bar} max={100} value={passage.score} aria-hidden />
              )}
              <span className={s.small}>{passage.closeness.sentence}</span>
            </div>
          </li>
        ))}
      </ul>
      <More list={passages} />
      {answer ? (
        <div className={s.panel}>
          <p className={s.small}>Answer, written by a {answer.written_by}</p>
          <p>{answer.text}</p>
          <p className={s.small}>Rests on: {answer.rests_on.join(", ") || "nothing"}</p>
        </div>
      ) : (
        <p className={s.quiet}>No answer was written.</p>
      )}
    </Card>
  );
}

const MEMORY_TONES = {
  confirmed: "good",
  old: "neutral",
  in_doubt: "warn",
  suggestion: "warn",
} as const;

/** Who put it down. A person's own record needs no one's acceptance to not be a guess. */
function writer(memory: Memory): string {
  if (memory.accepted_by) return `confirmed by ${memory.accepted_by}`;
  if (memory.learned_by === "person") return `written by ${memory.agent ?? "a person"}`;
  return `guessed by ${memory.agent ?? NOT_KNOWN}`;
}

const guessed = (memory: Memory) => !memory.accepted_by && memory.learned_by === "agent";

function origin(memory: Memory, named: boolean): string {
  return [
    named ? memory.project : null,
    memory.run_id === null ? null : `Run ${memory.run_id}`,
    timeText(memory.learned_at),
    writer(memory),
    memory.times_used === null ? `use ${NOT_KNOWN}` : `used ${plural(memory.times_used, "time")}`,
  ]
    .filter(Boolean)
    .join(" · ");
}

function Memories({
  memories,
  picked,
  onPick,
  waiting,
  named,
}: {
  memories: KnowledgeData["memories"];
  picked: Memory | undefined;
  onPick: (code: string) => void;
  waiting: List<Waiting>;
  named: boolean;
}) {
  const [filter, setFilter] = useState("");
  const wanted = filter.trim().toLowerCase();
  const shown = memories.items.filter((memory) => memory.text.toLowerCase().includes(wanted));
  const fresh =
    memories.new_this_week === null ? NOT_KNOWN : `${memories.new_this_week} new this week`;
  return (
    <Card
      title="What agents remember"
      description={`${plural(memories.total, "memory", "memories")} · ${fresh}`}
      aria-label="What agents remember"
    >
      <p className={s.small}>
        A memory is a sentence agents are given again later. It stops nothing: only a check does.
      </p>
      {memories.total === 0 ? <EmptyState compact title="No memories are kept yet" /> : null}
      {memories.items.length ? (
        <TextInput
          className={s.filter}
          size="md"
          aria-label="Filter the memories listed here"
          placeholder={`Filter the ${memories.items.length} listed here`}
          value={filter}
          onChange={(event) => setFilter(event.currentTarget.value)}
        />
      ) : null}
      {wanted && shown.length === 0 ? <p className={s.quiet}>No listed memory matches.</p> : null}
      <ul className={s.rows} aria-label="Memories">
        {shown.map((memory) => (
          <li key={memory.code} className={s.line}>
            <div className={s.grow}>
              <p>{memory.text}</p>
              <p className={s.small}>{origin(memory, named)}</p>
              {memory.note ? <p className={s.warn}>{memory.note}</p> : null}
              {guessed(memory) ? (
                <p className={s.warn}>
                  No person has accepted it: agents see it marked as a guess.
                </p>
              ) : null}
            </div>
            <div className={s.side}>
              <StatusPill status={memory.status.sentence} tone={MEMORY_TONES[memory.status.code]} />
              <button
                type="button"
                className={s.button}
                aria-pressed={memory === picked}
                aria-label={`Where it came from: ${memory.text}`}
                onClick={() => onPick(memory.code)}
              >
                Where from
              </button>
            </div>
          </li>
        ))}
      </ul>
      <More list={memories} />
      <Asked waiting={waiting} about="memories" />
    </Card>
  );
}

function MemoryMap({ memory }: { memory: Memory }) {
  const usedBy = memory.used_by;
  return (
    <Card
      title="Where a memory came from"
      description={`Picked: "${memory.text}"`}
      aria-label="Where a memory came from"
    >
      <ul className={s.nodes} aria-label="Came from">
        {memory.came_from.map((from) => (
          <li key={from.label} className={s.node}>
            <span className={s.small}>{from.relation}</span>
            <strong>{from.label}</strong>
            <span className={s.small}>{from.detail}</span>
          </li>
        ))}
      </ul>
      <p className={s.centre}>
        <strong>{memory.text}</strong>
        <span className={s.small}>Memory · {guessed(memory) ? "a guess" : writer(memory)}</span>
      </p>
      <ul className={s.nodes} aria-label="Used by">
        {(usedBy ?? []).map((user) => (
          <li key={user.who} className={s.node}>
            <span className={s.small}>used by</span>
            <strong>{user.who}</strong>
            <span className={s.small}>{plural(user.times, "time")}</span>
          </li>
        ))}
        {memory.check ? (
          <li className={s.node}>
            <span className={s.small}>to become</span>
            <strong>Check</strong>
            <span className={s.small}>{memory.check.sentence}</span>
          </li>
        ) : null}
      </ul>
      {usedBy === null ? <p className={s.quiet}>Who uses it is {NOT_KNOWN}.</p> : null}
      {memory.options.length ? (
        <div className={s.panel}>
          <p className={s.name}>Keep it or forget it?</p>
          <p className={s.small}>A forgotten memory is kept for 30 days and can be restored.</p>
          <Recommended options={memory.options} />
          <ToNeedsYou />
        </div>
      ) : null}
    </Card>
  );
}

const VERDICTS = {
  supported: { label: "Supported", tone: "good" },
  contradicted: { label: "Contradicted", tone: "bad" },
  no_source: { label: "No source", tone: "warn" },
} as const;

function Claims({ report, waiting }: { report: Report; waiting: List<Waiting> }) {
  const { claims } = report;
  const verdicts = Object.keys(VERDICTS) as (keyof typeof VERDICTS)[];
  const count = (verdict: string) => claims.items.filter((c) => c.verdict === verdict).length;
  const checked =
    report.checked_by === null
      ? `who checked is ${NOT_KNOWN}`
      : report.checked_by_person
        ? `checked by ${report.checked_by_person}`
        : `checked by a ${report.checked_by}, by no person yet`;
  return (
    <Card
      title="Claims checked against sources"
      description={`${report.title} · written by ${report.written_by ?? NOT_KNOWN} · ${timeText(report.written_at)}`}
      actions={
        count("contradicted") ? (
          <StatusPill status={`${count("contradicted")} wrong`} tone="bad" />
        ) : null
      }
      aria-label="Claims checked against sources"
    >
      <div className={s.segments} aria-hidden>
        {verdicts.flatMap((verdict) =>
          claims.items
            .filter((c) => c.verdict === verdict)
            .map((c) => <span key={c.text} data-verdict={verdict} />),
        )}
      </div>
      <p className={s.small}>
        {plural(claims.total, "claim")} · {count("supported")} supported · {count("contradicted")}{" "}
        contradicted · {count("no_source")} with no source · {checked}
      </p>
      <ul className={s.rows} aria-label="Claims">
        {claims.items.map((claim) => (
          <li key={claim.text} className={s.line}>
            <div className={s.grow}>
              <p>"{claim.text}"</p>
              <p className={s.small}>{claim.source}</p>
            </div>
            <StatusPill
              status={VERDICTS[claim.verdict].label}
              tone={VERDICTS[claim.verdict].tone}
            />
          </li>
        ))}
      </ul>
      <More list={claims} />
      {report.blocks ? <p className={s.bad}>{report.blocks}</p> : null}
      <Asked waiting={waiting} about="report" />
    </Card>
  );
}

function GapsCard({ gaps, waiting }: { gaps: Gaps; waiting: List<Waiting> }) {
  return (
    <Card
      title="Questions with no answer"
      description={
        gaps.since
          ? `Since ${formatDateTime(gaps.since)} · agents looked and found nothing good enough`
          : "Agents looked and found nothing good enough"
      }
      aria-label="Questions with no answer"
    >
      {gaps.questions.total === 0 ? (
        <EmptyState compact title="Every question found an answer" />
      ) : (
        <>
          <p>
            <span className={s.big}>{gaps.questions.total}</span> of{" "}
            {gaps.lookups === null ? `lookups (total ${NOT_KNOWN})` : `${gaps.lookups} lookups`}
          </p>
          <ul className={s.tiles}>
            {gaps.questions.items.map((gap) => (
              <li key={gap.question} className={s.tile}>
                <p>{gap.question}</p>
                <p className={s.small}>
                  Asked {plural(gap.times, "time")} · {gap.asked_by.join(", ") || NOT_KNOWN}
                </p>
              </li>
            ))}
          </ul>
          <More list={gaps.questions} />
        </>
      )}
      <Asked waiting={waiting} about="gaps" />
    </Card>
  );
}

const initials = (name: string) =>
  name
    .split(" ")
    .map((part) => part.charAt(0))
    .join("")
    .slice(0, 2);

function OpenPlace({ to, name }: { to: Start["reading"]["items"][number]["opens"]; name: string }) {
  if (!to) return null;
  return (
    <Anchor
      component={Link}
      to={(to === "team" ? "/team" : "/knowledge") as never}
      search={(to === "team" ? {} : { section: to }) as never}
      className={s.button}
      underline="never"
      aria-label={`Open ${name}`}
    >
      Open
    </Anchor>
  );
}

function StartHere({ start }: { start: Start }) {
  return (
    <>
      <div className={s.three}>
        <Card title="Read these first" description="In this order" aria-label="Read these first">
          <ol className={s.rows}>
            {start.reading.items.map((step, index) => (
              <li key={step.code} className={s.line}>
                <span className={s.mark} aria-hidden>
                  {index + 1}
                </span>
                <div className={s.grow}>
                  <p className={s.name}>{step.name}</p>
                  <p className={s.small}>{step.holds ?? `Contents ${NOT_KNOWN}`}</p>
                  {step.warning ? <p className={s.warn}>{step.warning}</p> : null}
                </div>
                <OpenPlace to={step.opens} name={step.name} />
              </li>
            ))}
          </ol>
          <More list={start.reading} />
        </Card>
        <Card title="What you may do" description="On your first day" aria-label="What you may do">
          <ul className={s.rows}>
            {start.may.items.map((may) => (
              <li key={may.what} className={s.line}>
                <div className={s.grow}>
                  <p>{may.what}</p>
                  {may.who ? <p className={s.small}>{may.who}</p> : null}
                </div>
                <StatusPill
                  status={may.allowed ? "Yes" : "No"}
                  tone={may.allowed ? "good" : "neutral"}
                />
              </li>
            ))}
          </ul>
          <More list={start.may} />
          <p className={s.note}>A proposed start for a new person. The owner decides it.</p>
        </Card>
        <Card title="Who to ask" aria-label="Who to ask">
          <ul className={s.rows}>
            {start.people.items.map((person) => (
              <li key={person.name ?? "owner"} className={s.line}>
                <span className={s.mark} aria-hidden>
                  {initials(person.name ?? "The owner").toUpperCase()}
                </span>
                <div className={s.grow}>
                  <p className={s.name}>{person.name ?? "The owner"}</p>
                  <p className={s.small}>{person.about}</p>
                  {person.waiting === null ? (
                    <p className={s.small}>What waits on them is {NOT_KNOWN}.</p>
                  ) : (
                    person.waiting.map((sentence) => (
                      <p key={sentence} className={s.warn}>
                        {sentence}
                      </p>
                    ))
                  )}
                </div>
              </li>
            ))}
          </ul>
          <More list={start.people} />
        </Card>
      </div>
      <Card
        title="Going on today"
        description="Know these before you touch anything"
        aria-label="Going on today"
      >
        <ul className={s.waiting}>
          {start.today.items.map((fact) => (
            <li key={fact.sentence} className={s.tile}>
              <p className={s.dot} data-tone={fact.tone}>
                {fact.sentence}
              </p>
              {fact.detail ? <p className={s.small}>{fact.detail}</p> : null}
            </li>
          ))}
        </ul>
        <More list={start.today} />
      </Card>
    </>
  );
}

function tabs(data: KnowledgeData) {
  const old = data.sources.items.filter((source) => source.stale).length;
  const doubt = data.memories.items.filter((memory) => memory.status.code === "in_doubt").length;
  const wrong = data.report?.claims.items.filter((c) => c.verdict === "contradicted").length ?? 0;
  return [
    {
      value: "sources" as const,
      label: "Sources and lookups",
      count: old ? `${old} old` : undefined,
    },
    {
      value: "memories" as const,
      label: "Memories",
      count: doubt ? `${doubt} in doubt` : undefined,
    },
    {
      value: "claims" as const,
      label: "Claims and gaps",
      count: wrong ? `${wrong} wrong` : data.report || data.gaps ? undefined : NOT_YET,
    },
    { value: "start" as const, label: "Start here", count: data.start ? undefined : NOT_YET },
  ];
}

function subtitle(data: KnowledgeData, section: Section): string {
  const project = data.scope?.project;
  if (section === "start") {
    return `New ${project ? `to ${project}` : "here"}? What to read, what you may do, and who to ask.`;
  }
  const where = project ? `Project ${project} only` : "Across the recorded work";
  return `${where}. Agents read ${plural(data.sources.total, "source")} and keep ${plural(data.memories.total, "memory", "memories")}.`;
}

export function Knowledge() {
  // The section and the picked memory are part of the address, so a link can go straight there.
  const search = useSearch({ strict: false }) as { section?: string; memory?: string };
  const section: Section = SECTIONS.find((name) => name === search.section) ?? "sources";
  const navigate = useNavigate();
  const open = (next: { section: Section; memory?: string }) =>
    void navigate({
      to: "/knowledge" as never,
      search: { memory: search.memory, ...next } as never,
      replace: true,
    });
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "knowledge"],
    queryFn: ({ signal }) => readFactory<KnowledgeData>("knowledge", signal),
    refetchInterval: pageEvery,
  });
  const knowledge = data?.data;
  const waiting = knowledge?.waiting ?? NOTHING;
  const named = knowledge?.scope === null;
  const picked =
    knowledge?.memories.items.find((memory) => memory.code === search.memory) ??
    knowledge?.memories.items[0];
  return (
    <Page
      title="Knowledge"
      width="full"
      sub={
        knowledge
          ? subtitle(knowledge, section)
          : "What do agents read and remember, and can it be trusted?"
      }
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <PageLoadError error={error} what="knowledge" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the knowledge" /> : null}
      {knowledge ? (
        <>
          {section === "start" || !knowledge.waiting ? null : (
            <WaitingStrip waiting={knowledge.waiting} />
          )}
          <CountTabs<Section>
            label="Sections"
            value={section}
            onChange={(next) => open({ section: next })}
            variant="segment"
            items={tabs(knowledge)}
          />
          {section === "sources" ? (
            <div className={s.columns}>
              <Sources sources={knowledge.sources} waiting={waiting} named={named} />
              {knowledge.lookup ? <LookupCard lookup={knowledge.lookup} /> : null}
              <Handovers notes={knowledge.handovers} named={named} />
            </div>
          ) : null}
          {section === "memories" ? (
            <div className={s.columns}>
              <Memories
                memories={knowledge.memories}
                picked={picked}
                onPick={(memory) => open({ section, memory })}
                waiting={waiting}
                named={named}
              />
              {picked ? <MemoryMap memory={picked} /> : null}
            </div>
          ) : null}
          {section === "claims" && (knowledge.report || knowledge.gaps) ? (
            <div className={s.columns}>
              {knowledge.report ? <Claims report={knowledge.report} waiting={waiting} /> : null}
              {knowledge.gaps ? <GapsCard gaps={knowledge.gaps} waiting={waiting} /> : null}
            </div>
          ) : null}
          {section === "claims" && !knowledge.report && !knowledge.gaps ? (
            <Missing title="Claims and gaps" />
          ) : null}
          {section === "start" ? (
            knowledge.start ? (
              <StartHere start={knowledge.start} />
            ) : (
              <Missing title="Start here" />
            )
          ) : null}
        </>
      ) : null}
      {data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}.</p> : null}
    </Page>
  );
}
