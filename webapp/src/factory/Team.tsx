import { Anchor } from "@mantine/core";
import { IconLock, IconRobot } from "@tabler/icons-react";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { type ReactNode, useEffect, useRef } from "react";
import { Chip } from "@/components/controls";
import { CountTabs } from "@/components/desk/CountTabs";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime } from "@/lib/format";
import { readFactory } from "./api";
import {
  CommandBox,
  dollars,
  durationText,
  NOT_KNOWN,
  PageLoadError,
  pageEvery,
  RunLink,
  timeText,
} from "./common";
import s from "./team.module.css";
import type { Action, Change, Limit, List, Look, Role, Rule, Team as TeamData } from "./team.types";

/** What the page shows one at a time. Any other value in the address, such as `actions`, opens the first. */
const SECTIONS = ["team", "rules", "role"] as const;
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
    <li className={s.look}>
      <p className={s.name}>{look.sentence}</p>
      {look.detail ? <p className={s.small}>{look.detail}</p> : null}
      {look.at ? <p className={s.small}>Expected to change {formatDateTime(look.at)}.</p> : null}
      <div className={s.foot}>
        {look.run_id === null ? null : (
          <p>
            <RunLink id={look.run_id}>Run {look.run_id}</RunLink>
          </p>
        )}
        <HowToChange change={look.change} about={look.sentence} />
      </div>
    </li>
  );
}

function NeedsALook({ looks }: { looks: List<Look> }) {
  return (
    <Card title="Needs a look" aria-label="Needs a look">
      {looks.total === 0 ? (
        <p className={s.quiet}>Nothing in the setup needs a look.</p>
      ) : (
        <ul className={s.looks}>
          {looks.items.map((look) => (
            <LookItem key={`${look.code}:${look.sentence}`} look={look} />
          ))}
        </ul>
      )}
      <More list={looks} />
      <p className={s.note}>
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

/** Names one role in the page's address; a role appears once in each policy. */
const keyOf = (role: Role) => `${role.policy}:${role.role.code}`;

const titleOf = (role: Role) => `${role.role.sentence}, ${role.policy} policy`;

const modelOf = (model: string | null) => model ?? NOT_KNOWN;

/** The roles of each policy: who does each one, and whether a substitute stands in. */
function Roster({ roles, policies }: { roles: List<Role>; policies: string }) {
  const groups = [...new Set(roles.items.map((role) => role.policy))];
  const total = roles.total === 1 ? "1 role" : `${roles.total} roles`;
  return (
    <Card title={total} description={policies} aria-label="Team">
      {roles.total === 0 ? <EmptyState compact title="No roles are recorded yet" /> : null}
      {groups.map((policy) => {
        const members = roles.items.filter((role) => role.policy === policy);
        const projects = [...new Set(members.flatMap((role) => role.projects))];
        return (
          <div key={policy} className={s.group}>
            <h3 className={s.over}>
              {policy} policy · {projects.join(", ") || "no project"}
            </h3>
            <ul className={s.rows}>
              {members.map((role) => (
                <Member key={keyOf(role)} role={role} />
              ))}
            </ul>
          </div>
        );
      })}
      <More list={roles} />
    </Card>
  );
}

function Member({ role }: { role: Role }) {
  const inUse = role.substitute_in_use;
  return (
    <li className={s.member}>
      <span className={s.icon} aria-hidden>
        <IconRobot size={16} stroke={1.5} />
      </span>
      <div className={s.grow}>
        <p>
          <Anchor
            component={Link}
            to={"/team" as never}
            search={{ section: "role", role: keyOf(role) } as never}
            fz="inherit"
            fw={600}
            aria-label={titleOf(role)}
          >
            {role.role.sentence}
          </Anchor>{" "}
          · {role.agent?.id ?? "no named agent"} · {role.provider.id}
        </p>
        <p className={s.small}>
          {inUse ? (
            <>
              {inUse.provider} stands in for {inUse.instead_of} on{" "}
              <RunLink id={inUse.run_id}>run {inUse.run_id}</RunLink>
            </>
          ) : (
            `Model ${modelOf(role.model)} · ${role.writes.sentence}`
          )}
        </p>
      </div>
      {inUse ? <StatusPill status="Substitute in use" tone="warn" /> : null}
    </li>
  );
}

function limitText(limit: Limit): string {
  if (limit.value === null) return "Not set";
  return limit.unit === "usd" ? dollars(limit.value) : String(limit.value);
}

function Limits({ limits }: { limits: List<Limit> }) {
  return (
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
              <p className={s.small}>{limit.sentence}</p>
              <p className={s.small}>
                <code>{limit.key}</code> in <code>{limit.file}</code>
              </p>
            </li>
          ))}
        </ul>
      )}
      <More list={limits} />
      <p className={s.note}>
        What was spent is on{" "}
        <Anchor component={Link} to={"/cost" as never} fz="inherit">
          Cost
        </Anchor>
        .
      </p>
    </Card>
  );
}

