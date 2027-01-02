import { Anchor } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { useState } from "react";
import { Chip } from "@/components/controls";
import { CountTabs } from "@/components/desk/CountTabs";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDate, formatDateTime } from "@/lib/format";
import { readFactory } from "./api";
import {
  CommandBox,
  dollars,
  durationText,
  NOT_KNOWN,
  OptionList,
  PageLoadError,
  pageEvery,
  RunLink,
  runLabel,
} from "./common";
import s from "./quality.module.css";
import type {
  Focus,
  Grading,
  List,
  Look,
  Metric,
  Outcome,
  Quality as QualityData,
  RoleScore,
  Section,
  Version,
} from "./quality.types";

const SECTIONS: Section[] = ["scores", "versions", "grading"];

export function useQuality() {
  return useQuery({
    queryKey: ["factory", "quality"],
    queryFn: ({ signal }) => readFactory<QualityData>("quality", signal),
    refetchInterval: pageEvery,
  });
}

/** A share as a whole percent, or null when either number is missing. */
const percent = (passed: number | null, cases: number | null) =>
  passed === null || !cases ? null : Math.round((passed / cases) * 100);

const percentText = (value: number | null) => (value === null ? NOT_KNOWN : `${value}%`);

const versionText = (version: number | null) => (version === null ? NOT_KNOWN : `v${version}`);

const dayText = (iso: string | null) => (iso ? formatDate(iso) : NOT_KNOWN);

const signed = (value: number) => (value > 0 ? `+${value}` : `−${Math.abs(value)}`);

/**
 * A change in score, in words and a colour. Lower is amber, and red only when it is known to be more than chance
 * explains.
 */
function Change({ by, beyondChance }: { by: number | null; beyondChance: boolean | null }) {
  if (by === null) return <span className={s.quiet}>change {NOT_KNOWN}</span>;
  if (by === 0) return <span className={s.quiet}>no change</span>;
  const tone = by > 0 ? "good" : beyondChance ? "bad" : "warn";
  return (
    <span className={s.delta} data-tone={tone}>
      {signed(by)} pts {by > 0 ? "higher" : "lower"}
    </span>
  );
}

const chanceText = (beyond: boolean | null) =>
  beyond === null ? "chance: not known" : beyond ? "more than chance" : "may be chance";

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
}

function ToInbox() {
  return (
    <Anchor component={Link} to={"/" as never} className={s.inbox} fz="inherit">
      Decide on Needs you
    </Anchor>
  );
}

function NeedsALook({ looks }: { looks: List<Look> }) {
  return (
    <Card title="Needs a look" aria-label="Needs a look">
      {looks.total === 0 ? (
        <p className={s.quiet}>Nothing about quality needs a look.</p>
      ) : (
        <ul className={s.looks}>
          {looks.items.map((look) => (
            <li key={look.code}>
              <p className={s.name}>{look.sentence}</p>
              {look.detail ? <p className={s.small}>{look.detail}</p> : null}
              <p className={s.act}>
                {look.needs_you ? (
                  <ToInbox />
                ) : (
                  <Anchor
                    component={Link}
                    to={"/quality" as never}
                    search={{ section: look.section } as never}
                    className={s.inbox}
                    fz="inherit"
                  >
                    See what is left to grade
                  </Anchor>
                )}
              </p>
              {look.recommendation ? (
                <p className={s.good}>
                  Recommended there: {look.recommendation.label}. Why: {look.recommendation.reason}
                </p>
              ) : null}
              {look.note ? <p className={s.small}>{look.note}</p> : null}
            </li>
          ))}
        </ul>
      )}
      <More list={looks} />
    </Card>
  );
}

function RoleCard({ role, shown }: { role: RoleScore; shown: boolean }) {
  const now = percent(role.passed, role.cases);
  const before = percent(role.previous_passed, role.cases);
  return (
    <li className={s.role} data-shown={shown || undefined}>
      <h3>{role.name}</h3>
      <p className={s.small}>
        {role.provider ?? `provider ${NOT_KNOWN}`} · {versionText(role.version)}
        {shown ? " · shown below" : ""}
      </p>
      <p className={s.score}>
        <strong>{percentText(now)}</strong>{" "}
        <Change
          by={now === null || before === null ? null : now - before}
          beyondChance={role.beyond_chance}
        />
      </p>
      <p className={s.small}>
        {role.passed ?? NOT_KNOWN} of {role.cases ?? NOT_KNOWN} cases · {dayText(role.scored_at)}
      </p>
      <p className={s.small}>
        {role.previous_version === null
          ? "no earlier version scored"
          : `against v${role.previous_version}: ${chanceText(role.beyond_chance)}`}
      </p>
    </li>
  );
}

