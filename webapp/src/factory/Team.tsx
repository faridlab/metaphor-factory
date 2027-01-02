import { Anchor } from "@mantine/core";
import { IconLock } from "@tabler/icons-react";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { CountTabs } from "@/components/desk/CountTabs";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime } from "@/lib/format";
import { readFactory } from "./api";
import { CommandBox, dollars, durationText, EVERY, NOT_KNOWN, RunLink, timeText } from "./common";
import s from "./team.module.css";
import type { Action, Change, Limit, List, Look, Role, Rule, Team as TeamData } from "./team.types";

const SECTIONS = ["roles", "actions", "rules"] as const;
type Section = (typeof SECTIONS)[number];

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
}

/** How to change something: the file to edit and, where there is one, the command. Folded, never a switch. */
function HowToChange({ change, about }: { change: Change; about: string }) {
  return (
    <details className={s.fold}>
      <summary>{change.label}</summary>
      <p>{change.sentence}</p>
      {change.file ? (
        <p>
          File: <code>{change.file}</code>
        </p>
      ) : null}
      {change.command ? (
        <CommandBox command={change.command} label={`command: ${change.label}, ${about}`} />
      ) : null}
    </details>
  );
}

function LookItem({ look }: { look: Look }) {
  return (
    <li>
      <p className={s.name}>{look.sentence}</p>
      {look.detail ? <p>{look.detail}</p> : null}
      {look.at ? <p className={s.quiet}>Expected to change {formatDateTime(look.at)}.</p> : null}
      {look.run_id === null ? null : (
        <p>
          <RunLink id={look.run_id}>Run {look.run_id}</RunLink>
        </p>
      )}
      <HowToChange change={look.change} about={look.sentence} />
    </li>
  );
}

function NeedsALook({ looks }: { looks: List<Look> }) {
  return (
    <Card title="Needs a look" aria-label="Needs a look">
      {looks.total === 0 ? (
        <p className={s.quiet}>Nothing in the setup needs a look.</p>
      ) : (
        <ul className={s.rows}>
          {looks.items.map((look) => (
            <LookItem key={`${look.code}:${look.sentence}`} look={look} />
          ))}
        </ul>
      )}
      <More list={looks} />
      <p className={s.quiet}>
        What waits for your decision is on{" "}
        <Anchor component={Link} to={"/" as never} fz="inherit">
          Needs you
        </Anchor>
        .
      </p>
    </Card>
  );
}

const count = (value: number | null) => (value === null ? NOT_KNOWN : String(value));

