import { Anchor, SegmentedControl } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { CountTabs } from "@/components/desk/CountTabs";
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
  words,
} from "./common";
import s from "./cost.module.css";
import { closeness, counts, limitName, stillBinds } from "./limitWords";
import type { Limit, List, ModelSum, Period, Spend, Sum } from "./spend.types";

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
  <Anchor component={Link} to={"/" as never} className={s.inbox} fz="inherit">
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
        <ul className={s.looks}>
          {held.map((item) => (
            <li key={item.run_id ?? item.question}>
              <div>
                <p className={s.lead}>{item.title ?? item.question}</p>
                <p className={s.quiet}>
                  <StatusPill status="Held" tone="warn" />{" "}
                  {item.run_id !== undefined && item.tracker && item.issue !== undefined ? (
                    <RunLink id={item.run_id}>
                      {runNumbers({
                        run_id: item.run_id,
                        tracker: item.tracker,
                        issue: item.issue,
                      })}
                    </RunLink>
                  ) : null}
                </p>
              </div>
              {item.decision ? <p className={s.note}>{item.decision.sentence}</p> : null}
              {item.decision?.binds ? <p className={s.note}>{item.decision.binds}</p> : null}
              <p className={s.warn}>Waiting on you: {item.question}</p>
              <p className={s.act}>{toInbox}</p>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

type PeriodName = "today" | "month";

/** What each provider is known to have cost, in the order the models are listed. */
function byProvider(models: ModelSum[]) {
  const found = new Map<string, number | null>();
  for (const row of models) {
    const name = row.provider ?? `provider ${NOT_KNOWN}`;
    const so_far = found.get(name) ?? null;
    found.set(name, row.cost.usd === null ? so_far : (so_far ?? 0) + row.cost.usd);
  }
  return [...found].map(([name, usd]) => ({ name, usd }));
}

const SHADES = 4;

/** The known spend split by provider, with what is left of the day's budget as the empty end. */
function Providers({ models, left }: { models: ModelSum[]; left: number | null }) {
  const providers = byProvider(models);
  if (providers.length === 0) return null;
  return (
    <>
      <div className={s.split} aria-hidden>
        {providers.map((one, at) =>
          one.usd ? (
            <span key={one.name} data-shade={at % SHADES} style={{ flexGrow: one.usd }} />
          ) : null,
        )}
        {left ? <span data-shade="left" style={{ flexGrow: left }} /> : null}
      </div>
      <ul className={s.legend} aria-label="Known spend by provider">
        {providers.map((one, at) => (
          <li key={one.name}>
            <span
              className={s.dot}
              data-shade={one.usd === null ? "none" : at % SHADES}
              aria-hidden
            />
            {one.name} {dollars(one.usd)}
          </li>
        ))}
      </ul>
    </>
  );
}

interface Named {
  key: string;
  name: ReactNode;
  detail: string | null;
  sum: Sum;
}

function tokens(sum: Sum): string {
  if (sum.tokens === null) return `tokens ${NOT_KNOWN}`;
  const least = sum.calls_without_tokens ? "at least " : "";
  return `${least}${count(sum.tokens)} tokens`;
}

const unpricedCalls = (sum: Sum) =>
  sum.cost.calls_without_cost ? `${sum.cost.calls_without_cost} without a cost` : null;

const More = ({ list }: { list: List<unknown> }) => {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
};

/** One grouping as rows: a name, a bar against the largest known spend, and the amount. */
function Bars({ title, list, rows }: { title: string; list: List<unknown>; rows: Named[] }) {
  const most = Math.max(0, ...rows.map((row) => row.sum.cost.usd ?? 0));
  return (
    <div>
      <h3 className={s.over}>{title}</h3>
      {list.total === 0 ? (
        <p className={s.quiet}>No calls recorded.</p>
      ) : (
        <ul className={s.bars} aria-label={title}>
          {rows.map((row) => {
            const { usd } = row.sum.cost;
            return (
              <li key={row.key}>
                <span className={s.name}>{row.name}</span>
                <span className={s.track} data-unknown={usd === null || undefined} aria-hidden>
                  {usd ? <span style={{ width: `${(usd / most) * 100}%` }} /> : null}
                </span>
                <span className={usd === null ? s.unknown : s.amount}>{dollars(usd)}</span>
                <span className={s.sub}>
                  {[
                    row.detail,
                    plural(calls(row.sum), "call"),
                    unpricedCalls(row.sum),
                    tokens(row.sum),
                  ]
                    .filter(Boolean)
                    .join(" · ")}
                </span>
              </li>
            );
          })}
        </ul>
      )}
      <More list={list} />
    </div>
  );
}

const named = (name: PeriodName, period: Period) =>
  name === "today" ? `Today, ${period.value}` : `This month, ${period.value}`;

const said = (name: PeriodName, period: Period) =>
  `${named(name, period)} · ${costNote(period.total.cost) ? "known part" : "every call has a cost"}`;

/** The chosen period's total, what is not in it, and who spent it. */
function Total({ name, period, limits }: { name: PeriodName; period: Period; limits: Limit[] }) {
  const day = name === "today";
  const budget = day
    ? limits.find((l) => l.scope === "day" && !l.provider && l.metric === "cost_usd")
    : undefined;
  const left = budget && budget.used !== null ? Math.max(0, budget.limit - budget.used) : null;
  const missing = unpriced(period);
  const { usd } = period.total.cost;
  const note = costNote(period.total.cost);
  const title = day ? "Spend today" : "Spend this month";
  const checks = period.account_checks;
  return (
    <Card title={title} aria-label={title} description={said(name, period)}>
      <div className={s.stack}>
        <div className={s.figureRow}>
          <p className={s.figure}>
            <span>{usd === null ? `Spend ${NOT_KNOWN}` : dollars(usd)}</span>
            {usd !== null && note ? <small> known</small> : null}
          </p>
          <p className={s.quiet}>
            {!day
              ? "There is no monthly budget."
              : !budget
                ? "No daily budget is set."
                : left === null
                  ? `Of ${dollars(budget.limit)} a day: what is left is ${NOT_KNOWN}.`
                  : `${budget.complete ? "" : "At most "}${dollars(left)} of ${dollars(budget.limit)} left${budget.complete ? "" : ", counted on known costs"}.`}
          </p>
        </div>
        {period.by_model.total === period.by_model.items.length ? (
          <Providers models={period.by_model.items} left={left} />
        ) : null}
        <p className={s.quiet}>
          {plural(calls(period.total), "call")} · {tokens(period.total)}
        </p>
        {missing ? (
          <div>
            <p className={s.warn}>Not counted: {missing}</p>
            <p className={s.note}>
              A money limit counts only reported costs, so the rest never reaches it.{" "}
              {stillBinds(limits)}
            </p>
          </div>
        ) : (
          <p className={s.note}>
            {calls(period.total) === 0 ? "No call has started." : "Every call has a cost."}
          </p>
        )}
        {period.total.running ? (
          <p className={s.note}>
            {plural(period.total.running, "call")} still running: usage is not in yet.
          </p>
        ) : null}
        <div className={s.divided}>
          <Bars
            title="By role"
            list={period.by_role}
            rows={period.by_role.items.map((row) => ({
              key: `${row.role} ${row.agent}`,
              name: row.role ? words(row.role) : `Role ${NOT_KNOWN}`,
              detail: row.agent ?? "No named agent",
              sum: row,
            }))}
          />
        </div>
        {calls(checks) > 0 ? (
          <p className={s.quiet}>
            Also: {plural(calls(checks), "check")} whether a paused provider is back, cost{" "}
            {dollars(checks.cost.usd)}. Not in the total above and under no limit.
          </p>
        ) : null}
      </div>
    </Card>
  );
}

function Work({ name, period }: { name: PeriodName; period: Period }) {
  return (
    <Card title="Cost by work" aria-label="Cost by work" description={said(name, period)}>
      <div className={s.stack}>
        <Bars
          title="By tracker issue"
          list={period.by_issue}
          rows={period.by_issue.items.map((row) => ({
            key: `${row.tracker} ${row.issue}`,
            name: row.title ?? runLabel(row),
            detail: [row.title ? runLabel(row) : null, plural(row.runs, "run")]
              .filter(Boolean)
              .join(" · "),
            sum: row,
          }))}
        />
        <div className={s.divided}>
          <Bars
            title="By project"
            list={period.by_project}
            rows={period.by_project.items.map((row) => ({
              key: `${row.workspace} ${row.project}`,
              name: row.project ?? `Project ${NOT_KNOWN}`,
              detail: row.workspace ?? `workspace ${NOT_KNOWN}`,
              sum: row,
            }))}
          />
        </div>
      </div>
    </Card>
  );
}

function Models({ name, period }: { name: PeriodName; period: Period }) {
  const list = period.by_model;
  return (
    <Card title="Models in use" aria-label="Models in use" description={said(name, period)}>
      {list.total === 0 ? (
        <p className={s.quiet}>No calls recorded.</p>
      ) : (
        <ul className={s.tiles} aria-label="By model">
          {list.items.map((row) => (
            <li key={`${row.provider} ${row.model} ${row.model_source}`}>
              <h3>{row.model ?? `Model ${NOT_KNOWN}`}</h3>
              <p className={s.quiet}>
                {[
                  row.provider ?? `provider ${NOT_KNOWN}`,
                  row.model_source === "reported" ? "name as the provider reported it" : null,
                ]
                  .filter(Boolean)
                  .join(", ")}
              </p>
              <dl>
                <div>
                  <dt>Known spend</dt>
                  <dd className={row.cost.usd === null ? s.unknown : undefined}>
                    {dollars(row.cost.usd)}
                  </dd>
                </div>
                <div>
                  <dt>Calls</dt>
                  <dd>{count(calls(row))}</dd>
                </div>
                <div>
                  <dt>Tokens</dt>
                  <dd className={row.tokens === null ? s.unknown : undefined}>
                    {row.tokens === null
                      ? NOT_KNOWN
                      : `${row.calls_without_tokens ? "at least " : ""}${count(row.tokens)}`}
                  </dd>
                </div>
              </dl>
              {unpricedCalls(row) ? <p className={s.warn}>{unpricedCalls(row)}</p> : null}
            </li>
          ))}
        </ul>
      )}
      <More list={list} />
    </Card>
  );
}

function Limits({ spend }: { spend: Spend }) {
  const { items, total } = spend.limits;
  const rest = total - items.length;
  return (
    <div className={s.limits}>
      <Card
        title="Limits"
        aria-label="Limits"
        description="What the operator set, what each counts and how close it is"
      >
        {total === 0 ? (
          <p className={s.note}>
            No limit is set. Only each call's timeout and the number of tries the run's policy
            allows stop spending.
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
                  {limit.used === null ? null : (
                    <div className={s.track} data-reached={limit.reached || undefined} aria-hidden>
                      <span
                        style={{ width: `${Math.min(100, (limit.used / limit.limit) * 100)}%` }}
                      />
                    </div>
                  )}
                  <p className={s.note}>{closeness(limit)}</p>
                  <p className={s.quiet}>Counts: {counts(limit)}</p>
                </li>
              ))}
            </ul>
            {rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null}
          </>
        )}
      </Card>
      <Card title="When a limit is reached" aria-label="When a limit is reached">
        <div className={s.stack}>
          {total === 0 ? null : (
            <>
              <p className={s.note}>
                When one is reached: {spend.when_reached?.sentence ?? `${NOT_KNOWN}.`}
              </p>
              <p className={s.note}>
                Raising a limit or releasing the hold starts the run again from the approved base;
                the unfinished work is archived. What was spent stays counted. The cost of the fresh
                start is {NOT_KNOWN}. Only you can raise a limit. <MayDoAloneLink />
              </p>
            </>
          )}
          <p className={s.quiet}>
            Limits are set under provider_limits in the Factory's configuration. There is no monthly
            budget.
          </p>
        </div>
      </Card>
    </div>
  );
}