function metricText(metric: Metric, value: number): string {
  if (metric.unit === "usd") return dollars(value);
  if (metric.unit === "seconds") return durationText(value);
  return `${value}%`;
}

function MetricRow({ metric }: { metric: Metric }) {
  const { value, previous } = metric;
  const by = value === null || previous === null ? null : value - previous;
  const better = by !== null && (metric.better === "higher" ? by > 0 : by < 0);
  let change = `change ${NOT_KNOWN}`;
  if (by === 0) change = "no change";
  else if (by !== null) {
    const size = Math.abs(by);
    const amount =
      metric.unit === "percent" ? `${size} pts` : metricText(metric, Math.round(size * 100) / 100);
    change = `${by > 0 ? "+" : "−"}${amount} ${better ? "better" : "worse"}`;
  }
  const tone =
    by === null || by === 0 ? undefined : better ? "good" : metric.beyond_chance ? "bad" : "warn";
  return (
    <li>
      <span className={s.grow}>
        {metric.label} {metric.detail ? <small>{metric.detail}</small> : null}
      </span>
      <strong>{value === null ? NOT_KNOWN : metricText(metric, value)}</strong>
      <span className={s.delta} data-tone={tone}>
        {change}
      </span>
    </li>
  );
}

function Scorecard({ focus, role }: { focus: Focus; role: RoleScore | undefined }) {
  const now = percent(role?.passed ?? null, role?.cases ?? null);
  const before = percent(role?.previous_passed ?? null, role?.cases ?? null);
  const by = now === null || before === null ? null : now - before;
  const name = role?.name ?? focus.role;
  const runs = focus.runs_per_case;
  return (
    <Card
      title={name}
      description={[
        `v${focus.version} against ${versionText(focus.previous_version)}`,
        focus.model ?? `model ${NOT_KNOWN}`,
        `${role?.cases ?? NOT_KNOWN} cases, ${runs === 1 ? "each run once" : `runs per case: ${runs ?? NOT_KNOWN}`}`,
        dayText(focus.scored_at),
      ].join(" · ")}
      actions={
        by !== null && by < 0 ? (
          <StatusPill
            status={`Lower, ${chanceText(role?.beyond_chance ?? null)}`}
            tone={role?.beyond_chance ? "bad" : "warn"}
          />
        ) : null
      }
      aria-label="Scorecard"
    >
      <div className={s.stack}>
        <div className={s.panel}>
          <p className={s.figureRow}>
            <span className={s.figure}>
              <strong>{percentText(now)}</strong> passed
            </span>
            <Change by={by} beyondChance={role?.beyond_chance ?? null} />
          </p>
          {now !== null ? (
            <svg className={s.bar} viewBox="0 0 100 4" preserveAspectRatio="none" aria-hidden>
              <rect className={s.track} width="100" height="4" />
              <rect className={s.fill} width={now} height="4" />
              {before === null ? null : (
                <rect className={s.mark} x={before} width="0.5" height="4" />
              )}
            </svg>
          ) : null}
          <p className={s.figureRow}>
            <span className={s.small}>
              {role?.passed ?? NOT_KNOWN} of {role?.cases ?? NOT_KNOWN} cases passed
            </span>
            <span className={s.small}>
              {versionText(focus.previous_version)} · {role?.previous_passed ?? NOT_KNOWN} passed
            </span>
          </p>
          {focus.chance ? <p className={s.warn}>{focus.chance}</p> : null}
        </div>
        <ul className={s.metrics}>
          {focus.metrics.map((metric) => (
            <MetricRow key={metric.code} metric={metric} />
          ))}
        </ul>
        {focus.sample ? <p className={s.small}>{focus.sample}</p> : null}
        <h3 className={s.over}>
          Failing cases · {focus.failures.items.length} of {focus.failures.total} shown
        </h3>
        <ul className={s.panels}>
          {focus.failures.items.map((failed) => (
            <li key={failed.case} className={s.panel}>
              <p>
                #{failed.case} · {failed.name}
              </p>
              <p className={s.small}>
                Expected: {failed.expected ?? NOT_KNOWN} · Got: {failed.got ?? NOT_KNOWN}
              </p>
            </li>
          ))}
        </ul>
      </div>
    </Card>
  );
}

