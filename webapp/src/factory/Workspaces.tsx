import { Anchor } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState } from "@/components/primitives";
import { formatDateTime } from "@/lib/format";
import { type Money, readFactory } from "./api";
import {
  CommandBox,
  dollars,
  NOT_KNOWN,
  OptionList,
  PageLoadError,
  pageEvery,
  timeText,
  words,
} from "./common";
import s from "./workspaces.module.css";
import type {
  Counts,
  List,
  Reach,
  Space,
  Workspace,
  Workspaces as WorkspacesData,
} from "./workspaces.types";

const many = (count: number, one: string) => `${count} ${one}${count === 1 ? "" : "s"}`;

const count = (value: number | null) => (value === null ? NOT_KNOWN : String(value));

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
}

/** Today's amount for one workspace: the known part, and said so when calls have no price. */
const todayText = (money: Money) => {
  if (money.usd === null) return `cost today ${NOT_KNOWN}`;
  return `${dollars(money.usd)} ${money.calls_without_cost ? "known " : ""}today`;
};

function Figure({ label, value, mark }: { label: string; value: string; mark?: boolean }) {
  return (
    <div className={s.figure}>
      <dt>{label}</dt>
      <dd data-mark={mark || undefined}>{value}</dd>
    </div>
  );
}

function SpaceRow({ space }: { space: Space }) {
  return (
    <li className={s.space} aria-label={space.name}>
      <div className={s.grow}>
        <h4>{space.name}</h4>
        <code className={s.small}>{space.folder}</code>
        {space.folder_state.code === "ready" ? null : (
          <p className={s.warn}>{space.folder_state.sentence}</p>
        )}
        {space.sign_in.source === "refused" ? (
          <p className={s.warn}>{space.sign_in.message}</p>
        ) : null}
      </div>
      <dl className={s.figures}>
        <Figure label="Running" value={count(space.runs_moving)} />
        <Figure
          label="Waiting on you"
          value={count(space.decisions_waiting)}
          mark={!!space.decisions_waiting}
        />
        <Figure label="Today, known" value={dollars(space.spend_today.usd)} />
      </dl>
    </li>
  );
}

function WorkspaceItem({ workspace }: { workspace: Workspace }) {
  const { spaces, connections } = workspace;
  return (
    <li className={s.workspace} aria-label={workspace.name}>
      <div className={s.head}>
        <span className={s.mark} aria-hidden>
          {workspace.name.slice(0, 2).toUpperCase()}
        </span>
        <div className={s.grow}>
          <h3>{workspace.name}</h3>
          <p className={s.small}>
            {[
              workspace.client === null ? "Your own work" : `Client: ${workspace.client}`,
              many(spaces.total, "space"),
              todayText(workspace.spend_today),
            ].join(" · ")}
          </p>
        </div>
      </div>
      {spaces.total === 0 ? <p className={s.quiet}>No spaces yet.</p> : null}
      <ul className={s.list} aria-label={`Spaces of ${workspace.name}`}>
        {spaces.items.map((space) => (
          <SpaceRow key={space.name} space={space} />
        ))}
      </ul>
      <More list={spaces} />
      {connections.total ? (
        <div className={s.panel}>
          <p className={s.small}>How these spaces connect</p>
          <ul className={s.list} aria-label={`Connections in ${workspace.name}`}>
            {connections.items.map((link) => (
              <li key={`${link.from}>${link.to}`} className={s.link}>
                <p>
                  <strong>{link.from}</strong> uses <strong>{link.to}</strong>: {link.reason}
                </p>
                <p className={s.small}>
                  {link.shares_memory ? "Memory shared" : "Memory not shared"} ·{" "}
                  {link.shares_sign_in ? "sign-in shared" : "sign-in not shared by this connection"}
                </p>
                <details className={s.fold}>
                  <summary>Disconnect</summary>
                  <CommandBox
                    command={link.disconnect.command}
                    label={`command: disconnect ${link.from} from ${link.to}`}
                  />
                </details>
              </li>
            ))}
          </ul>
          <More list={connections} />
        </div>
      ) : null}
    </li>
  );
}

/** One line of what is or is not separate. A code this page does not know is shown as its own words. */
const SEPARATION = {
  code: {
    confined_runs_only: [
      "apart",
      "Code: a registered run needs a confined worker, and workspaces share no folder or Git storage",
    ],
    not_required: ["shared", "Code: a local run can read other files on this machine"],
  },
  memory: {
    by_connection: ["apart", "Memory: shared only over a connection you switch on"],
  },
  sign_ins: {
    by_space_or_explicit_connection: [
      "apart",
      "Sign-ins: chosen for each space, shared only where you say",
    ],
    one_account_per_provider_shared_by_all: [
      "shared",
      "One sign-in for each provider, for every space",
    ],
  },
  cost: {
    counted_per_space_account_shared: ["apart", "Cost: counted for each space"],
  },
  rules: {
    not_inherited_from_workspace: ["planned", "Rules handed down by the workspace"],
  },
} as const;