/** "Agents ask you before 9 of 13 actions", of the actions with a known answer; null when not all were sent. */
function asksText(actions: List<Action>): string | null {
  if (actions.total === 0 || actions.total !== actions.items.length) return null;
  const done = actions.items.filter(
    (action) => !["not_done", "by_policy"].includes(action.answer.code),
  );
  const asks = done.filter((action) => action.answer.code !== "no_ask");
  return `Agents ask you before ${asks.length} of ${done.length} actions`;
}

const TONES: Record<string, string> = {
  asks_when: "warn",
  no_ask: "good",
  by_policy: "none",
  not_done: "none",
};

function Answer({ action }: { action: Action }) {
  return (
    <span className={s.answer} data-tone={action.locked ? "locked" : TONES[action.answer.code]}>
      {action.locked ? <IconLock size={12} stroke={1.6} aria-hidden /> : null}
      {action.answer.sentence}
    </span>
  );
}

function Actions({ actions }: { actions: List<Action> }) {
  return (
    <Card
      title="What agents may do alone"
      description={asksText(actions)}
      aria-label="What agents may do alone"
    >
      {actions.total === 0 ? <EmptyState compact title="No actions are recorded yet" /> : null}
      <ul className={s.rows}>
        {actions.items.map((action) => (
          <li key={action.code} aria-label={action.action}>
            <div className={s.asked}>
              <h3>{action.action}</h3>
              <Answer action={action} />
            </div>
            {action.condition ? <p>{action.condition}</p> : null}
            <p className={s.small}>
              {action.why} {action.decided_by.kind.sentence}
              {action.decided_by.key ? (
                <>
                  : <code>{action.decided_by.key}</code>
                  {action.decided_by.file ? (
                    <>
                      {" "}
                      in <code>{action.decided_by.file}</code>
                    </>
                  ) : null}
                </>
              ) : null}
            </p>
            {action.wins ? <p className={s.small}>{action.wins}</p> : null}
          </li>
        ))}
      </ul>
      <More list={actions} />
    </Card>
  );
}

function TeamSection({ team, toActions }: { team: TeamData; toActions: boolean }) {
  // A link about what agents may do alone lands on that card, which a narrow screen puts far down.
  const actions = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (toActions) actions.current?.scrollIntoView?.({ block: "nearest" });
  }, [toActions]);
  return (
    <div className={`${s.columns} ${s.wideRight}`}>
      <div className={s.column}>
        <Roster roles={team.roles} policies={team.policies_sentence} />
        <Limits limits={team.limits} />
        {team.precedence.total ? (
          <Card title="When two settings disagree" aria-label="When two settings disagree">
            <ol className={s.order}>
              {team.precedence.items.map((sentence) => (
                <li key={sentence}>{sentence}</li>
              ))}
            </ol>
            <More list={team.precedence} />
          </Card>
        ) : null}
      </div>
      <div className={s.column} ref={actions}>
        <Actions actions={team.actions} />
      </div>
    </div>
  );
}

