import { Anchor } from "@mantine/core";
import {
  IconAlertCircle,
  IconAlertTriangle,
  IconArrowUp,
  IconBulb,
  IconClock,
  IconInbox,
  IconKey,
  IconListDetails,
} from "@tabler/icons-react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { type ReactNode, useEffect, useRef } from "react";
import { Chip } from "@/components/controls";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime, formatRelative } from "@/lib/format";
import type { Decisions, Group, InboxItem } from "./api";
import {
  NewWorkNotice,
  OptionList,
  RunLink,
  runLabel,
  runNumbers,
  since,
  useDecisions,
  whoText,
  words,
} from "./common";
import s from "./needs.module.css";

type Run = Required<InboxItem>;

const titleOf = (item: InboxItem) =>
  item.title ?? (item.run_id === undefined ? item.question : runLabel(item as Run));

/** Names one item in the page's address. Two projects may wait for the same thing, so they are part of it. */
const keyOf = (item: InboxItem) =>
  [item.kind, item.workspace, item.project, item.run_id ?? item.title ?? item.question]
    .filter(Boolean)
    .join(":");

const placeOf = (item: InboxItem) => [item.project, item.workspace].filter(Boolean).join(" · ");

const KINDS: Record<string, { name: string; icon: typeof IconInbox; tone?: "bad" | "warn" }> = {
  run_decision: { name: "Runs", icon: IconListDetails },
  limit_hold: { name: "Runs", icon: IconClock },
  release_approval: { name: "Release", icon: IconArrowUp, tone: "warn" },
  access_ending: { name: "Access", icon: IconKey, tone: "warn" },
  recovery_approval: { name: "Recovery", icon: IconAlertTriangle, tone: "bad" },
  suggestion: { name: "Suggestion", icon: IconBulb },
};

const kindOf = (item: InboxItem) =>
  KINDS[item.kind] ?? { name: words(item.kind), icon: IconInbox, tone: undefined };

function KindIcon({ item }: { item: InboxItem }) {
  const { icon: Icon, tone } = kindOf(item);
  return (
    <span className={s.icon} data-tone={item.risk === "high" ? "bad" : tone} aria-hidden>
      <Icon size={16} stroke={1.5} />
    </span>
  );
}

const URGENCY = { high: "bad", medium: "warn", low: "neutral" } as const;

/** A held run, and how soon a run needs a person. It says nothing about how much is at stake. */
function Marks({ item }: { item: InboxItem }) {
  if (item.run_id === undefined) return null;
  return (
    <span className={s.pills}>
      {item.kind === "limit_hold" ? <StatusPill status="Held" tone="warn" /> : null}
      <StatusPill
        status={`Urgency ${item.risk ?? "not known"}`}
        tone={item.risk ? URGENCY[item.risk] : "neutral"}
      />
    </span>
  );
}

/** What the address holds: the opened item and the two filters. */
interface Chosen {
  item?: string;
  space?: string;
  kind?: string;
}

function useChosen(): Chosen {
  const search = useSearch({ strict: false }) as Record<string, unknown>;
  // The router reads a name made of digits as a number.
  const text = (value: unknown) => (value === undefined ? undefined : String(value));
  return { item: text(search.item), space: text(search.space), kind: text(search.kind) };
}

/** A link that opens one item and keeps the filters. */
function Opens({
  item,
  search,
  selected,
  className,
  children,
}: {
  item: InboxItem;
  search: Chosen;
  selected: boolean;
  className: string;
  children: ReactNode;
}) {
  return (
    <Link
      to={"/" as never}
      search={{ ...search, item: keyOf(item) } as never}
      className={className}
      aria-current={selected ? "true" : undefined}
    >
      {children}
    </Link>
  );
}

function Row({ item, search, selected }: { item: InboxItem; search: Chosen; selected: boolean }) {
  const recommended = item.options.find((option) => option.recommended);
  const from = item.run_id === undefined ? item.source.label : runLabel(item as Run);
  return (
    <li>
      <Opens item={item} search={search} selected={selected} className={s.row}>
        <KindIcon item={item} />
        <span className={s.body}>
          <span className={s.top}>
            <span>{titleOf(item)}</span>
            {item.deadline ? (
              <span className={`${s.when} ${s.warn}`}>Due {formatRelative(item.deadline)}</span>
            ) : item.waiting_since ? (
              <span className={s.when}>{formatRelative(item.waiting_since)}</span>
            ) : null}
          </span>
          <span className={s.meta}>
            {[from === titleOf(item) ? null : from, item.blocks].filter(Boolean).join(" · ")}
          </span>
          {recommended ? <span className={s.good}>Recommended: {recommended.label}</span> : null}
          <Marks item={item} />
        </span>
      </Opens>
    </li>
  );
}