const SECTIONS = ["spend", "models", "limits"] as const;
type Section = (typeof SECTIONS)[number];

const PERIODS = [
  { value: "today", label: "Today" },
  { value: "month", label: "This month" },
];

/** One section at a time. The section and the period are part of the address. */
function Sections({ spend }: { spend: Spend }) {
  const asked = useSearch({ strict: false }) as { section?: string; period?: string };
  const section: Section = SECTIONS.find((name) => name === asked.section) ?? "spend";
  const name: PeriodName = asked.period === "month" ? "month" : "today";
  const navigate = useNavigate();
  const go = (next: Section, period: PeriodName) =>
    void navigate({
      to: "/cost" as never,
      search: { section: next, period: period === "month" ? period : undefined } as never,
      replace: true,
    });
  const { today, month } = spend.periods;
  const period = spend.periods[name];
  const empty = calls(today.total) + calls(month.total) === 0;
  const reached = spend.limits.items.filter((limit) => limit.reached).length;
  return (
    <>
      <div className={s.controls}>
        <CountTabs<Section>
          label="Sections"
          value={section}
          onChange={(next) => go(next, name)}
          variant="segment"
          items={[
            { value: "spend", label: "Spend", count: dollars(period.total.cost.usd) },
            { value: "models", label: "Models", count: period.by_model.total },
            {
              value: "limits",
              label: "Limits",
              count: reached ? `${reached} reached` : `${spend.limits.total} set`,
            },
          ]}
        />
        {section === "limits" || empty ? null : (
          <SegmentedControl
            aria-label="Period"
            data={PERIODS}
            value={name}
            onChange={(value) => go(section, value as PeriodName)}
          />
        )}
      </div>
      {section === "limits" ? (
        <Limits spend={spend} />
      ) : empty ? (
        <EmptyState title="No spend recorded yet" body="No call has started this month." />
      ) : section === "models" ? (
        <Models name={name} period={period} />
      ) : (
        <div className={s.pair}>
          <Total name={name} period={period} limits={spend.limits.items} />
          <Work name={name} period={period} />
        </div>
      )}
    </>
  );
}

export function Cost() {
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "spend"],
    queryFn: ({ signal }) => readFactory<Spend>("spend", signal),
    refetchInterval: EVERY,
  });
  const spend = data?.data;
  return (
    <Page title="Cost" sub="What has been spent, on what, and what stops spending." width="full">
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
          <Reached limits={spend.limits.items} then={spend.when_reached?.sentence ?? null} />
          <Stopped />
          <Sections spend={spend} />
        </>
      ) : null}
      {data ? (
        <p className={s.quiet}>
          All projects in this Factory's own history. Amounts are what providers report, not an
          invoice. Read {formatDateTime(data.readAt)}.
        </p>
      ) : null}
    </Page>
  );
}