function RuleItem({ rule }: { rule: Rule }) {
  const name = rule.text ?? `Written guidance in ${rule.written_in ?? NOT_KNOWN}`;
  return (
    <li className={s.rule} aria-label={name}>
      <h3>{name}</h3>
      <StatusPill
        status={rule.enforced ? "Enforced by a check" : "Advice to agents, can be ignored"}
        tone={rule.enforced ? "info" : "warn"}
      />
      {rule.text === null ? (
        <p className={s.small}>
          Its sentences are not known one by one: free text is not read as separate rules.
        </p>
      ) : null}
      <p className={s.small}>
        {rule.scope} · from{" "}
        {rule.written_in ? <code>{rule.written_in}</code> : "the Factory itself"}
      </p>
      <div className={s.foot}>
        <HowToChange change={rule.change} about={name} />
      </div>
    </li>
  );
}

const SHOWN = { enforced: "Enforced", advice: "Advice" } as const;

function Rules({
  rules,
  show,
  onShow,
}: {
  rules: List<Rule>;
  show: keyof typeof SHOWN | undefined;
  onShow: (show: keyof typeof SHOWN | undefined) => void;
}) {
  const kindOf = (rule: Rule) => (rule.enforced ? "enforced" : "advice");
  const shown = rules.items.filter((rule) => show === undefined || kindOf(rule) === show);
  return (
    <Card title="Rules" aria-label="Rules">
      {rules.total === 0 ? (
        <EmptyState compact title="No rules are recorded yet" />
      ) : (
        <>
          <fieldset className={s.chips}>
            <legend className={s.hidden}>Which rules</legend>
            <Chip active={show === undefined} count={rules.total} onClick={() => onShow(undefined)}>
              All
            </Chip>
            {(Object.keys(SHOWN) as (keyof typeof SHOWN)[]).map((kind) => (
              <Chip
                key={kind}
                active={show === kind}
                count={rules.items.filter((rule) => kindOf(rule) === kind).length}
                onClick={() => onShow(kind)}
              >
                {SHOWN[kind]}
              </Chip>
            ))}
          </fieldset>
          {shown.length === 0 ? <p className={s.quiet}>No listed rule is of this kind.</p> : null}
          <ul className={s.grid}>
            {shown.map((rule) => (
              <RuleItem key={rule.code} rule={rule} />
            ))}
          </ul>
          <More list={rules} />
          <p className={s.note}>
            To add a rule, edit a file. A policy file adds a check only for the settings it knows. A
            sentence in a guidance file is advice to a model and changes no command, check or write
            access.
          </p>
        </>
      )}
    </Card>
  );
}

