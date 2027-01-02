import { Anchor, SegmentedControl } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type ReactNode, useState } from "react";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime } from "@/lib/format";
import { readFactory } from "./api";
import {
  costNote,
  dollars,
  EVERY,
  MayDoAloneLink,
  NOT_KNOWN,
  RunLink,
  runLabel,
  runNumbers,
  useDecisions,
} from "./common";
import s from "./cost.module.css";
import { closeness, counts, limitName, stillBinds } from "./limitWords";
import type { Limit, List, Period, Spend, Sum } from "./spend.types";

const calls = (sum: Sum) => sum.cost.calls_with_cost + sum.cost.calls_without_cost;
const count = (value: number) => value.toLocaleString("en-US");
const plural = (value: number, one: string) => `${count(value)} ${one}${value === 1 ? "" : "s"}`;

/** "6 calls by codex have no cost", one part for each provider that left one out. */
function unpriced(period: Period): string | null {
  const byProvider = new Map<string, number>();
  for (const row of period.by_model.items) {
    if (row.cost.calls_without_cost === 0) continue;
    const name = row.provider ?? "a provider that was not recorded";
    byProvider.set(name, (byProvider.get(name) ?? 0) + row.cost.calls_without_cost);
  }
  const listed = [...byProvider.values()].reduce((sum, calls) => sum + calls, 0);
  const rest = period.total.cost.calls_without_cost - listed;
  const parts = [...byProvider].map(([name, calls]) => `${plural(calls, "call")} by ${name}`);
  if (rest > 0) parts.push(`${plural(rest, "call")} by other models`);
  if (parts.length === 0) return null;
  const one = period.total.cost.calls_without_cost === 1;
  return `${parts.join(" and ")} ${one ? "has" : "have"} no cost.`;
}

/** Today's spend in a sentence: a lower bound as soon as one call has no price. */
function spent(sum: Sum): string {
  const { usd, calls_without_cost } = sum.cost;
  if (usd === null) return `Spend ${NOT_KNOWN}`;
  return calls_without_cost ? `At least ${dollars(usd)} known` : dollars(usd);
}

function Today({ period, limits }: { period: Period; limits: Limit[] }) {
  const budget = limits.find((l) => l.scope === "day" && !l.provider && l.metric === "cost_usd");
  const missing = unpriced(period);
  const left =
    budget && budget.used !== null ? dollars(Math.max(0, budget.limit - budget.used)) : null;
  return (
    <Card title="Today" aria-label="Today" description={`${period.value}, the runner's day`}>
      <p className={s.lead}>
        {spent(period.total)}
        {budget
          ? ` of today's ${dollars(budget.limit)} budget.`
          : " today. No daily budget is set."}
      </p>
      {left ? (
        <p className={s.text}>
          {budget?.complete ? `${left} left.` : `At most ${left} left, counted on known costs.`}
        </p>
      ) : null}
      {missing ? (
        <>
          <p className={s.warn}>Not counted: {missing}</p>
          <p className={s.text}>
            A money limit counts only reported costs, so the rest never reaches it.{" "}
            {stillBinds(limits)}
          </p>
        </>
      ) : (
        <p className={s.text}>
          {calls(period.total) === 0 ? "No call has started today." : "Every call has a cost."}
        </p>
      )}
      {period.total.running ? (
        <p className={s.text}>
          {plural(period.total.running, "call")} still running: usage is not in yet.
        </p>
      ) : null}
    </Card>
  );
}

/** A day's limit that is used up stops every run, so it is said before anything else. */
function Reached({ limits, then }: { limits: Limit[]; then: string | null }) {
  const full = limits.filter((limit) => limit.scope === "day" && limit.reached);
  if (full.length === 0) return null;
  return (
    <Callout
      tone="bad"
      role="alert"
      title={`Today's limit is reached: ${full.map(limitName).join("; ")}`}
    >
      {then ?? "What happens next: not known."}
    </Callout>
  );
}

const toInbox = (
  <Anchor component={Link} to={"/" as never} fz="inherit">
    Decide on Needs you
  </Anchor>
);

