import { Anchor } from "@mantine/core";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useEffect } from "react";
import { CopyIconButton } from "@/components/form/CopyField";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { Page } from "@/components/page/Page";
import { CardSkeleton } from "@/components/page/Skeletons";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime, formatRelative } from "@/lib/format";
import { type Decision, type Decisions, readFactory } from "./api";
import s from "./factory.module.css";
import { usePerson } from "./session";

/** How often the page asks again while it is in view. */
const EVERY = 30_000;

/** The program's codes in plain words, for an answer without a sentence. A code that is not listed is shown as its own words. */
const WORDS: Record<string, string> = {
  approval: "Approve the reviewed change",
  changes_required: "The review asks for changes",
  question: "An agent asks a question",
  exception: "Something unusual needs your decision",
  limit: "A limit stopped the work",
  gate_failure: "A check failed",
  publication: "The result waits to be published",
  integration_conflict: "The change conflicts with other work",
  dependency_review: "Work it depends on changed",
  technical_plan: "Decide the technical plan",
  architecture_decision: "Decide on the architecture",
  product_plan: "Decide on the product plan",
};

const RISKS = {
  high: { tone: "bad", label: "High risk" },
  medium: { tone: "warn", label: "Medium risk" },
  low: { tone: "neutral", label: "Low risk" },
  unknown: { tone: "neutral", label: "Risk not known" },
} as const;

function DecisionCard({ decision }: { decision: Decision }) {
  const title =
    decision.sentence ?? WORDS[decision.decision] ?? decision.decision.replaceAll("_", " ");
  const risk = RISKS[decision.risk ?? "unknown"];
  // Nothing can be decided from this page: it gives the command that shows the run in a terminal.
  const command = decision.command ?? `metaphor-factory console show ${decision.run_id} --findings`;
  const since = decision.waiting_since
    ? `Waiting since ${formatRelative(decision.waiting_since)}`
    : "Waiting since: not known";
  return (
    <Card
      title={title}
      description={`${decision.project ?? "Project not known"} · ${since}`}
      actions={<StatusPill status={risk.label} tone={risk.tone} />}
    >
      <div className={s.command}>
        <code>{command}</code>
        <CopyIconButton value={command} label="command" size={32} />
      </div>
      <Anchor
        component={Link}
        to={"/run" as never}
        search={{ id: decision.run_id } as never}
        fz="inherit"
      >
        Run {decision.run_id} · {decision.tracker} #{decision.issue}
      </Anchor>
    </Card>
  );
}

function summary(count: number): string {
  if (count === 0) return "Nothing is waiting for you.";
  return count === 1 ? "1 decision is waiting." : `${count} decisions are waiting.`;
}

export function NeedsYou() {
  const { data, error, refetch } = useQuery({
    queryKey: ["factory", "decisions"],
    queryFn: ({ signal }) => readFactory<Decisions>("decisions", signal),
    refetchInterval: EVERY,
  });
  useEffect(() => {
    if (data) usePerson.setState(data.person);
  }, [data]);

  const decisions = data?.data.decisions;
  return (
    <div className={s.page}>
      <Page title="Needs you" sub={decisions ? summary(decisions.length) : undefined}>
        {error && data ? (
          <Callout tone="warn" title="Could not refresh" role="alert">
            This is what was read {formatDateTime(data.readAt)}.
          </Callout>
        ) : null}
        {error && !data ? (
          <LoadError error={error} what="decisions" onRetry={() => void refetch()} />
        ) : null}
        {!data && !error ? <CardSkeleton label="Reading the decisions" /> : null}
        {decisions?.length === 0 ? (
          <EmptyState
            title="No decisions waiting"
            body="Decisions appear here when a run cannot go on without you."
          />
        ) : null}
        {decisions?.map((decision) => (
          <DecisionCard key={decision.run_id} decision={decision} />
        ))}
        {data ? <p className={s.quiet}>Read {formatDateTime(data.readAt)}</p> : null}
      </Page>
    </div>
  );
}