/** A suggestion blocks nothing, so its row is quieter and has no icon or urgency. */
function Suggestion({
  item,
  search,
  selected,
}: {
  item: InboxItem;
  search: Chosen;
  selected: boolean;
}) {
  const recommended = item.options.find((option) => option.recommended);
  return (
    <li>
      <Opens item={item} search={search} selected={selected} className={s.suggestion}>
        <span className={s.top}>
          <span>{titleOf(item)}</span>
          <span className={s.when}>{item.source.label}</span>
        </span>
        {recommended ? <span className={s.good}>Recommended: {recommended.label}</span> : null}
        <span className={s.meta}>{item.question}</span>
        {item.deadline ? (
          <span className={s.warn}>Deadline {formatDateTime(item.deadline)}</span>
        ) : null}
      </Opens>
    </li>
  );
}

/** The one item that is open: what happened, what is asked, then the ways to decide it. */
function Opened({ item }: { item: InboxItem }) {
  const title = titleOf(item);
  const happened = [item.decision?.sentence, item.decision?.binds].filter(Boolean);
  const facts = [
    item.waiting_since === undefined ? null : `Waiting since: ${since(item.waiting_since)}`,
    whoText(item.who),
  ].filter(Boolean);
  return (
    <Card aria-label={title}>
      <div className={s.stack}>
        <div className={s.header}>
          <div className={s.heading}>
            <KindIcon item={item} />
            <div>
              <p className={s.over}>
                {[item.source.label, placeOf(item)].filter(Boolean).join(" · ")}
              </p>
              <h2>{title}</h2>
              {item.run_id === undefined ? null : (
                <p className={s.over}>
                  <RunLink id={item.run_id}>{runNumbers(item as Run)}</RunLink>
                </p>
              )}
            </div>
          </div>
          <Marks item={item} />
        </div>
        {happened.length ? (
          <div>
            <h3 className={s.label}>What happened</h3>
            <ul className={s.facts}>
              {happened.map((fact) => (
                <li key={fact}>
                  <IconAlertCircle size={16} stroke={1.5} aria-hidden />
                  <span>{fact}</span>
                </li>
              ))}
            </ul>
          </div>
        ) : null}
        <div className={s.panel}>
          <p className={s.question}>{item.question}</p>
          <OptionList
            options={item.options}
            note={item.options_note}
            about={item.run_id === undefined ? title : `run ${item.run_id}`}
            cards={s.cards}
          />
        </div>
        <div>
          {item.deadline ? (
            <p className={`${s.text} ${s.warn}`}>
              Deadline {formatDateTime(item.deadline)} ({formatRelative(item.deadline)})
            </p>
          ) : null}
          {item.blocks ? <p className={s.text}>Blocks: {item.blocks}</p> : null}
          {facts.length ? <p className={s.quiet}>{facts.join(" · ")}</p> : null}
        </div>
      </div>
    </Card>
  );
}

function More({ group }: { group: Group }) {
  const rest = group.total - group.items.length;
  return rest > 0 ? <p className={s.note}>and {rest} more</p> : null;
}

/** The chips of one filter, each with how many of the listed items it keeps. */
function Filter({
  name,
  all,
  values,
  chosen,
  onChoose,
}: {
  name: string;
  /** The chip that lifts the filter; without it, pressing the chosen chip again does. */
  all?: { label: string; count: number };
  values: string[];
  chosen: string | undefined;
  onChoose: (value: string | undefined) => void;
}) {
  const counts = new Map<string, number>();
  for (const value of values) counts.set(value, (counts.get(value) ?? 0) + 1);
  if (counts.size === 0) return null;
  return (
    <fieldset className={s.group}>
      <legend>{name}</legend>
      {all ? (
        <Chip active={chosen === undefined} count={all.count} onClick={() => onChoose(undefined)}>
          {all.label}
        </Chip>
      ) : null}
      {[...counts].map(([value, count]) => (
        <Chip
          key={value}
          active={chosen === value}
          count={count}
          onClick={() => onChoose(chosen === value ? undefined : value)}
        >
          {value}
        </Chip>
      ))}
    </fieldset>
  );
}

