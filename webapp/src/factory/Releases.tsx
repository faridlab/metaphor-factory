import { Anchor } from "@mantine/core";
import { IconAlertTriangle, IconCheck, IconCircleDashed, IconCircleX } from "@tabler/icons-react";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDate } from "@/lib/format";
import { readFactory } from "./api";
import {
  CommandBox,
  durationText,
  MayDoAloneLink,
  NOT_KNOWN,
  PageLoadError,
  pageEvery,
  RunLink,
  timeText,
} from "./common";
import type { List } from "./now.types";
import s from "./releases.module.css";
import type {
  Releases as Answer,
  Deployment,
  Fix,
  GateResult,
  PastRelease,
  Prepared,
  SignedStep,
  WeeklyRepository,
} from "./releases.types";

type Tone = "good" | "warn" | "bad" | "neutral";

/** The colour of each state the program names; a state it does not list stays neutral. */
const TONES: Record<string, Tone> = {
  waiting_for_approval: "warn",
  approved: "good",
  signature_invalid: "bad",
  evidence_changed: "bad",
  signed: "good",
  invalid: "bad",
  passed: "good",
  failed: "bad",
  green: "good",
  red: "bad",
  did_not_run: "warn",
  verified: "good",
  restored: "warn",
  practised: "good",
  practice_failed: "bad",
  deployed: "good",
  started: "warn",
  proposed: "bad",
  returning: "warn",
  drilling: "warn",
  blocked: "bad",
};

const tone = (code: string): Tone => TONES[code] ?? "neutral";

/** A deployment in one of these has not ended well and stays so until someone acts. */
const STOPPED = new Set(["started", "proposed", "returning", "drilling", "blocked"]);

const PHASES: Record<string, string> = {
  started: "Stuck",
  proposed: "Waiting on you",
  returning: "Moving",
  drilling: "Moving",
  blocked: "Stuck",
  verified: "Passed",
  restored: "Put back",
  practised: "Practised",
  practice_failed: "Failed",
  settled: "Closed by hand",
};

const STATES: Record<string, string> = {
  waiting_for_approval: "Waiting on you",
  approved: "Approved",
  signature_invalid: "Signature not valid",
  evidence_changed: "Evidence changed",
};

function More({ list }: { list: List<unknown> }) {
  const rest = list.total - list.items.length;
  return rest > 0 ? <p className={s.quiet}>and {rest} more</p> : null;
}

const NeedsYouLink = () => (
  <Anchor component={Link} to={"/" as never} fz="inherit">
    Decide it on Needs you
  </Anchor>
);

interface Look {
  key: string;
  sentence: string;
  decide: boolean;
}

/** "invoices 2.4.0", or only the repository when the version cannot be read. */
const nameOf = ({ repository, version }: Prepared) =>
  [repository, version].filter(Boolean).join(" ");

/** What a person should look at first, worst first. */
function looks(data: Answer): Look[] {
  const bad: Look[] = [];
  const waiting: Look[] = [];
  const other: Look[] = [];
  for (const release of data.prepared.items) {
    const name = nameOf(release);
    const broken =
      tone(release.state.code) === "bad" ||
      release.steps.some((step) => step.state.code === "invalid");
    if (broken) {
      bad.push({ key: name, sentence: `${name}: ${release.state.sentence}`, decide: false });
    } else if (release.state.code === "waiting_for_approval") {
      waiting.push({ key: name, sentence: `${name} waits for your approval.`, decide: true });
    }
  }
  for (const deployment of data.deployments.items) {
    const stopped =
      STOPPED.has(deployment.phase.code) || deployment.phase.code === "practice_failed";
    // A deployment that passed its checks can still be the one a way back is proposed for, when it fails later.
    const offered = deployment.way_back?.offered ?? false;
    if (stopped || offered) {
      bad.push({
        key: `${deployment.target} ${deployment.digest}`,
        sentence: `${deployment.version ? `${deployment.version} on ` : ""}${deployment.target}: ${
          stopped ? deployment.phase.sentence : deployment.way_back?.sentence
        }`,
        decide: offered,
      });
    }
  }
  for (const repository of data.weekly?.repositories.items ?? []) {
    if (repository.status.code !== "green") {
      other.push({
        key: `weekly ${repository.repository}`,
        sentence: `Weekly checks for ${repository.repository}: ${repository.status.sentence}`,
        decide: false,
      });
    }
  }
  return [...bad, ...waiting, ...other];
}