function Sources({ focus }: { focus: Focus }) {
  const { sources, proposed_case: proposed, rerun } = focus;
  let start = 0;
  const total = sources.total;
  return (
    <Card
      title={`Where the ${total ?? ""} cases come from`.replace("  ", " ")}
      description={`Collected since ${dayText(sources.since)}`}
      aria-label="Where cases come from"
    >
      <div className={s.stack}>
        {total ? (
          <svg
            className={s.split}
            viewBox={`0 0 ${total} 8`}
            preserveAspectRatio="none"
            aria-hidden
          >
            {sources.items.map((source, i) => {
              const x = start;
              start += source.count ?? 0;
              return (
                <rect key={source.code} data-shade={i} x={x} width={source.count ?? 0} height="8" />
              );
            })}
          </svg>
        ) : null}
        <ul className={s.counts}>
          {sources.items.map((source) => (
            <li key={source.code}>
              <span className={s.grow}>{source.label}</span>
              <strong>{source.count ?? NOT_KNOWN}</strong>
            </li>
          ))}
        </ul>
        {proposed ? (
          <div className={s.panel}>
            <p className={s.warn}>New case proposed · waiting on you</p>
            <p>{proposed.sentence}</p>
            <dl className={s.facts}>
              <dt>From</dt>
              <dd>{proposed.from}</dd>
              <dt>Change</dt>
              <dd>{proposed.change ?? NOT_KNOWN}</dd>
              <dt>Cause</dt>
              <dd>{proposed.cause ?? NOT_KNOWN}</dd>
            </dl>
            <OptionList options={proposed.options} about="the proposed case" />
            <p className={s.act}>
              <ToInbox />
            </p>
          </div>
        ) : null}
        <div className={s.panel}>
          <h3 className={s.over}>
            Running cases again · estimated at {dollars(rerun.cost_per_case_usd)} a case
          </h3>
          <OptionList options={rerun.options} about="running cases again" />
          <p className={s.small}>Nothing can be started from this page.</p>
        </div>
      </div>
    </Card>
  );
}

function Scores({ quality }: { quality: QualityData }) {
  const { roles, focus } = quality;
  return (
    <>
      {roles.total === 0 ? <EmptyState compact title="No role has been scored yet" /> : null}
      <ul className={s.roles} aria-label="Roles">
        {roles.items.map((role) => (
          <RoleCard key={role.code} role={role} shown={role.code === focus?.role} />
        ))}
        {quality.not_scored.length ? (
          <li className={s.unscored}>
            <h3>Not scored</h3>
            {quality.not_scored.map((one) => (
              <p key={one.name} className={s.small}>
                {one.name}: {one.sentence}
              </p>
            ))}
          </li>
        ) : null}
      </ul>
      <More list={roles} />
      {focus ? (
        <div className={s.pair}>
          <Scorecard focus={focus} role={roles.items.find((r) => r.code === focus.role)} />
          <Sources focus={focus} />
        </div>
      ) : (
        <p className={s.quiet}>The detail of a role's score is not known.</p>
      )}
    </>
  );
}

/** The scores of the versions over time, oldest first. Versions without a score are left out of the line. */
function Line({ versions }: { versions: Version[] }) {
  const scored = [...versions].reverse().flatMap((version) => {
    const value = percent(version.passed, version.cases);
    return value === null ? [] : [{ value, live: version.live }];
  });
  if (scored.length < 2) return null;
  const low = Math.min(...scored.map((p) => p.value));
  const span = Math.max(...scored.map((p) => p.value)) - low || 1;
  const points = scored.map((p, i) => ({
    ...p,
    x: 10 + (i * 380) / (scored.length - 1),
    y: 86 - ((p.value - low) / span) * 74,
  }));
  return (
    <svg
      className={s.line}
      viewBox="0 0 400 96"
      role="img"
      aria-label={`Score by version, oldest first: ${scored.map((p) => `${p.value}%`).join(", ")}`}
    >
      <polyline points={points.map((p) => `${p.x},${p.y}`).join(" ")} />
      {points.map((p) => (
        <circle key={p.x} cx={p.x} cy={p.y} r={p.live ? 5 : 3} data-live={p.live || undefined} />
      ))}
    </svg>
  );
}

