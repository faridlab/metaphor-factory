import { Anchor } from "@mantine/core";
import { IconLock } from "@tabler/icons-react";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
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
  durationText,
  MayDoAloneLink,
  NOT_KNOWN,
  PageLoadError,
  pageEvery,
  RunLink,
  timeText,
  words,
} from "./common";
import s from "./tools.module.css";
import type {
  AccessRequest,
  Choice,
  Finder,
  HeldOutput,
  List,
  Look,
  PlantedInstruction,
  Recommendation,
  SignIn,
  Tool,
  Tools as ToolsData,
} from "./tools.types";

const SECTIONS = ["signins", "mode", "tools", "held", "requests"] as const;
type Section = (typeof SECTIONS)[number];

const DAY = 86_400_000;

const NOT_RECORDED = "The Factory does not record this yet.";

const NOT_YET = "not yet";

const Unrecorded = () => <p className={s.quiet}>{NOT_RECORDED}</p>;

/** In place of a whole section the program records nothing for. */
const Missing = ({ title, sentence = NOT_RECORDED }: { title: string; sentence?: string }) => (
  <Card title={title} aria-label={title}>
    <p className={s.quiet}>{sentence}</p>
  </Card>
);

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
}

const toNeedsYou = (
  <Anchor component={Link} to={"/" as never} className={s.inbox} fz="inherit">
    Decide on Needs you
  </Anchor>
);

const Recommended = ({ of }: { of: Recommendation }) => (
  <p className={s.good}>
    Recommended: {of.label}. {of.reason}
  </p>
);

/** The ways to answer, as text: the page offers no button for any of them. */
function Choices({ choices, about }: { choices: Choice[]; about: string }) {
  return (
    <ul className={s.choices} aria-label={`Options for ${about}`}>
      {choices.map((choice) => (
        <li key={choice.label} data-recommended={choice.recommended || undefined}>
          <p className={s.name}>
            {choice.label}{" "}
            {choice.recommended ? <StatusPill status="Recommended" tone="good" /> : null}
          </p>
          <p className={s.small}>{choice.sentence}</p>
          {choice.recommended && choice.reason ? (
            <p className={s.good}>Why: {choice.reason}</p>
          ) : null}
        </li>
      ))}
    </ul>
  );
}

function RunRef({
  id,
  tracker,
  issue,
}: {
  id: number | null;
  tracker?: string | null;
  issue?: number | null;
}) {
  const name = tracker && issue !== null && issue !== undefined ? `${tracker} #${issue}` : null;
  if (id === null) return <>{name ?? `run ${NOT_KNOWN}`}</>;
  return <RunLink id={id}>{name ? `Run ${id} · ${name}` : `Run ${id}`}</RunLink>;
}

const finder = (by: Finder) =>
  [by.name ?? `name ${NOT_KNOWN}`, by.role ? by.role : null].filter(Boolean).join(", ");

function NeedsALook({ looks }: { looks: List<Look> }) {
  return (
    <Card
      title="Needs a look"
      aria-label="Needs a look"
      description="Also on Needs you, most urgent first."
    >
      <ul className={s.looks}>
        {looks.items.map((look) => (
          <li key={look.code}>
            <h3>
              <Anchor
                component={Link}
                to={"/tools" as never}
                search={{ section: look.section } as never}
                fz="inherit"
              >
                {look.sentence}
              </Anchor>
            </h3>
            {look.detail ? <p className={s.small}>{look.detail}</p> : null}
            {look.recommended ? <Recommended of={look.recommended} /> : null}
            <p className={s.act}>{toNeedsYou}</p>
          </li>
        ))}
      </ul>
      <More list={looks} />
    </Card>
  );
}

