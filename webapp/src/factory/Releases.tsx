import { Anchor } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { LoadError } from "@/components/LoadError";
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
  EVERY,
  MayDoAloneLink,
  NOT_KNOWN,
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

/** Evidence checked longer ago than this, counted to the time the records were read, is called old. */
const OLD_AFTER_SECONDS = 24 * 3600;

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

const age = (readAt: string, checkedAt: string) =>
  (Date.parse(readAt) - Date.parse(checkedAt)) / 1000;

function checkedText(checkedAt: string | null): string {
  return checkedAt ? `checked ${timeText(checkedAt)}` : "not checked";
}

interface Look {
  key: string;
  sentence: string;
  decide: boolean;
}

/** What a person should look at first, worst first. */
function looks(data: Answer, readAt: string): Look[] {
  const bad: Look[] = [];
  const waiting: Look[] = [];
  const other: Look[] = [];
  for (const release of data.prepared.items) {
    const name = `${release.repository} ${release.version}`;
    const broken =
      tone(release.state.code) === "bad" ||
      release.steps.some((step) => step.state.code === "invalid");
    if (broken) {
      bad.push({ key: name, sentence: `${name}: ${release.state.sentence}`, decide: false });
    } else if (release.state.code === "waiting_for_approval") {
      waiting.push({ key: name, sentence: `${name} waits for your approval.`, decide: true });
    }
    if (release.checked_at === null) {
      other.push({
        key: `${name} unchecked`,
        sentence: `${name}: the evidence has not been checked.`,
        decide: false,
      });
    } else if (age(readAt, release.checked_at) > OLD_AFTER_SECONDS) {
      other.push({
        key: `${name} old`,
        sentence: `${name}: the evidence was last checked ${timeText(release.checked_at)}. It may have changed since.`,
        decide: false,
      });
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
        sentence: `${deployment.version} on ${deployment.target}: ${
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
        <ul className={s.list}>
          {items.map((item) => (
            <li key={item.key}>
              <p className={s.strong}>{item.sentence}</p>
              {item.decide ? <NeedsYouLink /> : null}
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

function Contents({ release }: { release: Prepared }) {
  return (
    <section aria-label={`In ${release.version}`}>
      <h3 className={s.heading}>In this release ({release.contents.total})</h3>
      {release.contents.total === 0 ? <p className={s.quiet}>Nothing is listed.</p> : null}
      <ul className={s.list}>
        {release.contents.items.map((item) => (
          <li key={item.commit}>
            <p className={s.strong}>{item.title ?? "Title not known"}</p>
            <p className={s.quiet}>
              {item.run_id === null ? (
                "Run not known"
              ) : (
                <RunLink id={item.run_id}>Run {item.run_id}</RunLink>
              )}
              {` · ${item.tracker ?? "issue"} #${item.issue} · ${item.kind.sentence}`}
            </p>
          </li>
        ))}
      </ul>
      <More list={release.contents} />
    </section>
  );
}

function Gates({ list }: { list: List<GateResult> }) {
  return (
    <ul className={s.gates}>
      {list.items.map((gate) => (
        <li key={gate.name}>
          <span>{gate.label}</span>
          <StatusPill status={gate.outcome.sentence} tone={tone(gate.outcome.code)} />
        </li>
      ))}
    </ul>
  );
}