function History({ focus, name }: { focus: Focus; name: string }) {
  const { versions, changes, change_rule: rule } = focus;
  return (
    <Card
      title={`${name} · versions`}
      description={`The same cases for every version, last scored ${dayText(focus.scored_at)}`}
      aria-label="Version history"
    >
      <div className={s.stack}>
        <Line versions={versions.items} />
        <ol className={s.versions}>
          {versions.items.map((version, i) => {
            const value = percent(version.passed, version.cases);
            const older = versions.items[i + 1];
            const before = older ? percent(older.passed, older.cases) : null;
            return (
              <li key={version.version} data-live={version.live || undefined}>
                <span className={s.number}>v{version.version}</span>
                <span className={s.grow}>
                  {version.summary ?? `what changed: ${NOT_KNOWN}`}{" "}
                  {version.live ? <StatusPill status="Live" tone="good" /> : null}
                  <span className={s.small}>
                    {version.changed_by ?? `who: ${NOT_KNOWN}`} ·{" "}
                    {version.changed_at ? dayText(version.changed_at) : `when: ${NOT_KNOWN}`}
                    {before !== null && value !== null ? (
                      <>
                        {" · "}
                        <Change by={value - before} beyondChance={null} />
                      </>
                    ) : null}
                  </span>
                </span>
                <span className={s.right}>
                  <strong>{percentText(value)}</strong>
                  <span className={s.small}>
                    {version.passed ?? NOT_KNOWN}/{version.cases ?? NOT_KNOWN}
                  </span>
                </span>
              </li>
            );
          })}
        </ol>
        <More list={versions} />
        {focus.versions_note ? <p className={s.small}>{focus.versions_note}</p> : null}
        {changes ? (
          <div className={s.panel}>
            <p className={s.figureRow}>
              <span className={s.small}>
                {versionText(focus.previous_version)} → v{focus.version}
              </span>
              <span className={s.small}>
                {changes.words_added ?? NOT_KNOWN} words added, {changes.words_removed ?? NOT_KNOWN}{" "}
                removed
              </span>
            </p>
            <p>
              {changes.parts.map((part) => {
                if (part.change === "added")
                  return (
                    <ins key={part.text} className={s.added}>
                      {part.text}{" "}
                    </ins>
                  );
                if (part.change === "removed")
                  return (
                    <del key={part.text} className={s.removed}>
                      {part.text}{" "}
                    </del>
                  );
                return <span key={part.text}>{part.text} </span>;
              })}
            </p>
            <p className={s.small}>
              Added words are green; removed words are struck through.
              {changes.complete
                ? " This is the whole change."
                : " Only part of the change is shown."}
            </p>
          </div>
        ) : (
          <p className={s.quiet}>What changed in the text is not known.</p>
        )}
        <div className={s.panel}>
          <h3 className={s.over}>Who may change these instructions</h3>
          <p>{rule.sentence}</p>
          {rule.today ? <p className={s.small}>{rule.today}</p> : null}
        </div>
      </div>
    </Card>
  );
}

const OUTCOME = { pass: "Pass", fail: "Fail" } as const;

function Verdict({ outcome }: { outcome: Outcome }) {
  return (
    <StatusPill
      status={outcome ? OUTCOME[outcome] : NOT_KNOWN}
      tone={outcome === "pass" ? "good" : outcome === "fail" ? "bad" : "neutral"}
    />
  );
}

const FILTERS = ["all", "changed", "failing"] as const;