/** The runs a limit has stopped, as the inbox lists them. They are decided there. */
function Stopped() {
  const { data, error } = useDecisions();
  const groups = data?.data.groups;
  const held = groups?.blocking.items.filter((item) => item.kind === "limit_hold") ?? [];
  const unseen = groups ? groups.blocking.total - groups.blocking.items.length : 0;
  return (
    <Card title="Stopped by a limit" aria-label="Stopped by a limit">
      {!groups ? (
        <p className={s.quiet}>
          {error ? `Whether a run is stopped: ${NOT_KNOWN}.` : "Reading what is stopped."}
        </p>
      ) : held.length === 0 ? (
        <p className={s.quiet}>
          {unseen > 0 ? (
            <>
              None among the items read; {unseen} more are on Needs you. {toInbox}
            </>
          ) : (
            "No run is listed as stopped by a limit."
          )}
        </p>
      ) : (
        <ul className={s.rows}>
          {held.map((item) => (
            <li key={item.run_id ?? item.question}>
              <p className={s.lead}>
                <StatusPill status="Held" tone="warn" /> {item.title ?? item.question}
              </p>
              {item.decision ? <p className={s.text}>{item.decision.sentence}</p> : null}
              {item.decision?.binds ? <p className={s.text}>{item.decision.binds}</p> : null}
              <p className={s.text}>Waiting on you: {item.question}</p>
              <p className={s.text}>
                {item.run_id !== undefined && item.tracker && item.issue !== undefined ? (
                  <>
                    <RunLink id={item.run_id}>
                      {runNumbers({
                        run_id: item.run_id,
                        tracker: item.tracker,
                        issue: item.issue,
                      })}
                    </RunLink>
                    {" · "}
                  </>
                ) : null}
                {toInbox}
              </p>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

function tokens(sum: Sum): string {
  if (sum.tokens === null) return `tokens ${NOT_KNOWN}`;
  const least = sum.calls_without_tokens ? "at least " : "";
  return `${least}${count(sum.tokens)} tokens`;
}

interface Named {
  key: string;
  name: ReactNode;
  detail: string | null;
  sum: Sum;
}

function Breakdown({
  title,
  column,
  period,
  list,
  rows,
}: {
  title: string;
  column: string;
  period: string;
  list: List<unknown>;
  rows: Named[];
}) {
  const rest = list.total - list.items.length;
  return (
    <Card title={title} aria-label={title} description={period}>
      {list.total === 0 ? (
        <p className={s.quiet}>No calls recorded.</p>
      ) : (
        <table className={s.table} aria-label={title}>
          <thead>
            <tr>
              <th scope="col">{column}</th>
              <th scope="col" className={s.number}>
                Calls
              </th>
              <th scope="col" className={s.number}>
                Known spend
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.key}>
                <th scope="row">
                  {row.name}
                  <span className={s.sub}>
                    {[row.detail, tokens(row.sum)].filter(Boolean).join(" · ")}
                  </span>
                </th>
                <td className={s.number}>
                  {count(calls(row.sum))}
                  {row.sum.cost.calls_without_cost ? (
                    <span className={s.sub}>{row.sum.cost.calls_without_cost} without a cost</span>
                  ) : null}
                </td>
                <td className={s.number}>{dollars(row.sum.cost.usd)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null}
    </Card>
  );
}

const PERIODS = [
  { value: "today", label: "Today" },
  { value: "month", label: "This month" },
];

function Breakdowns({ spend }: { spend: Spend }) {
  const [chosen, setChosen] = useState<"today" | "month">("today");
  const period = spend.periods[chosen];
  const named = chosen === "today" ? `Today, ${period.value}` : `This month, ${period.value}`;
  const note = costNote(period.total.cost);
  const said = `${named} · ${note ? "known part" : "every call has a cost"}`;
  const checks = period.account_checks;
  return (
    <>
      <SegmentedControl
        aria-label="Period"
        data={PERIODS}
        value={chosen}
        onChange={(value) => setChosen(value as "today" | "month")}
        style={{ alignSelf: "flex-start" }}
      />
      <p className={s.text}>
        {named}: {spent(period.total).replace("At least", "at least")},{" "}
        {plural(calls(period.total), "call")}, {tokens(period.total)}
        {note ? ` (${note})` : ""}.{chosen === "month" ? " There is no monthly budget." : ""}
      </p>
      <div className={s.tables}>
        <Breakdown
          title="By role"
          column="Role and named agent"
          period={said}
          list={period.by_role}
          rows={period.by_role.items.map((row) => ({
            key: `${row.role} ${row.agent}`,
            name: row.role ?? `Role ${NOT_KNOWN}`,
            detail: row.agent ?? "No named agent",
            sum: row,
          }))}
        />
        <Breakdown
          title="By model"
          column="Model and provider"
          period={said}
          list={period.by_model}
          rows={period.by_model.items.map((row) => ({
            key: `${row.provider} ${row.model} ${row.model_source}`,
            name: row.model ?? `Model ${NOT_KNOWN}`,
            detail: [
              row.provider ?? `provider ${NOT_KNOWN}`,
              row.model_source === "reported" ? "name as the provider reported it" : null,
            ]
              .filter(Boolean)
              .join(", "),
            sum: row,
          }))}
        />
        <Breakdown
          title="By project"
          column="Project"
          period={said}
          list={period.by_project}
          rows={period.by_project.items.map((row) => ({
            key: `${row.workspace} ${row.project}`,
            name: row.project ?? `Project ${NOT_KNOWN}`,
            detail: row.workspace ?? `workspace ${NOT_KNOWN}`,
            sum: row,
          }))}
        />
        <Breakdown
          title="By tracker issue"
          column="Issue"
          period={said}
          list={period.by_issue}
          rows={period.by_issue.items.map((row) => ({
            key: `${row.tracker} ${row.issue}`,
            name: runLabel(row),
            detail: [row.title, plural(row.runs, "run")].filter(Boolean).join(" · "),
            sum: row,
          }))}
        />
      </div>
      {calls(checks) > 0 ? (
        <p className={s.quiet}>
          Also: {plural(calls(checks), "check")} whether a paused provider is back, cost{" "}
          {dollars(checks.cost.usd)}. Not in the totals above and under no limit.
        </p>
      ) : null}
    </>
  );
}

function Limits({ spend }: { spend: Spend }) {
  const { items, total } = spend.limits;
  const rest = total - items.length;
  return (
    <Card
      title="Limits"
      aria-label="Limits"
      description="What the operator set, what each counts and how close it is"
    >
      {total === 0 ? (
        <p className={s.text}>
          No limit is set. Only each call's timeout and the number of tries the run's policy allows
          stop spending.
        </p>
      ) : (
        <>
          <ul className={s.rows}>
            {items.map((limit) => (
              <li key={`${limit.scope} ${limit.metric} ${limit.provider}`}>
                <p className={s.lead}>
                  {limitName(limit)}{" "}
                  {limit.reached ? <StatusPill status="Reached" tone="bad" /> : null}
                </p>
                <p className={s.text}>{closeness(limit)}</p>
                <p className={s.quiet}>Counts: {counts(limit)}</p>
              </li>
            ))}
          </ul>
          {rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null}
          <p className={s.text}>
            When one is reached: {spend.when_reached?.sentence ?? `${NOT_KNOWN}.`}
          </p>
          <p className={s.text}>
            Raising a limit or releasing the hold starts the run again from the approved base; the
            unfinished work is archived. What was spent stays counted. The cost of the fresh start
            is {NOT_KNOWN}. Only you can raise a limit. <MayDoAloneLink />
          </p>
        </>
      )}
      <p className={s.quiet}>
        Limits are set under provider_limits in the Factory's configuration. There is no monthly
        budget.
      </p>
    </Card>
  );
}

export function Cost() {
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "spend"],
    queryFn: ({ signal }) => readFactory<Spend>("spend", signal),
    refetchInterval: EVERY,
  });
  const spend = data?.data;
  const empty = spend && calls(spend.periods.today.total) + calls(spend.periods.month.total) === 0;
  return (
    <Page title="Cost" sub="What has been spent, on what, and what stops spending.">
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <LoadError error={error} what="spend" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading what was spent" /> : null}
      {spend ? (
        <>
          <p className={s.quiet}>
            All projects in this Factory's own history. Amounts are what providers report, not an
            invoice.
          </p>
          <Reached limits={spend.limits.items} then={spend.when_reached?.sentence ?? null} />
          {empty ? (
            <EmptyState title="No spend recorded yet" body="No call has started this month." />
          ) : (
            <Today period={spend.periods.today} limits={spend.limits.items} />
          )}
          <Stopped />
          {empty ? null : <Breakdowns spend={spend} />}
          <Limits spend={spend} />
        </>
      ) : null}
      {data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}</p> : null}
    </Page>
  );
}