function RoleCard({ role }: { role: Role }) {
  const title = `${role.role.sentence}, ${role.policy} policy`;
  const inUse = role.substitute_in_use;
  const limits = role.limits;
  const facts: [string, React.ReactNode][] = [
    [
      "Agent",
      role.agent ? (
        <>
          {role.agent.id}, version {role.agent.version}. {role.agent.origin.sentence}
          {role.agent.responsibilities ? ` ${role.agent.responsibilities}` : null}
        </>
      ) : (
        (role.agent_note ?? "No named agent.")
      ),
    ],
    ...(role.agent
      ? ([
          [
            "Instructions",
            <>
              {role.agent.definition ? <code>{role.agent.definition}</code> : NOT_KNOWN}. Changed by
              whoever edits your configuration: a new version, pinned by its hash. No separate
              approval is recorded.
            </>,
          ],
        ] as [string, React.ReactNode][])
      : []),
    [
      "Provider",
      role.provider.id === role.provider.adapter
        ? role.provider.id
        : `${role.provider.id} (${role.provider.adapter})`,
    ],
    ["Model", role.model ?? NOT_KNOWN],
    [
      "Substitutes",
      role.substitutes.total === 0
        ? "None"
        : role.substitutes.items
            .map((sub) =>
              [`${sub.provider} (${sub.model ?? `model ${NOT_KNOWN}`}).`, sub.tools]
                .filter(Boolean)
                .join(" "),
            )
            .join(" "),
    ],
    ["Tools", role.tools.sentence],
    [
      "Write access",
      role.write_paths.length
        ? `${role.writes.sentence.replace(/\.$/, "")}: ${role.write_paths.join(", ")}`
        : role.writes.sentence,
    ],
    ["Network", role.network ?? NOT_KNOWN],
    [
      "Limits",
      [
        `${durationText(limits.timeout_seconds)} per call`,
        `tries per call: ${count(limits.attempts)}`,
        limits.repairs_after_checks === null
          ? null
          : `repairs after failed checks: ${limits.repairs_after_checks}`,
        limits.repairs_after_review === null
          ? null
          : `repairs after review: ${limits.repairs_after_review}`,
      ]
        .filter(Boolean)
        .join("; "),
    ],
  ];
  return (
    <Card
      title={title}
      aria-label={title}
      description={`Used by ${role.projects.join(", ") || "no project"}`}
      actions={inUse ? <StatusPill status="Substitute in use" tone="warn" /> : null}
    >
      {inUse ? (
        <p>
          {inUse.provider} stands in for {inUse.instead_of} since {timeText(inUse.since)}:{" "}
          {inUse.reason.sentence} <RunLink id={inUse.run_id}>Run {inUse.run_id}</RunLink>
        </p>
      ) : null}
      <dl className={s.facts}>
        {facts.map(([label, value]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      <p className={s.quiet}>
        Set in <code>{role.file}</code>
      </p>
      <HowToChange change={role.change} about={title} />
    </Card>
  );
}

function limitText(limit: Limit): string {
  if (limit.value === null) return "Not set";
  return limit.unit === "usd" ? dollars(limit.value) : String(limit.value);
}

function Roles({ roles, limits }: { roles: List<Role>; limits: List<Limit> }) {
  return (
    <>
      {roles.total === 0 ? (
        <EmptyState compact title="No roles are recorded yet" />
      ) : (
        <div className={s.cards}>
          {roles.items.map((role) => (
            <RoleCard key={`${role.policy}:${role.role.code}`} role={role} />
          ))}
        </div>
      )}
      <More list={roles} />
      <Card title="Limits for every run" aria-label="Limits for every run">
        {limits.total === 0 ? (
          <p className={s.quiet}>No limits are recorded.</p>
        ) : (
          <ul className={s.rows}>
            {limits.items.map((limit) => (
              <li key={limit.code}>
                <p className={s.name}>
                  {limit.label}: {limitText(limit)}
                </p>
                <p>{limit.sentence}</p>
                <p className={s.quiet}>
                  <code>{limit.key}</code> in <code>{limit.file}</code>
                </p>
              </li>
            ))}
          </ul>
        )}
        <More list={limits} />
        <p className={s.quiet}>
          What was spent is on{" "}
          <Anchor component={Link} to={"/cost" as never} fz="inherit">
            Cost
          </Anchor>
          .
        </p>
      </Card>
    </>
  );
}

function Answer({ action }: { action: Action }) {
  return (
    <>
      <p className={action.locked ? s.locked : s.name}>
        {action.locked ? <IconLock size={16} stroke={1.6} aria-hidden /> : null}
        {action.answer.sentence}
      </p>
      {action.condition ? <p>{action.condition}</p> : null}
    </>
  );
}

function Actions({ actions, precedence }: { actions: List<Action>; precedence: List<string> }) {
  if (actions.total === 0) return <EmptyState compact title="No actions are recorded yet" />;
  return (
    <>
      {precedence.total ? (
        <Card title="When two settings disagree" aria-label="When two settings disagree">
          <ol className={s.order}>
            {precedence.items.map((sentence) => (
              <li key={sentence}>{sentence}</li>
            ))}
          </ol>
        </Card>
      ) : null}
      <Card aria-label="What may be done without asking">
        <table className={s.table}>
          <caption className={s.caption}>What may be done without asking</caption>
          <thead>
            <tr>
              <th scope="col">Action</th>
              <th scope="col">Answer</th>
              <th scope="col">Why</th>
            </tr>
          </thead>
          <tbody>
            {actions.items.map((action) => (
              <tr key={action.code}>
                <th scope="row">{action.action}</th>
                <td>
                  <Answer action={action} />
                </td>
                <td>
                  <p>{action.why}</p>
                  {action.wins ? <p>{action.wins}</p> : null}
                  <p className={s.quiet}>
                    {action.decided_by.kind.sentence}
                    {action.decided_by.key ? (
                      <>
                        : <code>{action.decided_by.key}</code> in{" "}
                        <code>{action.decided_by.file}</code>
                      </>
                    ) : null}
                  </p>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        <More list={actions} />
      </Card>
    </>
  );
}

function RuleItem({ rule }: { rule: Rule }) {
  const name = rule.text ?? `Written guidance in ${rule.written_in ?? NOT_KNOWN}`;
  return (
    <li aria-label={name}>
      <p className={s.name}>{name}</p>
      <StatusPill
        status={rule.enforced ? "Enforced by a check" : "Advice to agents, can be ignored"}
        tone={rule.enforced ? "good" : "neutral"}
      />
      {rule.text === null ? (
        <p>Its sentences are not known one by one: free text is not read as separate rules.</p>
      ) : null}
      <p className={s.quiet}>
        Applies to: {rule.scope}. From:{" "}
        {rule.written_in ? <code>{rule.written_in}</code> : "the Factory itself"}
      </p>
      <HowToChange change={rule.change} about={name} />
    </li>
  );
}

function Rules({ rules }: { rules: List<Rule> }) {
  if (rules.total === 0) return <EmptyState compact title="No rules are recorded yet" />;
  return (
    <Card aria-label="Rules">
      <p>
        To add a rule, edit a file. A policy file adds a check only for the settings it knows. A
        sentence in a guidance file is advice to a model and changes no command, check or write
        access.
      </p>
      <ul className={s.rows}>
        {rules.items.map((rule) => (
          <RuleItem key={rule.code} rule={rule} />
        ))}
      </ul>
      <More list={rules} />
    </Card>
  );
}

export function Team() {
  // The section is part of the address, so another page can link straight to it.
  const asked = (useSearch({ strict: false }) as { section?: string }).section;
  const section: Section = SECTIONS.find((name) => name === asked) ?? "roles";
  const navigate = useNavigate();
  const setSection = (name: Section) =>
    void navigate({ to: "/team" as never, search: { section: name } as never, replace: true });
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "team"],
    queryFn: ({ signal }) => readFactory<TeamData>("team", signal),
    refetchInterval: EVERY,
  });
  const team = data?.data;
  return (
    <Page title="Team and rules" sub="Who does what here, and what may they do without asking you?">
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <LoadError error={error} what="team and rules" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the team and rules" /> : null}
      {team ? (
        <>
          {team.configuration.state.code === "current" ? null : (
            <Callout tone="warn" title={team.configuration.state.sentence} role="status" />
          )}
          <NeedsALook looks={team.looks} />
          <CountTabs<Section>
            label="Sections"
            value={section}
            onChange={setSection}
            variant="segment"
            items={[
              { value: "roles", label: "Roles", count: team.roles.total },
              { value: "actions", label: "Without asking", count: team.actions.total },
              { value: "rules", label: "Rules", count: team.rules.total },
            ]}
          />
          {section === "roles" ? (
            <>
              <h2 className={s.heading}>
                {team.roles.total === 1 ? "1 role" : `${team.roles.total} roles`}
              </h2>
              <p className={s.quiet}>{team.policies_sentence}</p>
              <Roles roles={team.roles} limits={team.limits} />
            </>
          ) : null}
          {section === "actions" ? (
            <Actions actions={team.actions} precedence={team.precedence} />
          ) : null}
          {section === "rules" ? <Rules rules={team.rules} /> : null}
        </>
      ) : null}
      {data ? (
        <p className={s.quiet}>
          Read {formatDateTime(data.readAt)}
          {team?.configuration.file ? ` from ${team.configuration.file} and its policy files` : ""}.
          A worker already running keeps the limits it started with.
        </p>
      ) : null}
    </Page>
  );
}