/** What is left of a sign-in's time, in words, and the share of it left for the bar. */
function timeLeft(signIn: SignIn, readAt: string) {
  if (signIn.ends_at === null) return { text: `End ${NOT_KNOWN}`, share: null, soon: false };
  const end = Date.parse(signIn.ends_at);
  const left = end - Date.parse(readAt);
  const soon = left < 2 * DAY;
  const text =
    left <= 0
      ? "Ended"
      : soon
        ? `Ends in ${durationText(left / 1000)}`
        : `${Math.floor(left / DAY)} days left`;
  const whole = signIn.given_at ? end - Date.parse(signIn.given_at) : 0;
  return { text, soon, share: whole > 0 ? Math.min(1, Math.max(0, left / whole)) : null };
}

const scopeOf = (signIn: SignIn) =>
  signIn.project ? `${signIn.project} in ${signIn.workspace}` : `All of ${signIn.workspace}`;

function SignInList({
  signIns,
  readAt,
  chosen,
  onChoose,
}: {
  signIns: List<SignIn>;
  readAt: string;
  chosen: SignIn | undefined;
  onChoose: (id: string) => void;
}) {
  return (
    <Card
      title="Access the Factory uses"
      description={`${
        signIns.items.some((one) => one.ends_at) ? "Each one ends by itself. " : ""
      }A sign-in is given at the service, not on this page.`}
      aria-label="Access the Factory uses"
    >
      {signIns.total === 0 ? <EmptyState compact title="No sign-in is recorded" /> : null}
      <ul className={s.signIns}>
        {signIns.items.map((signIn) => {
          const left = timeLeft(signIn, readAt);
          const last = signIn.recent.items[0];
          return (
            <li key={signIn.id}>
              <button
                type="button"
                aria-pressed={signIn === chosen}
                onClick={() => onChoose(signIn.id)}
              >
                <span className={s.grow}>
                  <span className={s.name}>{signIn.service}</span>
                  {signIn.paused ? <span className={s.warn}>Paused</span> : null}
                  <span className={s.small}>
                    {[
                      scopeOf(signIn),
                      last
                        ? `${last.sentence}, ${formatDateTime(last.at)}`
                        : // Said only when it is the row's one unknown; the end has its own note.
                          signIn.ends_at && `last use ${NOT_KNOWN}`,
                    ]
                      .filter(Boolean)
                      .join(" · ")}
                  </span>
                </span>
                <span className={s.left}>
                  <span className={left.soon ? s.warn : s.small}>{left.text}</span>
                  {left.share === null ? null : (
                    <span className={s.track} data-soon={left.soon || undefined} aria-hidden>
                      <span style={{ width: `${Math.max(3, left.share * 100)}%` }} />
                    </span>
                  )}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      <More list={signIns} />
    </Card>
  );
}

/** Who gave a sign-in, when, and how often it was used, as far as that is recorded. */
function history({ given_by, given_at, uses }: SignIn) {
  const given =
    given_by || given_at
      ? `Given${given_by ? ` by ${given_by}` : ""}${given_at ? `, ${timeText(given_at)}` : ""}`
      : null;
  const used = uses === null ? null : `${given ? "used" : "Used"} ${uses} times`;
  return (
    [given, used].filter(Boolean).join(" · ") ||
    "Who gave it, when, and how often it was used are not recorded yet."
  );
}

function SignInDetail({ signIn, readAt }: { signIn: SignIn; readAt: string }) {
  const left = timeLeft(signIn, readAt);
  return (
    <Card
      title={signIn.service}
      description={history(signIn)}
      actions={<StatusPill status={left.text} tone={left.soon ? "warn" : "neutral"} />}
      aria-label={`Sign-in: ${signIn.service}`}
    >
      <p className={s.small}>{signIn.source.sentence}</p>
      {signIn.paused ? (
        <p className={s.warn}>
          {signIn.paused.sentence} Until {timeText(signIn.paused.until)}.
        </p>
      ) : null}
      <p className={s.small}>Ends: {timeText(signIn.ends_at)}</p>
      <div className={s.split}>
        <div>
          <h3 className={s.over}>It may</h3>
          {signIn.may.length === 0 ? <Unrecorded /> : null}
          <ul className={s.plain}>
            {signIn.may.map((one) => (
              <li key={one.action} className={one.allowed ? s.yes : s.no}>
                {one.allowed ? "Yes: " : "No: "}
                {one.action}
              </li>
            ))}
          </ul>
        </div>
        <div>
          <h3 className={s.over}>Used for the work of</h3>
          {signIn.used_by === null ? (
            <p className={s.quiet}>Who it was used for: {NOT_KNOWN}.</p>
          ) : (
            <ul className={s.plain}>
              {signIn.used_by.items.map((use) => (
                <li key={`${use.role} ${use.provider}`} className={s.pair}>
                  <span>
                    {words(use.role)} · {use.provider ?? `provider ${NOT_KNOWN}`}
                  </span>
                  <span>{use.uses === null ? NOT_KNOWN : use.uses}</span>
                </li>
              ))}
            </ul>
          )}
          {signIn.used_by ? <More list={signIn.used_by} /> : null}
        </div>
      </div>
      <h3 className={s.over}>Last used</h3>
      {signIn.recent.total === 0 ? (
        <p className={s.quiet}>No use is recorded.</p>
      ) : (
        <ul className={s.rows}>
          {signIn.recent.items.map((use) => (
            <li key={`${use.at} ${use.sentence}`} className={s.pair}>
              <span>
                <span className={s.small}>{formatDateTime(use.at)}</span> {use.sentence}
              </span>
              {use.run_id === null ? null : (
                <RunRef id={use.run_id} tracker={use.tracker} issue={use.issue} />
              )}
            </li>
          ))}
        </ul>
      )}
      <More list={signIn.recent} />
      {signIn.options.length || signIn.on_end === null ? null : (
        <p className={s.note}>When it ends: {signIn.on_end}</p>
      )}
    </Card>
  );
}

function Ending({ signIn }: { signIn: SignIn }) {
  const title = `${signIn.service}: renew it, or let it end?`;
  return (
    <Card title={title} aria-label={title}>
      <Choices choices={signIn.options} about={signIn.service} />
      {signIn.on_end === null ? null : (
        <p className={s.warn}>
          After {timeText(signIn.ends_at)}: {signIn.on_end}
        </p>
      )}
      <p className={s.act}>{toNeedsYou}</p>
    </Card>
  );
}

function RoleAccessTable({ tools }: { tools: ToolsData }) {
  const { role_access: roles, sign_ins: signIns } = tools;
  if (roles.total === 0) return <Missing title="Who it is used for, by role" />;
  return (
    <Card
      title="Who it is used for, by role"
      description="No agent holds a sign-in: the Factory does the step for the run."
      aria-label="Who it is used for, by role"
    >
      <div className={s.scroll}>
        <table className={`${s.table} ${s.stacks}`}>
          <thead>
            <tr>
              <th scope="col">Role</th>
              {signIns.items.map((signIn) => (
                <th key={signIn.id} scope="col">
                  {signIn.service}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {roles.items.map((row) => (
              <tr key={row.role}>
                <th scope="row">{row.role}</th>
                {signIns.items.map((signIn) => {
                  const cell = row.access.find((one) => one.sign_in === signIn.id);
                  return (
                    <td
                      key={signIn.id}
                      data-label={signIn.service}
                      className={cell?.allowed ? s.yes : s.no}
                    >
                      {cell?.sentence ?? words(NOT_KNOWN)}
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <More list={roles} />
    </Card>
  );
}

function SignInsSection({
  tools,
  readAt,
  asked,
  onChoose,
}: {
  tools: ToolsData;
  readAt: string;
  asked: string | undefined;
  onChoose: (id: string) => void;
}) {
  const chosen = tools.sign_ins.items.find((one) => one.id === asked) ?? tools.sign_ins.items[0];
  return (
    <>
      <div className={s.columns}>
        <div className={s.column}>
          <SignInList
            signIns={tools.sign_ins}
            readAt={readAt}
            chosen={chosen}
            onChoose={onChoose}
          />
          {chosen?.options.length ? <Ending signIn={chosen} /> : null}
        </div>
        {chosen ? <SignInDetail signIn={chosen} readAt={readAt} /> : null}
      </div>
      <RoleAccessTable tools={tools} />
    </>
  );
}

function ModeSection({ tools }: { tools: ToolsData }) {
  const mode = tools.access_mode;
  if (mode === null) {
    return (
      <Missing
        title="How much a build may do without asking"
        sentence="The Factory does not record an access mode yet."
      />
    );
  }
  const current = mode.modes.find((one) => one.code === mode.current);
  return (
    <div className={`${s.columns} ${s.wideRight} ${s.level}`}>
      <Card
        title="How much a build may do without asking"
        description={`Now: ${current?.label ?? NOT_KNOWN}. A change applies to runs that start after it.`}
        aria-label="How much a build may do without asking"
      >
        <ul className={s.modes}>
          {mode.modes.map((one) => (
            <li key={one.code} aria-label={one.label} data-current={one === current || undefined}>
              <div className={s.pair}>
                <p className={s.name}>
                  {one.label}{" "}
                  {one.recommended ? <StatusPill status="Recommended" tone="good" /> : null}{" "}
                  {one === current ? <StatusPill status="In use" tone="info" /> : null}
                </p>
                <span className={s.small}>
                  {one.stops === null
                    ? `stops ${NOT_KNOWN}`
                    : `${one.stops} ${one.stops === 1 ? "stop" : "stops"}`}
                </span>
              </div>
              <p className={s.small}>{one.sentence}</p>
              {one.recommended && one.reason ? <p className={s.good}>Why: {one.reason}</p> : null}
            </li>
          ))}
        </ul>
        {mode.estimate ? (
          <p className={s.small}>
            From{" "}
            <RunRef
              id={mode.estimate.run_id}
              tracker={mode.estimate.tracker}
              issue={mode.estimate.issue}
            />
            : {mode.estimate.steps} steps, {mode.estimate.waited} waited. {mode.estimate.sentence}
          </p>
        ) : (
          <p className={s.small}>No run to estimate stops from.</p>
        )}
        <div className={s.panel}>
          <h3 className={s.over}>Asks a person in every mode. Locked</h3>
          <ul className={s.tags}>
            {mode.locked.items.map((one) => (
              <li key={one}>
                <IconLock size={12} stroke={1.6} aria-hidden /> {one}
              </li>
            ))}
          </ul>
          <More list={mode.locked} />
          <p className={s.small}>
            <MayDoAloneLink />
          </p>
        </div>
      </Card>
      <Card
        title="What each mode means, action by action"
        description="The last column is what applies now, after the other settings."
        aria-label="What each mode means, action by action"
      >
        <div className={s.scroll}>
          <table className={`${s.table} ${s.stacks}`}>
            <thead>
              <tr>
                <th scope="col">A build wants to</th>
                {mode.modes.map((one) => (
                  <th key={one.code} scope="col">
                    {one.label}
                  </th>
                ))}
                <th scope="col">Now</th>
              </tr>
            </thead>
            <tbody>
              {mode.actions.items.map((action) => (
                <tr key={action.code}>
                  <th scope="row">{action.action}</th>
                  {mode.modes.map((one) => (
                    <td
                      key={one.code}
                      data-label={one.label}
                      data-tone={action.by_mode[one.code].code}
                    >
                      {action.by_mode[one.code].sentence}
                    </td>
                  ))}
                  <td data-label="Now" data-tone={action.now.code}>
                    {action.now.sentence}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <More list={mode.actions} />
        <div className={s.panel}>
          <h3 className={s.over}>When two settings disagree, the stricter one wins</h3>
          <ol className={s.order}>
            {mode.precedence.items.map((sentence) => (
              <li key={sentence}>{sentence}</li>
            ))}
          </ol>
        </div>
      </Card>
    </div>
  );
}

const ACCESS = { read: "Reads", read_write: "Reads and writes", write: "Writes" } as const;
const STATE = { on: "On", off: "Off", locked: "Locked" } as const;

function State({ state }: { state: Tool["state"] | null }) {
  if (state === null) return <span className={s.state}>{words(NOT_KNOWN)}</span>;
  return (
    <span className={s.state} data-state={state}>
      {state === "locked" ? <IconLock size={12} stroke={1.6} aria-hidden /> : null}
      {STATE[state]}
    </span>
  );
}

function ToolsSection({
  tools,
  asked,
  onChoose,
}: {
  tools: ToolsData;
  asked: string | undefined;
  onChoose: (role: string) => void;
}) {
  const roles = tools.role_tools;
  const chosen = roles.items.find((one) => one.role.code === asked) ?? roles.items[0];
  const all = chosen?.groups.flatMap((group) => group.tools) ?? [];
  const on = all.filter((tool) => tool.state === "on");
  const change = on.filter((tool) => tool.access === "write" || tool.access === "read_write");
  const connected = tools.connections.items.filter((one) => one.connected).length;
  const servers = tools.tool_servers.items.filter((one) => one.state === "on").length;
  const title = chosen ? `${chosen.role.sentence} · Tools` : "Tools";
  // Where the program does not check a state, no count of connected or switched-on entries is true.
  const unchecked =
    tools.connections.items.some((one) => one.connected === null) ||
    tools.tool_servers.items.some((one) => one.state === null);
  const summary = unchecked
    ? `${tools.connections.total} trackers and code hosts · ${tools.tool_servers.total} tool servers recorded`
    : `${connected} of ${tools.connections.total} trackers and code hosts connected · ${servers} of ${tools.tool_servers.total} tool servers on`;
  return (
    <div className={`${s.columns} ${s.wideLeft} ${s.level}`}>
      <Card
        title={title}
        description={
          all.length
            ? `${on.length} of ${all.length} on · ${change.length} can change things`
            : null
        }
        aria-label="Tools of a role"
      >
        {chosen ? (
          <>
            <fieldset className={s.chips}>
              <legend className={s.hidden}>Which role</legend>
              {roles.items.map((one) => (
                <Chip
                  key={one.role.code}
                  active={one === chosen}
                  onClick={() => onChoose(one.role.code)}
                >
                  {one.role.sentence}
                </Chip>
              ))}
            </fieldset>
            <More list={roles} />
            {chosen.note ? <p className={s.small}>{chosen.note}</p> : null}
            {chosen.groups.map((group) => (
              <div key={group.code} className={s.panel}>
                <h3 className={s.over}>
                  {group.label} · {group.tools.filter((tool) => tool.state === "on").length} of{" "}
                  {group.tools.length} on
                </h3>
                <ul className={s.rows}>
                  {group.tools.map((tool) => (
                    <li key={tool.code} aria-label={tool.label}>
                      <div className={s.pair}>
                        <div className={s.grow}>
                          <p className={s.name}>{tool.label}</p>
                          <p className={s.small}>{tool.sentence}</p>
                        </div>
                        <span className={s.marks}>
                          <span className={s.small}>
                            {[tool.access && ACCESS[tool.access], tool.asks && "Asks"]
                              .filter(Boolean)
                              .join(" · ")}
                          </span>
                          <State state={tool.state} />
                        </span>
                      </div>
                      {tool.warning ? <p className={s.warn}>{tool.warning}</p> : null}
                    </li>
                  ))}
                </ul>
              </div>
            ))}
          </>
        ) : (
          <EmptyState compact title="No role's tools are recorded" />
        )}
      </Card>
      <Card title="Connections" description={summary} aria-label="Connections">
        <h3 className={s.over}>Trackers and code</h3>
        {tools.connections.total === 0 ? <Unrecorded /> : null}
        <ul className={s.rows}>
          {tools.connections.items.map((one) => (
            <li key={one.code} className={s.pair}>
              <div className={s.grow}>
                <p className={s.name}>{one.name}</p>
                <p className={s.small}>
                  {one.sentence}
                  {one.open_items === null ? "" : ` · ${one.open_items} open`}
                </p>
              </div>
              <span className={one.connected ? s.yes : s.no}>
                {one.connected === null
                  ? words(NOT_KNOWN)
                  : one.connected
                    ? "Connected"
                    : "Not connected"}
              </span>
            </li>
          ))}
        </ul>
        <More list={tools.connections} />
        <h3 className={s.over}>Tool servers agents may use</h3>
        {tools.tool_servers.total === 0 ? <Unrecorded /> : null}
        <ul className={s.rows}>
          {tools.tool_servers.items.map((server) => (
            <li key={server.code} className={s.pair}>
              <div className={s.grow}>
                <p className={s.name}>{server.name}</p>
                <p className={s.small}>
                  {server.tools === null ? `tools ${NOT_KNOWN}` : `${server.tools} tools`} ·{" "}
                  {server.writes === null
                    ? `how many write: ${NOT_KNOWN}`
                    : server.writes === 0
                      ? "read only"
                      : `${server.writes} write`}
                </p>
                {server.note ? <p className={s.small}>{server.note}</p> : null}
              </div>
              <State state={server.state} />
            </li>
          ))}
        </ul>
        <More list={tools.tool_servers} />
      </Card>
    </div>
  );
}

function Held({ output }: { output: HeldOutput }) {
  return (
    <li aria-label={output.label}>
      <div className={s.pair}>
        <h3>{output.label}</h3>
        <StatusPill status="Held back" tone="warn" />
      </div>
      <p className={s.small}>
        {finder(output.found_by)} ·{" "}
        <RunRef id={output.run_id} tracker={output.tracker} issue={output.issue} /> ·{" "}
        {formatDateTime(output.found_at)}
      </p>
      {/* What was found: its kind, where, and at most a masked tail. The value is never sent to this page. */}
      <div className={s.content}>
        {output.location ? (
          <p>
            {output.location.file}
            {output.location.line === null ? "" : `, line ${output.location.line}`}
          </p>
        ) : null}
        {output.kind === "secret" ? (
          <p>
            Secret, value hidden
            {output.masked_tail ? `: ••••${output.masked_tail.slice(-4)}` : ""}
          </p>
        ) : (
          <p>
            Personal data, not shown here:{" "}
            {output.count === null ? `how many is ${NOT_KNOWN}` : `${output.count} records`}
          </p>
        )}
      </div>
      <dl className={s.facts}>
        <div>
          <dt>Goes to</dt>
          <dd>
            {output.destination?.sentence ?? words(NOT_KNOWN)}
            {output.destination?.warning ? (
              <span className={`${s.warn} ${s.below}`}>{output.destination.warning}</span>
            ) : null}
          </dd>
        </div>
        <div>
          <dt>Left this machine</dt>
          <dd>
            {output.left_machine === null ? words(NOT_KNOWN) : output.left_machine ? "Yes" : "No"}
          </dd>
        </div>
        {output.blocks ? (
          <div>
            <dt>Until decided</dt>
            <dd>{output.blocks}</dd>
          </div>
        ) : null}
      </dl>
      <Choices choices={output.options} about={output.label} />
      <p className={s.act}>{toNeedsYou}</p>
    </li>
  );
}

function Planted({ found }: { found: PlantedInstruction }) {
  const about = `A planted instruction in ${found.source}`;
  return (
    <Card
      title={about}
      description={`${finder(found.found_by)} · ${formatDateTime(found.found_at)}`}
      actions={<StatusPill status={found.state.sentence} tone="good" />}
      aria-label={about}
    >
      <div className={s.content}>
        <p className={s.small}>{found.source}, shown as plain text</p>
        <p>
          {found.before} <mark>{found.passage}</mark> {found.after}
        </p>
        <p className={s.small}>
          {found.hidden_as ?? `How it was hidden: ${NOT_KNOWN}`} · sender:{" "}
          {found.sender ?? NOT_KNOWN} ·{" "}
          <RunRef id={found.run_id} tracker={found.tracker} issue={found.issue} /> went on without
          this passage
        </p>
      </div>
      <h3 className={s.over}>Why it is risky</h3>
      <ul className={s.plain}>
        {found.risks.map((risk) => (
          <li key={risk.label}>
            <strong>{risk.label}</strong> {risk.sentence}
          </li>
        ))}
      </ul>
      {found.follow_up ? (
        <div className={s.panel}>
          <p className={s.warn}>{found.follow_up.sentence}</p>
          {found.follow_up.recommended ? <Recommended of={found.follow_up.recommended} /> : null}
          <p className={s.act}>{toNeedsYou}</p>
        </div>
      ) : null}
    </Card>
  );
}

function HeldSection({ tools }: { tools: ToolsData }) {
  if (tools.held === null) {
    return (
      <Missing title="Held back" sentence="The Factory does not hold back or record outputs yet." />
    );
  }
  const { outputs, instructions, reviewed, window_hours } = tools.held;
  return (
    <>
      <Card
        title="Held back"
        description={`${outputs.total} to review · ${
          reviewed === null ? `reviewed: ${NOT_KNOWN}` : `${reviewed} reviewed`
        } in the last ${window_hours} hours`}
        aria-label="Held back"
      >
        {outputs.total === 0 ? <EmptyState compact title="Nothing waits for review" /> : null}
        <ul className={s.looks}>
          {outputs.items.map((output) => (
            <Held key={output.id} output={output} />
          ))}
        </ul>
        <More list={outputs} />
      </Card>
      <div className={s.columns}>
        <Card
          title="Releasing held data"
          description="Decided on Needs you, only if you choose not to keep it blocked."
          aria-label="Releasing held data"
        >
          <ol className={s.order}>
            <li>Read exactly what goes out.</li>
            <li>Check where it goes and who can read it there.</li>
            <li>
              Type the confirmation. Your name, the time, the text and the destination are recorded.
            </li>
          </ol>
          <p className={s.note}>
            A secret is released only as a public test value, with a reason and an end date, then
            the same three steps. A planted instruction is never released: it is kept out, or read
            as plain text.
          </p>
        </Card>
        {instructions.items.map((found) => (
          <Planted key={found.id} found={found} />
        ))}
      </div>
      <More list={instructions} />
    </>
  );
}

function Request({ request }: { request: AccessRequest }) {
  const facts: [string, React.ReactNode][] = [
    ["Who", finder(request.who)],
    [
      "Run",
      <RunRef key="run" id={request.run_id} tracker={request.tracker} issue={request.issue} />,
    ],
    ["For what", request.purpose],
    ["Its reason", request.reason_source],
    ["Reads", request.reads ?? words(NOT_KNOWN)],
    ["Cannot", request.cannot ?? words(NOT_KNOWN)],
    ["How", request.how ?? words(NOT_KNOWN)],
  ];
  return (
    <li aria-label={request.asks}>
      <h3>{request.asks}</h3>
      <dl className={s.facts}>
        {facts.map(([label, value]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      <h4 className={s.over}>For how long</h4>
      <ul className={s.plain}>
        {request.durations.map((one) => (
          <li key={one.label}>
            {one.label} {one.recommended ? <StatusPill status="Recommended" tone="good" /> : null}
            {one.recommended && one.reason ? (
              <span className={s.good}>Why: {one.reason}</span>
            ) : null}
          </li>
        ))}
      </ul>
      <Choices choices={request.options} about={request.asks} />
      <p className={s.act}>{toNeedsYou}</p>
    </li>
  );
}

function RequestsSection({ tools }: { tools: ToolsData }) {
  if (tools.requests === null) {
    return (
      <Missing
        title="Waiting requests"
        sentence="The Factory does not record access requests yet."
      />
    );
  }
  const { waiting, requirements, unanswered, ending_early, last_30_days } = tools.requests;
  return (
    <div className={`${s.columns} ${s.wideLeft} ${s.level}`}>
      <Card title="Waiting requests" aria-label="Waiting requests">
        {waiting.total === 0 ? (
          <EmptyState compact title="No request is waiting" />
        ) : (
          <ul className={s.looks}>
            {waiting.items.map((request) => (
              <Request key={request.id} request={request} />
            ))}
          </ul>
        )}
        <More list={waiting} />
      </Card>
      <Card
        title="What every request must say"
        description="It waits on Needs you until a person answers."
        aria-label="What every request must say"
      >
        <dl className={s.facts}>
          {requirements.items.map((one) => (
            <div key={one.part}>
              <dt>{one.part}</dt>
              <dd>{one.rule}</dd>
            </div>
          ))}
        </dl>
        <More list={requirements} />
        <div className={s.panel}>
          <h3 className={s.over}>If nobody answers</h3>
          <p>{unanswered}</p>
        </div>
        <div className={s.panel}>
          <h3 className={s.over}>Ending it early</h3>
          <p>{ending_early}</p>
        </div>
        <div className={s.panel}>
          <h3 className={s.over}>Requests, last 30 days</h3>
          <p>
            {last_30_days === null ? `${words(NOT_KNOWN)}: none are recorded yet.` : last_30_days}
          </p>
        </div>
      </Card>
    </div>
  );
}

export function Tools() {
  // The section, the opened sign-in and the role are part of the address, so a link can go straight there.
  const search = useSearch({ strict: false }) as {
    section?: string;
    signin?: string;
    role?: string;
  };
  const section: Section = SECTIONS.find((name) => name === search.section) ?? "signins";
  const navigate = useNavigate();
  const open = (next: { section: Section; signin?: string; role?: string }) =>
    void navigate({
      to: "/tools" as never,
      search: { signin: search.signin, role: search.role, ...next } as never,
      replace: true,
    });
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "tools"],
    queryFn: ({ signal }) => readFactory<ToolsData>("tools", signal),
    // The answer reads policy files and sign-in folders: ask no more often than any other page does.
    refetchInterval: pageEvery,
  });
  const tools = data?.data;
  const looks = tools?.looks?.total;
  return (
    <Page
      title="Tools and access"
      width="full"
      sub={
        looks === undefined
          ? "What can the Factory reach, and what was stopped from leaving?"
          : looks === 0
            ? "Nothing needs a look."
            : `${looks === 1 ? "1 thing needs" : `${looks} things need`} a look.`
      }
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {formatDateTime(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <PageLoadError error={error} what="tools and access" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the tools and access" /> : null}
      {tools && data ? (
        <>
          {tools.looks?.total ? <NeedsALook looks={tools.looks} /> : null}
          <CountTabs<Section>
            label="Sections"
            value={section}
            onChange={(next) => open({ section: next })}
            variant="segment"
            items={[
              { value: "signins", label: "Sign-ins", count: tools.sign_ins.total },
              {
                value: "mode",
                label: "Access mode",
                count: tools.access_mode ? undefined : NOT_YET,
              },
              { value: "tools", label: "Tools and connections" },
              { value: "held", label: "Held back", count: tools.held?.outputs.total ?? NOT_YET },
              {
                value: "requests",
                label: "Access requests",
                count: tools.requests?.waiting.total ?? NOT_YET,
              },
            ]}
          />
          {section === "signins" ? (
            <SignInsSection
              tools={tools}
              readAt={data.readAt}
              asked={search.signin}
              onChoose={(signin) => open({ section, signin })}
            />
          ) : null}
          {section === "mode" ? <ModeSection tools={tools} /> : null}
          {section === "tools" ? (
            <ToolsSection
              tools={tools}
              asked={search.role}
              onChoose={(role) => open({ section, role })}
            />
          ) : null}
          {section === "held" ? <HeldSection tools={tools} /> : null}
          {section === "requests" ? <RequestsSection tools={tools} /> : null}
        </>
      ) : null}
      {data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}.</p> : null}
    </Page>
  );
}