function Compare({ focus, name }: { focus: Focus; name: string }) {
  const [filter, setFilter] = useState<(typeof FILTERS)[number]>("all");
  const comparison = focus.comparison;
  const before = versionText(focus.previous_version);
  const title = `${name} · instructions`;
  if (!comparison) {
    return (
      <Card title={title} aria-label="Compare versions">
        <p className={s.quiet}>No two versions have been run on the same cases.</p>
      </Card>
    );
  }
  const { cases } = comparison;
  const keep = {
    all: () => true,
    changed: (c: (typeof cases.items)[number]) => c.before !== c.after,
    failing: (c: (typeof cases.items)[number]) => c.after === "fail",
  };
  const labels = { all: "All", changed: "Changed", failing: `Failing in v${focus.version}` };
  const passing = (side: "before" | "after") =>
    cases.items.filter((c) => c[side] === "pass").length;
  const newly = (to: Outcome) => cases.items.filter((c) => c.before !== c.after && c.after === to);
  return (
    <Card
      title={title}
      description={`${before} against v${focus.version} on the same ${cases.total} cases`}
      aria-label="Compare versions"
    >
      <div className={s.stack}>
        <div className={s.sides}>
          <div className={s.panel}>
            <p className={s.small}>{before} · before</p>
            <p className={s.figure}>
              <strong>
                {passing("before")} of {cases.items.length}
              </strong>{" "}
              pass
            </p>
          </div>
          <span aria-hidden>→</span>
          <div className={s.panel}>
            <p className={s.small}>v{focus.version} · live</p>
            <p className={s.figure}>
              <strong>
                {passing("after")} of {cases.items.length}
              </strong>{" "}
              pass
            </p>
          </div>
        </div>
        <p className={s.warn}>
          {newly("fail").length} newly fail, {newly("pass").length} newly pass. {comparison.note}
        </p>
        <fieldset className={s.chips}>
          <legend className={s.hidden}>Which cases</legend>
          {FILTERS.map((key) => (
            <Chip
              key={key}
              active={filter === key}
              count={cases.items.filter(keep[key]).length}
              onClick={() => setFilter(key)}
            >
              {labels[key]}
            </Chip>
          ))}
        </fieldset>
        <ul className={s.cases} aria-label="Cases compared">
          {cases.items.filter(keep[filter]).map((c) => (
            <li key={c.name}>
              <span className={s.grow}>
                {c.name}
                {c.before !== c.after ? (
                  <span className={c.after === "pass" ? s.good : s.warn}>
                    {c.after === "pass" ? "Newly passes" : "Newly fails"} in v{focus.version}
                  </span>
                ) : null}
              </span>
              <span className={s.verdicts}>
                <Verdict outcome={c.before} />
                <span aria-hidden>→</span>
                <Verdict outcome={c.after} />
              </span>
            </li>
          ))}
        </ul>
        <More list={cases} />
        <div className={s.panel}>
          <p className={s.figureRow}>
            <span className={s.name}>Go back to {before}?</span>
            <span className={s.warn}>Waiting on you · suggestion</span>
          </p>
          <OptionList options={comparison.options} about="the instructions" />
          {comparison.related ? <p className={s.small}>{comparison.related}</p> : null}
          <p className={s.act}>
            <ToInbox />
          </p>
        </div>
      </div>
    </Card>
  );
}

const GRADES = { good: "Good", bad: "Bad", skip: "Skipped" } as const;

function Grade({ grading }: { grading: Grading }) {
  const { next, how, verdicts, total } = grading;
  const tally = (verdict: keyof typeof GRADES) => verdicts.filter((v) => v === verdict).length;
  return (
    <Card
      title="Grade reviewer findings"
      description="Good or Bad becomes a case, Skip creates nothing."
      actions={
        <span className={s.name}>
          {verdicts.length} of {total} graded
        </span>
      }
      aria-label="Grade findings"
    >
      <div className={s.stack}>
        {total ? (
          <svg
            className={s.progress}
            viewBox={`0 0 ${total} 3`}
            preserveAspectRatio="none"
            aria-hidden
          >
            {Array.from({ length: total }, (_, i) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: one bar for each place in a fixed count
              <rect key={i} data-grade={verdicts[i] ?? "open"} x={i} width="0.96" height="3" />
            ))}
          </svg>
        ) : null}
        <p className={s.small}>
          Graded so far: {tally("good")} good, {tally("bad")} bad, {tally("skip")} skipped.
        </p>
        {next ? (
          <div className={s.panel}>
            <p className={s.small}>
              <RunLink id={next.run_id}>Run {next.run_id}</RunLink> · {runLabel(next)} ·{" "}
              {next.title ?? `title ${NOT_KNOWN}`} · {next.role} {versionText(next.version)}
            </p>
            <h3 className={s.label}>What was asked</h3>
            <p>{next.asked ?? NOT_KNOWN}</p>
            <h3 className={s.label}>The finding, written by the {next.role}</h3>
            <p>“{next.finding}”</p>
            <div className={s.happened}>
              <h3 className={s.label}>What happened next</h3>
              <p>{next.happened ?? NOT_KNOWN}</p>
            </div>
          </div>
        ) : (
          <p className={s.quiet}>No finding is left to grade.</p>
        )}
        {next ? <p>Your grade: not given yet.</p> : null}
        <p className={s.dashed}>
          {how.sentence} The agent's own suggestion is shown only after you grade.
        </p>
        {how.command ? <CommandBox command={how.command} label="command: grade a finding" /> : null}
      </div>
    </Card>
  );
}