function Step({ step }: { step: SignedStep }) {
  return (
    <li>
      <p className={s.strong}>{step.label}</p>
      <p className={s.line}>
        <StatusPill
          status={
            step.state.code === "signed"
              ? "Signed"
              : step.state.code === "invalid"
                ? "Not valid"
                : "Not signed"
          }
          tone={tone(step.state.code)}
        />
        {step.target ? <span className={s.quiet}>Target {step.target}</span> : null}
      </p>
      {step.state.code === "signed" ? (
        <p className={s.quiet}>
          By {step.by ?? NOT_KNOWN}, {timeText(step.signed_at)}
        </p>
      ) : (
        <p className={s.quiet}>{step.state.sentence}</p>
      )}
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

const HOTFIX_HEADINGS: Record<string, string> = {
  all_included: "Includes every hotfix now running",
  missing: "Leaves out a hotfix that is running",
};

function PreparedCard({ release }: { release: Prepared }) {
  const name = `${release.repository} ${release.version}`;
  return (
    <Card
      title={`Prepared: ${name}`}
      aria-label={`Prepared: ${name}`}
      description={`${release.workspace ?? "Workspace not known"} · commit ${release.commit} · tag ${release.tag} · after ${release.previous_version ?? NOT_KNOWN}`}
      actions={
        <StatusPill
          status={STATES[release.state.code] ?? release.state.sentence}
          tone={tone(release.state.code)}
        />
      }
    >
      <p className={s.strong}>Nothing ships unless approved.</p>
      {tone(release.state.code) === "bad" ? (
        <p className={s.line}>{release.state.sentence}</p>
      ) : null}
      {release.database.code === "unchanged" ? (
        <p className={s.line}>{release.database.sentence}</p>
      ) : (
        <Callout
          tone="warn"
          compact
          title={
            release.database.code === "changed"
              ? "Cannot go back automatically: this release changes the database"
              : release.database.sentence
          }
        />
      )}
      <p className={s.quiet}>
        {release.checked_at
          ? `Evidence and signature checked ${timeText(release.checked_at)}. Opening this page does not check them again.`
          : "Evidence and signature not checked. Opening this page does not check them."}
      </p>
      <div className={s.columns}>
        <Contents release={release} />
        <section aria-label={`Gates of ${release.version}`}>
          <h3 className={s.heading}>Gates</h3>
          <Gates list={release.gates} />
          <More list={release.gates} />
          <p className={s.quiet}>Every gate must pass: a release cannot waive one.</p>
        </section>
        <section aria-label={`Signatures for ${release.version}`}>
          <h3 className={s.heading}>Two signed steps</h3>
          <ol className={s.list}>
            {release.steps.map((step) => (
              <Step key={step.code} step={step} />
            ))}
          </ol>
          <p className={s.quiet}>The Factory starts no timer: a person starts the deployment.</p>
          <h3 className={s.heading}>
            {HOTFIX_HEADINGS[release.hotfixes.code] ?? "Hotfixes now running: not known"}
          </h3>
          {release.hotfixes.items.length ? (
            <ul className={s.list}>{release.hotfixes.items.map(fixName)}</ul>
          ) : null}
          <More list={release.hotfixes} />
          <p className={s.quiet}>{release.hotfixes.sentence}</p>
        </section>
      </div>
      <details className={s.fold}>
        <summary>Files in the package ({release.files.total})</summary>
        <ul className={s.list}>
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
    </Card>
  );
}

function GoingBack({ deployment }: { deployment: Deployment }) {
  const way = deployment.way_back;
  if (!way) return null;
  return (
    <section className={s.back} aria-label="Going back">
      <h4 className={s.heading}>Going back from {deployment.version}</h4>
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
            {way.removes_fixes.total === 0 ? (
              "None recorded"
            ) : (
              <ul className={s.list}>{way.removes_fixes.items.map(fixName)}</ul>
            )}
            <More list={way.removes_fixes} />
          </dd>
        </div>
      </dl>
      {way.offered ? <NeedsYouLink /> : null}
    </section>
  );
}

function DeploymentRow({ item }: { item: Deployment }) {
  return (
    <li>
      <p className={s.line}>
        <span className={s.strong}>
          {item.repository} {item.version} on {item.target} ({item.kind})
        </span>
        {item.way_back?.offered ? (
          <StatusPill status="Waiting on you" tone="bad" />
        ) : (
          <StatusPill status={PHASES[item.phase.code] ?? NOT_KNOWN} tone={tone(item.phase.code)} />
        )}
      </p>
      <p className={s.line}>{item.phase.sentence}</p>
      <p className={s.quiet}>
        From {item.previous_version ?? NOT_KNOWN} · started {timeText(item.started_at)} · took{" "}
        {durationText(item.duration_seconds)} · backup {timeText(item.backup_finished_at)}
        {item.kind === "production" ? ` · approved by ${item.approved_by ?? NOT_KNOWN}` : ""}
        {` · ${checkedText(item.checked_at)}`}
      </p>
      <p className={s.quiet}>{item.database.sentence}</p>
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
      <ul className={s.list}>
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
      <p className={s.line}>
        <span className={s.strong}>{item.repository}</span>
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
      </p>
      <p className={s.quiet}>
        {item.status.sentence} Commit {item.revision ?? NOT_KNOWN} · {checkedText(item.checked_at)}
      </p>
      <Gates list={item.gates} />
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
          <ul className={s.list}>{weekly.repositories.items.map(weeklyRow)}</ul>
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
    <li key={`${item.repository} ${item.version}`}>
      <p className={s.strong}>
        {item.repository} {item.version}
      </p>
      <p className={s.quiet}>
        {item.outcome.sentence} · approved {timeText(item.approved_at)} by{" "}
        {item.approved_by ?? NOT_KNOWN}
      </p>
    </li>
  );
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
    refetchInterval: EVERY,
  });
  const releases = data?.data;
  return (
    <Page title="Releases" sub="What is about to go out, what has gone out, and is it safe?">
      {error && data ? (
        <Callout tone="warn" title="Could not refresh" role="alert">
          This is what was read {timeText(data.readAt)}.
        </Callout>
      ) : null}
      {error && !data ? (
        <LoadError error={error} what="releases" onRetry={() => void refetch()} />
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
            <NeedsLook items={looks(releases, data.readAt)} />
            {releases.prepared.total === 0 ? (
              <p className={s.quiet}>No release is prepared.</p>
            ) : null}
            {releases.prepared.items.map((release) => (
              <PreparedCard key={release.digest} release={release} />
            ))}
            <More list={releases.prepared} />
            <Deployments list={releases.deployments} />
            <Weekly weekly={releases.weekly} />
            <Card title="Past releases" aria-label="Past releases">
              {releases.past.total === 0 ? <p className={s.quiet}>No past releases.</p> : null}
              <ul className={s.list}>{releases.past.items.map(pastRow)}</ul>
              <More list={releases.past} />
            </Card>
          </>
        )
      ) : null}
      {data ? <p className={s.quiet}>Read {timeText(data.readAt)}</p> : null}
    </Page>
  );
}
