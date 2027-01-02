import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime, formatRelative } from "@/lib/format";
import type { Group, InboxItem } from "./api";
import {
  Attention,
  NewWorkNotice,
  OptionList,
  RunLink,
  runLabel,
  runNumbers,
  since,
  useDecisions,
  whoText,
} from "./common";
import s from "./factory.module.css";

const titleOf = (item: InboxItem) =>
  item.title ?? (item.run_id === undefined ? item.question : runLabel(item as Required<InboxItem>));

const keyOf = (item: InboxItem) => `${item.kind}:${item.run_id ?? item.title ?? item.question}`;

const placeOf = (item: InboxItem) => [item.project, item.workspace].filter(Boolean).join(" · ");

function Deadline({ deadline }: { deadline: string }) {
  return (
    <p className={s.deadline}>
      Deadline {formatDateTime(deadline)} ({formatRelative(deadline)})
    </p>
  );
}

/** One thing that waits: the work first, then what is asked, then the ways to decide it. */
function Blocking({ item }: { item: InboxItem }) {
  const isRun = item.run_id !== undefined;
  const who = whoText(item.who);
  const about = isRun ? `run ${item.run_id}` : titleOf(item);
  return (
    <Card
      title={titleOf(item)}
      aria-label={titleOf(item)}
      description={[item.source.label, placeOf(item)].filter(Boolean).join(" · ")}
      actions={
        <>
          {item.kind === "limit_hold" ? <StatusPill status="Held" tone="warn" /> : null}
          {isRun ? <Attention risk={item.risk} /> : null}
        </>
      }
    >
      <p className={s.question}>{item.question}</p>
      {item.decision ? <p className={s.text}>{item.decision.sentence}</p> : null}
      {item.decision?.binds ? <p className={s.text}>{item.decision.binds}</p> : null}
      {item.deadline ? <Deadline deadline={item.deadline} /> : null}
      {item.blocks ? <p className={s.text}>Blocks: {item.blocks}</p> : null}
      <p className={s.quiet}>
        {item.run_id === undefined ? null : (
          <>
            <RunLink id={item.run_id}>{runNumbers(item as Required<InboxItem>)}</RunLink>
            {` · Waiting since: ${since(item.waiting_since ?? null)}`}
          </>
        )}
        {who ? `${item.run_id === undefined ? "" : " · "}${who}` : null}
      </p>
      <OptionList options={item.options} note={item.options_note} about={about} />
    </Card>
  );
}

/** A suggestion blocks nothing, so it takes a quiet row rather than a card of its own. */
function Suggestion({ item }: { item: InboxItem }) {
  return (
    <li>
      <p className={s.text}>
        {titleOf(item)} · {item.question}
      </p>
      <p className={s.quiet}>{[item.source.label, placeOf(item)].filter(Boolean).join(" · ")}</p>
      {item.deadline ? <Deadline deadline={item.deadline} /> : null}
      <details>
        <summary className={s.quiet}>Options</summary>
        <OptionList options={item.options} note={item.options_note} about={titleOf(item)} />
      </details>
    </li>
  );
}

function More({ group }: { group: Group }) {
  const rest = group.total - group.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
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
  return (
    <Page
      title="Needs you"
      sub={groups ? summary(groups.blocking.total, groups.suggestions.total) : undefined}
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
      <NewWorkNotice newWork={data?.data.new_work} />
      {groups ? (
        <>
          <h2 className={s.heading}>Blocks work or has a deadline ({groups.blocking.total})</h2>
          {groups.blocking.total === 0 ? (
            <EmptyState compact title="Nothing is listed as blocking work or due" />
          ) : null}
          {groups.blocking.items.map((item) => (
            <Blocking key={keyOf(item)} item={item} />
          ))}
          <More group={groups.blocking} />
          <h2 className={s.heading}>Suggestions ({groups.suggestions.total})</h2>
          {groups.suggestions.total === 0 ? (
            <p className={s.quiet}>No suggestions listed.</p>
          ) : (
            <Card aria-label="Suggestions">
              <ul className={s.rows}>
                {groups.suggestions.items.map((item) => (
                  <Suggestion key={keyOf(item)} item={item} />
                ))}
              </ul>
              <More group={groups.suggestions} />
            </Card>
          )}
        </>
      ) : null}
      {data?.data.other_work ? <p className={s.text}>{data.data.other_work.sentence}</p> : null}
      {data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}</p> : null}
    </Page>
  );
}