function PracticeChanges({ practice }: { practice: NonNullable<QualityData["practice"]> }) {
  const { changes } = practice;
  const caught = changes.items.filter((c) => c.caught).length;
  const missed = changes.items.filter((c) => c.caught === false);
  return (
    <Card
      title="Practice changes"
      description={`${practice.role} ${versionText(practice.version)} · made-up changes with a planted bug · ${
        practice.run_at ? formatDateTime(practice.run_at) : `time ${NOT_KNOWN}`
      }`}
      actions={
        <span className={s.figure}>
          <strong>{caught}</strong> of {changes.items.length} caught
        </span>
      }
      aria-label="Practice changes"
    >
      <div className={s.stack}>
        <ul className={s.practice}>
          {changes.items.map((change) => (
            <li key={change.name} data-missed={change.caught === false || undefined}>
              <span className={s.grow}>{change.name}</span>
              <span className={s.rounds} aria-hidden>
                {Array.from({ length: (change.rounds ?? 1) - 1 }, (_, i) => (
                  // biome-ignore lint/suspicious/noArrayIndexKey: identical dots
                  <i key={i} />
                ))}
                <b data-caught={change.caught ?? "unknown"} />
              </span>
              <span className={s.ended}>
                {change.caught === null ? NOT_KNOWN : change.caught ? "caught" : "missed"}, round{" "}
                {change.rounds ?? NOT_KNOWN}
              </span>
            </li>
          ))}
        </ul>
        <More list={changes} />
        <p className={s.small}>Small dot: a round of review. Large dot: where it ended.</p>
        {missed.map((change) =>
          change.story ? (
            <div key={change.name} className={s.panel}>
              <h3 className={s.over}>Missed: {change.name}</h3>
              <dl className={s.facts}>
                <dt>Builder</dt>
                <dd>{change.story.builder ?? NOT_KNOWN}</dd>
                <dt>{practice.role}</dt>
                <dd>{change.story.reviewer ?? NOT_KNOWN}</dd>
                <dt>Expected</dt>
                <dd>{change.story.expected ?? NOT_KNOWN}</dd>
              </dl>
            </div>
          ) : null,
        )}
        {practice.note ? <p className={s.small}>{practice.note}</p> : null}
        <p className={s.small}>
          Running the missed ones again is estimated at {dollars(practice.rerun_missed_usd)}, all of
          them at {dollars(practice.rerun_all_usd)}. Nothing can be started from this page.
        </p>
      </div>
    </Card>
  );
}

function Sections({ quality }: { quality: QualityData }) {
  const asked = useSearch({ strict: false }) as { section?: string };
  const section = SECTIONS.find((name) => name === asked.section) ?? "scores";
  const navigate = useNavigate();
  const { roles, focus, grading, practice } = quality;
  const name = roles.items.find((r) => r.code === focus?.role)?.name ?? focus?.role ?? "";
  return (
    <>
      <CountTabs<Section>
        label="Sections"
        value={section}
        onChange={(next) =>
          void navigate({
            to: "/quality" as never,
            search: { section: next } as never,
            replace: true,
          })
        }
        variant="segment"
        items={[
          { value: "scores", label: "Scores", count: roles.total },
          { value: "versions", label: "Versions", count: focus?.versions.total },
          {
            value: "grading",
            label: "Grade and practice",
            count: grading ? grading.total - grading.verdicts.length : undefined,
          },
        ]}
      />
      {section === "scores" ? <Scores quality={quality} /> : null}
      {section === "versions" ? (
        focus ? (
          <div className={s.pair}>
            <History focus={focus} name={name} />
            <Compare focus={focus} name={name} />
          </div>
        ) : (
          <EmptyState compact title="No versions have been scored yet" />
        )
      ) : null}
      {section === "grading" ? (
        <div className={s.pair}>
          {grading ? (
            <Grade grading={grading} />
          ) : (
            <EmptyState compact title="Nothing to grade is recorded" />
          )}
          {practice ? (
            <PracticeChanges practice={practice} />
          ) : (
            <EmptyState compact title="No practice run is recorded" />
          )}
        </div>
      ) : null}
    </>
  );
}

export function Quality() {
  const { data, error, refetch } = useQuality();
  const quality = data?.data;
  return (
    <Page
      title="Quality"
      width="full"
      sub={quality?.headline ?? "How well does each role do its work, and is that changing?"}
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <PageLoadError error={error} what="quality" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the scores" /> : null}
      {quality ? (
        <>
          <NeedsALook looks={quality.looks} />
          <Sections quality={quality} />
        </>
      ) : null}
      {data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}.</p> : null}
    </Page>
  );
}