function NeedsLook({ items }: { items: Look[] }) {
  return (
    <Card title="Needs a look" aria-label="Needs a look">
      {items.length === 0 ? (
        <p className={s.quiet}>Nothing here needs a look.</p>
      ) : (
        <ul className={s.rows}>
          {items.map((item) => (
            <li key={item.key} className={`${s.split} ${s.look}`}>
              <p className={s.strong}>{item.sentence}</p>
              {item.decide ? <NeedsYouLink /> : null}
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

const changes = (total: number) => (total === 1 ? "1 change" : `${total} changes`);

/** The mark beside a check. The words beside it say the same, so colour and shape are never alone. */
const MARKS = {
  good: IconCheck,
  warn: IconAlertTriangle,
  bad: IconCircleX,
  neutral: IconCircleDashed,
} as const;

function Check({ state, label, said }: { state: Tone; label: string; said?: string }) {
  const Icon = MARKS[state];
  return (
    <li className={s.check} data-tone={state}>
      <Icon size={16} stroke={1.6} aria-hidden />
      <span className={s.checkLabel}>{label}</span>
      {said ? <span className={s.said}>{said}</span> : null}
    </li>
  );
}

const HOTFIX_HEADINGS: Record<string, string> = {
  all_included: "Includes every hotfix now running",
  missing: "Leaves out a hotfix that is running",
};

const HOTFIX_TONES: Record<string, Tone> = { all_included: "good", missing: "bad" };

function gateCount(gates: List<GateResult>): string {
  const passed = gates.items.filter((gate) => gate.outcome.code === "passed").length;
  // A list that was cut short cannot say how many of the rest passed.
  return gates.total > gates.items.length
    ? `${passed} of ${gates.items.length} listed gates passed`
    : `${passed} of ${gates.total} ${gates.total === 1 ? "gate" : "gates"} passed`;
}

function Step({ step, number }: { step: SignedStep; number: number }) {
  const { code } = step.state;
  return (
    <li className={s.step}>
      <span className={s.number} aria-hidden>
        {number}
      </span>
      <div className={s.grow}>
        <p className={s.strong}>{step.label}</p>
        <p className={s.small}>
          {code === "signed"
            ? `By ${step.by ?? NOT_KNOWN}, ${timeText(step.signed_at)}`
            : step.state.sentence}
        </p>
        {step.target ? <p className={s.small}>Target {step.target}</p> : null}
      </div>
      <span className={s.said} data-tone={code === "signed" ? "good" : tone(code)}>
        {code === "signed" ? "Signed" : code === "invalid" ? "Not valid" : "Not signed"}
      </span>
    </li>
  );
}

function fixName(fix: Fix) {
  return (
    <li key={fix.incident}>
      Incident {fix.incident}: {fix.title ?? "title not known"}
      {fix.run_id === null ? null : (
        <>
          {" · "}
          <RunLink id={fix.run_id}>Run {fix.run_id}</RunLink>
        </>
      )}
    </li>
  );
}

const untrusted = (release: Prepared) => release.state.code === "evidence_changed";

/** The card's facts line. When the evidence cannot be trusted, only what still has a value is said. */
function factsOf(release: Prepared): string {
  const lost = untrusted(release);
  const { workspace, contents, commit, tag, previous_version } = release;
  return [
    workspace ?? (lost ? null : "Workspace not known"),
    lost && contents.total === 0 ? null : changes(contents.total),
    commit && `commit ${commit}`,
    tag && `tag ${tag}`,
    previous_version ? `after ${previous_version}` : lost ? null : `after ${NOT_KNOWN}`,
  ]
    .filter(Boolean)
    .join(" · ");
}

function PreparedCard({ release }: { release: Prepared }) {
  const name = nameOf(release);
  return (
    <Card
      title={`Prepared: ${name}`}
      aria-label={`Prepared: ${name}`}
      description={factsOf(release) || null}
      actions={
        <StatusPill
          status={STATES[release.state.code] ?? release.state.sentence}
          tone={tone(release.state.code)}
        />
      }
    >
      <div className={s.stack}>
        {tone(release.state.code) === "bad" ? (
          <p className={s.line}>{release.state.sentence}</p>
        ) : null}
        {untrusted(release) && release.gates.total === 0 ? null : (
          <section className={s.panel} aria-label={`Gates of ${release.version}`}>
            <div className={s.split}>
              <h3 className={s.label}>{gateCount(release.gates)}</h3>
              <span className={s.small}>None can be waived</span>
            </div>
            <ul className={s.checks}>
              {release.gates.items.map((gate) => (
                <Check
                  key={gate.name}
                  state={tone(gate.outcome.code)}
                  label={gate.label}
                  said={gate.outcome.sentence}
                />
              ))}
              <Check
                state={HOTFIX_TONES[release.hotfixes.code] ?? "neutral"}
                label={HOTFIX_HEADINGS[release.hotfixes.code] ?? "Hotfixes now running: not known"}
              />
            </ul>
            <More list={release.gates} />
          </section>
        )}
        {release.database?.code === "changed" ? (
          <Callout
            tone="warn"
            compact
            title="Cannot go back automatically: this release changes the database"
          />
        ) : (
          <p className={s.line}>
            {release.database?.sentence ??
              "Whether this release changes the database is not known until a deployment reads it"}
          </p>
        )}
        <section aria-label={`Signatures for ${release.version}`}>
          <h3 className={s.label}>Two signed steps</h3>
          <ol className={s.rows}>
            {release.steps.map((step, index) => (
              <Step key={step.code} step={step} number={index + 1} />
            ))}
          </ol>
        </section>
        <div>
          <p className={s.split}>
            <span className={s.strong}>Nothing ships unless approved.</span>
            {release.state.code === "waiting_for_approval" ? <NeedsYouLink /> : null}
          </p>
          <p className={s.small}>The Factory starts no timer: a person starts the deployment.</p>
          <p className={s.small}>
            Checked when a deployment starts: the evidence and the signature. Opening this page does
            not check them again.
          </p>
        </div>
        <div>
          <details className={s.fold}>
            <summary>Files in the package ({release.files.total})</summary>
            <ul className={s.rows}>
              {release.files.items.map((file) => (
                <li key={file.name}>
                  {file.name} · {file.size_bytes.toLocaleString("en")} bytes · SHA-256{" "}
                  <code>{file.sha256}</code>
                </li>
              ))}
            </ul>
            <More list={release.files} />
          </details>
          <details className={s.fold}>
            <summary>Check it again in a terminal</summary>
            <p className={s.line}>Rechecks the evidence and the signature. Publishes nothing.</p>
            <CommandBox command={release.check_command} label={`check command for ${name}`} />
          </details>
        </div>
      </div>
    </Card>
  );
}

function ContentsCard({ release }: { release: Prepared }) {
  // With the evidence lost, an empty list says nothing about what is in the release.
  const unknown = untrusted(release) && release.contents.total === 0;
  return (
    <Card
      title="In this release"
      aria-label={`In ${nameOf(release)}`}
      description={
        unknown ? nameOf(release) : `${nameOf(release)} · ${changes(release.contents.total)}`
      }
    >
      {release.contents.total === 0 ? (
        <p className={s.quiet}>
          {unknown
            ? "What is in this release is not known until it is prepared again."
            : "Nothing is listed."}
        </p>
      ) : null}
      <ul className={s.rows}>
        {release.contents.items.map((item) => (
          <li key={item.commit}>
            <div className={s.split}>
              <p className={s.strong}>
                {item.title ?? "Title not known"} <span className={s.quiet}>#{item.issue}</span>
              </p>
              <span className={s.small}>{item.kind.sentence}</span>
            </div>
            <p className={s.small}>
              {item.run_id === null ? (
                "Run not known"
              ) : (
                <RunLink id={item.run_id}>Run {item.run_id}</RunLink>
              )}
              {` · ${item.tracker ?? "issue"} #${item.issue} · commit ${item.commit}`}
            </p>
          </li>
        ))}
      </ul>
      <More list={release.contents} />
      <section className={s.part} aria-label="Hotfixes already running">
        <h3 className={s.heading}>Hotfixes already running</h3>
        {release.hotfixes.items.length ? (
          <ul className={s.bare}>{release.hotfixes.items.map(fixName)}</ul>
        ) : null}
        <More list={release.hotfixes} />
        <p className={s.small}>{release.hotfixes.sentence}</p>
      </section>
    </Card>
  );
}

function GoingBack({ deployment }: { deployment: Deployment }) {
  const way = deployment.way_back;
  if (!way) return null;
  return (
    <section className={s.part} aria-label="Going back">
      <div className={s.split}>
        <h4 className={s.heading}>Going back from {deployment.version}</h4>
        {way.offered ? (
          <span className={s.said} data-tone="warn">
            Proposed
          </span>
        ) : null}
      </div>
      <p className={s.line}>{way.sentence}</p>
      <dl className={s.pairs}>
        <div>
          <dt>What returns</dt>
          <dd>{way.returns}</dd>
        </div>
        <div>
          <dt>What is lost</dt>
          <dd>{way.loses}</dd>
        </div>
        <div>
          <dt>Fixes that would go with it</dt>
          <dd>
            {way.removes_fixes === null ? (
              "Which later fixes would be removed is not known"
            ) : way.removes_fixes.total === 0 ? (
              "None recorded"
            ) : (
              <ul className={s.bare}>{way.removes_fixes.items.map(fixName)}</ul>
            )}
            {way.removes_fixes ? <More list={way.removes_fixes} /> : null}
          </dd>
        </div>
      </dl>
      {way.offered ? <NeedsYouLink /> : null}
    </section>
  );
}

function DeploymentRow({ item }: { item: Deployment }) {
  const facts: [string, string][] = [
    ["From", item.previous_version ?? NOT_KNOWN],
    ["Started", timeText(item.started_at)],
    ["Took", durationText(item.duration_seconds)],
    ["Backup", timeText(item.backup_finished_at)],
  ];
  if (item.kind === "production") facts.push(["Approved by", item.approved_by ?? NOT_KNOWN]);
  return (
    <li>
      <div className={s.split}>
        <h3 className={s.heading}>
          {item.repository} {item.version} on {item.target} ({item.kind})
        </h3>
        {item.way_back?.offered ? (
          <StatusPill status="Waiting on you" tone="bad" />
        ) : (
          <StatusPill status={PHASES[item.phase.code] ?? NOT_KNOWN} tone={tone(item.phase.code)} />
        )}
      </div>
      <p className={s.line}>{item.phase.sentence}</p>
      <dl className={s.facts}>
        {facts.map(([term, value]) => (
          <div key={term}>
            <dt>{term}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      <p className={s.small}>{item.database.sentence}</p>
      <p className={s.small}>Evidence and signature: checked when a deployment starts.</p>
      <GoingBack deployment={item} />
    </li>
  );
}

function Deployments({ list }: { list: List<Deployment> }) {
  return (
    <Card
      title="Deployments"
      aria-label="Deployments"
      description={
        <>
          In production nothing happens by itself: each step needs a signed approval.{" "}
          <MayDoAloneLink />
        </>
      }
    >
      {list.total === 0 ? <p className={s.quiet}>Nothing has been deployed.</p> : null}
      <ul className={s.rows}>
        {list.items.map((item) => (
          <DeploymentRow key={`${item.target} ${item.digest}`} item={item} />
        ))}
      </ul>
      <More list={list} />
    </Card>
  );
}

function weeklyRow(item: WeeklyRepository) {
  return (
    <li key={item.repository}>
      <div className={s.split}>
        <h3 className={s.heading}>{item.repository}</h3>
        <StatusPill
          status={
            item.status.code === "green"
              ? "Passed"
              : item.status.code === "red"
                ? "Failed"
                : "Not run"
          }
          tone={tone(item.status.code)}
        />
      </div>
      <p className={s.line}>{item.status.sentence}</p>
      <p className={s.small}>
        Commit {item.revision ?? NOT_KNOWN} ·{" "}
        {item.checked_at ? `checked ${timeText(item.checked_at)}` : "time of check not recorded"}
      </p>
      <ul className={s.checks}>
        {item.gates.items.map((gate) => (
          <Check
            key={gate.name}
            state={tone(gate.outcome.code)}
            label={gate.label}
            said={gate.outcome.sentence}
          />
        ))}
      </ul>
      <More list={item.gates} />
    </li>
  );
}

function Weekly({ weekly }: { weekly: Answer["weekly"] }) {
  return (
    <Card
      title="Weekly checks"
      aria-label="Weekly checks"
      description={weekly ? `Week of ${formatDate(weekly.week_of)}` : undefined}
    >
      {weekly ? (
        <>
          <ul className={s.rows}>{weekly.repositories.items.map(weeklyRow)}</ul>
          <More list={weekly.repositories} />
        </>
      ) : (
        <p className={s.quiet}>No weekly checks are recorded.</p>
      )}
    </Card>
  );
}

function pastRow(item: PastRelease) {
  return (
    <li key={`${item.repository} ${item.version}`} className={s.past}>
      <span className={s.small}>{timeText(item.approved_at)}</span>
      <span className={s.strong}>
        {item.repository} {item.version}
      </span>
      <span className={s.small}>Approved by {item.approved_by ?? NOT_KNOWN}</span>
      <span className={s.said} data-tone={tone(item.outcome.code)}>
        {item.outcome.sentence}
      </span>
    </li>
  );
}

function Past({ list }: { list: List<PastRelease> }) {
  return (
    <Card
      title="Past releases"
      aria-label="Past releases"
      description={list.total === 1 ? "1 release" : `${list.total} releases`}
    >
      {list.total === 0 ? <p className={s.quiet}>No past releases.</p> : null}
      <ul className={s.rows}>{list.items.map(pastRow)}</ul>
      <More list={list} />
    </Card>
  );
}

/** What is prepared, said in one line under the title. */
function summary({ prepared }: Answer): string {
  const [first] = prepared.items;
  if (!first) return "What is about to go out, what has gone out, and is it safe?";
  if (prepared.total > 1) {
    return `${prepared.total} releases are prepared. Nothing ships unless approved.`;
  }
  if (untrusted(first)) {
    return `${nameOf(first)}: ${first.state.sentence}`;
  }
  return `${nameOf(first)} is prepared with ${changes(first.contents.total)}: ${gateCount(first.gates)}.`;
}

const isEmpty = (data: Answer) =>
  data.prepared.total === 0 &&
  data.deployments.total === 0 &&
  data.past.total === 0 &&
  !data.weekly?.repositories.total;

export function Releases() {
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "releases"],
    queryFn: ({ signal }) => readFactory<Answer>("releases", signal),
    refetchInterval: pageEvery,
  });
  const releases = data?.data;
  return (
    <Page
      title="Releases"
      width="full"
      sub={releases ? summary(releases) : undefined}
      actions={data ? <p className={s.small}>Read {timeText(data.readAt)}</p> : undefined}
    >
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {timeText(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <PageLoadError error={error} what="releases" onRetry={() => void refetch()} />
      ) : null}
      {!data && !error ? <CardSkeleton label="Reading the releases" /> : null}
      {data && releases ? (
        isEmpty(releases) ? (
          <Card>
            <EmptyState
              compact
              title="Nothing recorded yet"
              body="No release has been prepared, nothing has been deployed and no weekly checks have run."
            />
          </Card>
        ) : (
          <>
            <NeedsLook items={looks(releases)} />
            <div className={s.columns}>
              <div className={s.column}>
                {releases.prepared.total === 0 ? (
                  <Card aria-label="Prepared release">
                    <p className={s.quiet}>No release is prepared.</p>
                  </Card>
                ) : null}
                {releases.prepared.items.map((release) => (
                  <PreparedCard key={release.digest} release={release} />
                ))}
                <More list={releases.prepared} />
              </div>
              <div className={s.column}>
                {releases.prepared.items.map((release) => (
                  <ContentsCard key={release.digest} release={release} />
                ))}
                <Weekly weekly={releases.weekly} />
              </div>
              <div className={s.column}>
                <Deployments list={releases.deployments} />
              </div>
            </div>
            <Past list={releases.past} />
          </>
        )
      ) : null}
    </Page>
  );
}