/** The list of what waits, the one item that is open, and beside them what can wait. */
function Inbox({ groups, notices }: { groups: Decisions["groups"]; notices: ReactNode }) {
  const { item, space, kind } = useChosen();
  const navigate = useNavigate();
  const inSpace = (one: InboxItem) => space === undefined || one.workspace === space;
  const blocking = groups.blocking.items.filter(
    (one) => inSpace(one) && (kind === undefined || kindOf(one).name === kind),
  );
  const suggestions = groups.suggestions.items.filter(inSpace);
  // A link names its item; without one the first of the list is open.
  const named = [...groups.blocking.items, ...groups.suggestions.items].find(
    (one) => keyOf(one) === item,
  );
  const opened = named ?? blocking[0];
  const search: Chosen = { space, kind };
  const filter = (next: Chosen) =>
    void navigate({ to: "/" as never, search: { ...search, ...next } as never });

  // On a narrow screen the list gives way to the opened item, so the keyboard's place moves with it.
  const list = useRef<HTMLDivElement>(null);
  const detail = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (item && list.current && getComputedStyle(list.current).display === "none") {
      detail.current?.focus();
    }
  }, [item]);

  return (
    <div className={s.frame} data-chosen={item ? true : undefined}>
      {groups.blocking.items.length ? (
        <div className={s.filters}>
          <Filter
            name="Space"
            all={{ label: "All spaces", count: groups.blocking.total }}
            values={groups.blocking.items.flatMap((one) => one.workspace ?? [])}
            chosen={space}
            onChoose={(value) => filter({ space: value })}
          />
          <Filter
            name="Kind"
            values={groups.blocking.items.map((one) => kindOf(one).name)}
            chosen={kind}
            onChoose={(value) => filter({ kind: value })}
          />
        </div>
      ) : null}
      <div className={s.layout}>
        <div className={s.list} ref={list}>
          <Card flush aria-label="Waiting on you">
            <h2 className={s.head}>Blocks work or has a deadline ({groups.blocking.total})</h2>
            {groups.blocking.total === 0 ? (
              <EmptyState compact title="Nothing is listed as blocking work or due" />
            ) : blocking.length === 0 ? (
              <p className={s.note}>Nothing listed matches these filters.</p>
            ) : null}
            <ul className={s.rows}>
              {blocking.map((one) => (
                <Row key={keyOf(one)} item={one} search={search} selected={one === opened} />
              ))}
            </ul>
            <More group={groups.blocking} />
            {blocking.length ? (
              <p className={s.note}>
                Urgency says how soon, not how much is at stake. A row only opens: nothing is
                approved from the list.
              </p>
            ) : null}
          </Card>
        </div>
        <div className={s.detail} ref={detail} tabIndex={-1}>
          <Anchor component={Link} to={"/" as never} search={search as never} className={s.back}>
            Back to the list
          </Anchor>
          {item && !named ? <Callout title="That item is no longer listed" role="status" /> : null}
          {opened ? <Opened key={keyOf(opened)} item={opened} /> : null}
        </div>
        <div className={s.side}>
          {notices}
          <div className={s.quieter}>
            <Card aria-label="Suggestions">
              <div className={s.stack}>
                <div>
                  <h2 className={s.title}>Suggestions ({groups.suggestions.total})</h2>
                  <p className={s.over}>
                    {groups.suggestions.total === 0
                      ? "No suggestions listed."
                      : "Nothing waits on these."}
                  </p>
                </div>
                <ul className={s.suggestions}>
                  {suggestions.map((one) => (
                    <Suggestion
                      key={keyOf(one)}
                      item={one}
                      search={search}
                      selected={one === opened}
                    />
                  ))}
                </ul>
                <More group={groups.suggestions} />
              </div>
            </Card>
          </div>
        </div>
      </div>
    </div>
  );
}

function summary(blocking: number, suggestions: number): string {
  const first =
    blocking === 1
      ? "1 thing blocks work or has a deadline"
      : `${blocking} things block work or have a deadline`;
  return `${first}; ${suggestions} ${suggestions === 1 ? "suggestion" : "suggestions"}.`;
}

export function NeedsYou() {
  const { data, error, refetch } = useDecisions();
  const groups = data?.data.groups;
  const other = data?.data.other_work;
  return (
    <Page
      title="Needs you"
      width="full"
      sub={groups ? summary(groups.blocking.total, groups.suggestions.total) : undefined}
      actions={data ? <p className={s.over}>Read {formatDateTime(data.readAt)}</p> : undefined}
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <LoadError error={error} what="decisions" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the decisions" /> : null}
      {data && groups ? (
        <Inbox
          groups={groups}
          notices={
            <>
              <NewWorkNotice newWork={data.data.new_work} />
              {other ? <p className={s.text}>{other.sentence}</p> : null}
            </>
          }
        />
      ) : null}
    </Page>
  );
}