function Facts({ facts }: { facts: [string, ReactNode][] }) {
  return (
    <dl className={s.facts}>
      {facts.map(([label, value]) => (
        <div key={label}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

function RoleSection({
  roles,
  asked,
  onChoose,
}: {
  roles: List<Role>;
  asked: string | undefined;
  onChoose: (role: string) => void;
}) {
  const role = roles.items.find((one) => keyOf(one) === asked) ?? roles.items[0];
  if (!role) return <EmptyState compact title="No roles are recorded yet" />;
  const title = titleOf(role);
  const inUse = role.substitute_in_use;
  const agent = role.agent;
  const limits = role.limits;
  return (
    <>
      <fieldset className={s.chips}>
        <legend className={s.hidden}>Which role</legend>
        {roles.items.map((one) => (
          <Chip key={keyOf(one)} active={one === role} onClick={() => onChoose(keyOf(one))}>
            {one.role.sentence} · {one.policy}
          </Chip>
        ))}
      </fieldset>
      <More list={roles} />
      <div className={s.columns}>
        <div className={s.column}>
          <Card
            title={`Role · ${role.role.sentence}`}
            description={`${role.policy} policy · used by ${role.projects.join(", ") || "no project"}`}
            actions={inUse ? <StatusPill status="Substitute in use" tone="warn" /> : null}
            aria-label={title}
          >
            {inUse ? (
              <p className={s.panel}>
                {inUse.provider} stands in for {inUse.instead_of} since {timeText(inUse.since)}:{" "}
                {inUse.reason.sentence} <RunLink id={inUse.run_id}>Run {inUse.run_id}</RunLink>
              </p>
            ) : null}
            <Facts
              facts={[
                [
                  "Provider",
                  role.provider.id === role.provider.adapter
                    ? role.provider.id
                    : `${role.provider.id} (${role.provider.adapter})`,
                ],
                ["Model", modelOf(role.model)],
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
                ["Set in", <code key="file">{role.file}</code>],
              ]}
            />
            <HowToChange change={role.change} about={title} />
          </Card>
        </div>
        <div className={s.column}>
          <Card
            title="Instructions"
            description={agent ? `${agent.id}, version ${agent.version}` : null}
            aria-label="Instructions"
          >
            {agent ? (
              <Facts
                facts={[
                  [
                    "Text",
                    agent.definition ? <code key="text">{agent.definition}</code> : NOT_KNOWN,
                  ],
                  ["Comes from", agent.origin.sentence],
                  ...(agent.responsibilities
                    ? ([["Does", agent.responsibilities]] as [string, ReactNode][])
                    : []),
                  [
                    "Who may change",
                    "Whoever edits your configuration: a new version, pinned by its hash. No separate approval is recorded.",
                  ],
                ]}
              />
            ) : (
              <p>{role.agent_note ?? "No named agent."}</p>
            )}
          </Card>
          <Card title="What it may touch" aria-label="What it may touch">
            <Facts
              facts={[
                ["Tools", role.tools.sentence],
                [
                  "May write",
                  role.write_paths.length
                    ? `${role.writes.sentence.replace(/\.$/, "")}: ${role.write_paths.join(", ")}`
                    : role.writes.sentence,
                ],
                ["Network", role.network ?? NOT_KNOWN],
              ]}
            />
          </Card>
        </div>
      </div>
    </>
  );
}

export function Team() {
  // The section, the opened role and the kind of rule are part of the address, so a link can go straight there.
  const search = useSearch({ strict: false }) as {
    section?: string;
    role?: string;
    show?: string;
  };
  const section: Section = SECTIONS.find((name) => name === search.section) ?? "team";
  const show = search.show === "enforced" || search.show === "advice" ? search.show : undefined;
  const navigate = useNavigate();
  const open = (next: { section: Section; role?: string; show?: string }) =>
    void navigate({
      to: "/team" as never,
      search: { role: search.role, show, ...next } as never,
      replace: true,
    });
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "team"],
    queryFn: ({ signal }) => readFactory<TeamData>("team", signal),
    refetchInterval: pageEvery,
  });
  const team = data?.data;
  const role = team?.roles.items.find((one) => keyOf(one) === search.role) ?? team?.roles.items[0];
  const asks = team ? asksText(team.actions) : null;
  return (
    <Page
      title="Team and rules"
      width="full"
      sub={
        team && asks
          ? `${team.roles.total === 1 ? "1 role" : `${team.roles.total} roles`}. ${asks}.`
          : "Who does what here, and what may they do without asking you?"
      }
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <PageLoadError error={error} what="team and rules" onRetry={() => void refetch()} />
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
            onChange={(next) => open({ section: next })}
            variant="segment"
            items={[
              { value: "team", label: "Team and trust", count: team.roles.total },
              { value: "rules", label: "Rules", count: team.rules.total },
              { value: "role", label: "Role", count: role?.role.sentence },
            ]}
          />
          {section === "team" ? (
            <TeamSection team={team} toActions={search.section === "actions"} />
          ) : null}
          {section === "rules" ? (
            <Rules
              rules={team.rules}
              show={show}
              onShow={(next) => open({ section, show: next })}
            />
          ) : null}
          {section === "role" ? (
            <RoleSection
              roles={team.roles}
              asked={search.role}
              onChoose={(next) => open({ section, role: next })}
            />
          ) : null}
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