type Kind = "apart" | "shared" | "planned";

/** The sign-ins that more than one space uses, each set named once. */
function sharedSignIns(workspaces: Workspace[]): string[] {
  const sets = workspaces.flatMap((workspace) =>
    workspace.spaces.items
      .filter((space) => space.sign_in.also_used_by.length)
      .map((space) =>
        [`${workspace.name}/${space.name}`, ...space.sign_in.also_used_by].sort().join(" and "),
      ),
  );
  return [...new Set(sets)];
}

function Boundaries({ data }: { data: WorkspacesData }) {
  const lines: Record<Kind, string[]> = { apart: [], shared: [], planned: [] };
  for (const key of Object.keys(SEPARATION) as (keyof typeof SEPARATION)[]) {
    const code = data.separation[key];
    const known = (SEPARATION[key] as Record<string, readonly [Kind, string]>)[code];
    if (known) lines[known[0]].push(known[1]);
    else lines.shared.push(`${words(key)}: ${words(code)}`);
  }
  for (const set of sharedSignIns(data.workspaces.items)) {
    lines.shared.push(`${set} use the same provider sign-ins: a provider pause stops them all`);
  }
  lines.shared.push("Previews and release checks run on this machine");
  lines.planned.push("One limit for a whole workspace");
  const groups: [Kind, string][] = [
    ["apart", "Kept apart today"],
    ["shared", "Shared today"],
    ["planned", "Planned"],
  ];
  return (
    <div className={s.boundaries}>
      {groups.map(([kind, title]) => (
        <div key={kind} className={s.panel}>
          <h3 className={s.over}>{title}</h3>
          <ul className={s.points} data-kind={kind} aria-label={title}>
            {lines[kind].map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        </div>
      ))}
    </div>
  );
}

function PausedSignIns({ paused }: { paused: WorkspacesData["paused"] }) {
  if (paused.total === 0) return null;
  return (
    <div className={s.panel}>
      <h3 className={s.over}>Paused sign-ins</h3>
      <ul className={s.list} aria-label="Paused sign-ins">
        {paused.items.map((one) => (
          <li key={one.name}>
            <p>
              <strong>{one.name}</strong> {one.sentence}
            </p>
            <p className={s.small}>Tries again: {timeText(one.retry_at)}</p>
          </li>
        ))}
      </ul>
      <More list={paused} />
    </div>
  );
}

/** What waits on you in every workspace and outside them; null when any part is not known. */
function waiting(data: WorkspacesData): number | null {
  const { items, total } = data.workspaces;
  if (items.length !== total) return null;
  const parts: Counts[] = [...items, data.unassigned];
  return parts.reduce<number | null>(
    (sum, part) =>
      sum === null || part.decisions_waiting === null ? null : sum + part.decisions_waiting,
    0,
  );
}

function Overview({ data }: { data: WorkspacesData }) {
  const { workspaces, unassigned } = data;
  const all = waiting(data);
  const spent = [...workspaces.items, unassigned].map((part) => part.spend_today);
  const without = spent.reduce((n, money) => n + money.calls_without_cost, 0);
  const calls = spent.reduce((n, money) => n + money.calls_with_cost, without);
  const outside = unassigned.runs_moving !== 0 || unassigned.decisions_waiting !== 0;
  return (
    <Card title="Your workspaces" aria-label="Your workspaces">
      <p className={s.waiting}>
        {all === null
          ? `How many items wait on you is ${NOT_KNOWN}.`
          : `${many(all, "item")} ${all === 1 ? "waits" : "wait"} on you across all of them.`}{" "}
        <Anchor component={Link} to={"/" as never} fz="inherit">
          Open Needs you
        </Anchor>
      </p>
      {workspaces.total === 0 ? (
        <EmptyState compact title="No workspaces are recorded yet" />
      ) : null}
      <ul className={s.workspaces} aria-label="Workspaces">
        {workspaces.items.map((workspace) => (
          <WorkspaceItem key={workspace.name} workspace={workspace} />
        ))}
      </ul>
      <More list={workspaces} />
      {outside || unassigned.spend_today.usd !== 0 ? (
        <p className={s.small}>
          Not tied to any space: {count(unassigned.runs_moving)} running,{" "}
          {count(unassigned.decisions_waiting)} waiting on you, {todayText(unassigned.spend_today)}.
        </p>
      ) : null}
      {without ? (
        <p className={s.small}>
          Costs are the known part: {without} of {calls} calls today have no cost.
        </p>
      ) : null}
      <Boundaries data={data} />
      <PausedSignIns paused={data.paused} />
    </Card>
  );
}

function ReachItem({ reach }: { reach: Reach }) {
  const users = reach.used_by.join(" and ");
  const plural = reach.used_by.length > 1;
  const affected =
    reach.affected === null
      ? `Whether ${users} ${plural ? "are" : "is"} affected: ${NOT_KNOWN}.`
      : `${users} ${plural ? "are" : "is"} ${reach.affected ? "" : "not "}affected.`;
  return (
    <li className={s.panel}>
      <h3 className={s.title}>{reach.title}</h3>
      <p className={s.small}>
        {users} {plural ? "use" : "uses"} {reach.changed} ({reach.workspace}).
      </p>
      {reach.detail ? <p className={s.small}>{reach.detail}</p> : null}
      <p className={reach.affected === false ? s.small : s.warn}>{affected}</p>
      <p>
        {reach.kind === "incident" ? (
          <Anchor component={Link} to={"/production" as never} fz="inherit">
            {reach.incident === null ? "Open the incident" : `Open incident ${reach.incident}`}
          </Anchor>
        ) : (
          <Anchor component={Link} to={"/" as never} fz="inherit">
            Decide on Needs you
          </Anchor>
        )}
      </p>
    </li>
  );
}

function Reaches({ reaches }: { reaches: WorkspacesData["reaches"] }) {
  return (
    <Card title="Changes that reach another space" aria-label="Changes that reach another space">
      {reaches === null ? (
        <p className={s.quiet}>Which changes reach another space is {NOT_KNOWN}.</p>
      ) : reaches.total === 0 ? (
        <p className={s.quiet}>Nothing open on one space is used by another.</p>
      ) : (
        <ul className={s.stack}>
          {reaches.items.map((reach) => (
            <ReachItem key={`${reach.workspace}/${reach.changed}/${reach.title}`} reach={reach} />
          ))}
        </ul>
      )}
      {reaches ? <More list={reaches} /> : null}
    </Card>
  );
}

function Commands({ data }: { data: WorkspacesData }) {
  return (
    <>
      <Card
        title="Add a space or a workspace"
        description="This page changes nothing. Copy a command and run it in a terminal."
        aria-label="Add a space or a workspace"
      >
        <OptionList options={data.add} about="adding" />
        <p className={s.small}>
          Set FOLDER, WORKSPACE and CLIENT in your shell before you paste. A new space may need its
          own sign-in choice before a run starts.
        </p>
      </Card>
      <Card title="Change a space" aria-label="Change a space">
        <ul className={s.stack}>
          {data.change.map((change) => (
            <li key={change.code}>
              <details className={s.fold}>
                <summary>{change.label}</summary>
                <p>{change.sentence}</p>
                <CommandBox command={change.command} label={`command: ${change.label}`} />
              </details>
            </li>
          ))}
        </ul>
        <p className={s.small}>
          SPACE and USES are written as workspace/space. Set them, FOLDER and REASON before you
          paste.
        </p>
      </Card>
    </>
  );
}

export function Workspaces() {
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "workspaces"],
    queryFn: ({ signal }) => readFactory<WorkspacesData>("workspaces", signal),
    refetchInterval: pageEvery,
  });
  const view = data?.data;
  const spaces = view?.workspaces.items.reduce((n, workspace) => n + workspace.spaces.total, 0);
  const complete = view && view.workspaces.items.length === view.workspaces.total;
  const about =
    "A workspace is one client or your own work; a space is one project inside it. Spaces of one workspace can be connected.";
  return (
    <Page
      title="Workspaces"
      width="full"
      sub={
        view && complete
          ? `${many(view.workspaces.total, "workspace")}, ${many(spaces ?? 0, "space")}. ${about}`
          : about
      }
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <PageLoadError error={error} what="workspaces" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the workspaces" /> : null}
      {view ? (
        <div className={s.columns}>
          <div className={s.column}>
            <Overview data={view} />
          </div>
          <div className={s.column}>
            <Commands data={view} />
            <Reaches reaches={view.reaches} />
          </div>
        </div>
      ) : null}
      {data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}.</p> : null}
    </Page>
  );
}
