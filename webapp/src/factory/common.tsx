/** What the Factory's four pages share: words for unknown values, times and money, run names, commands and options. */
import { Anchor, VisuallyHidden } from "@mantine/core";
import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { CopyIconButton } from "@/components/form/CopyField";
import { LoadError } from "@/components/LoadError";
import { Callout } from "@/components/page/Callout";
import { Card } from "@/components/page/Card";
import { EmptyState, StatusPill } from "@/components/primitives";
import { formatDateTime, formatRelative } from "@/lib/format";
import {
  type Decisions,
  FactoryError,
  type Money,
  type NewWork,
  type Option,
  readFactory,
  type Who,
} from "./api";
import s from "./common.module.css";
import menu from "./menu.module.css";
import type { Now } from "./now.types";
import { type Only, type Work, workAddress } from "./workData";

/** How often a page asks again while it is in view. */
export const EVERY = 30_000;

export const NOT_KNOWN = "not known";

/** The service has no such address: this version does not send a page's data yet. Not for one record, like a run. */
const notSent = (error: unknown) => error instanceof FactoryError && error.status === 404;

/** How often a whole page asks again. Never, once the service has said it does not send that page's data. */
export const pageEvery = (query: { state: { data: unknown; error: unknown } }) =>
  !query.state.data && notSent(query.state.error) ? false : EVERY;

/** In place of a whole page that could not be read. */
export function PageLoadError({
  error,
  what,
  onRetry,
}: {
  error: unknown;
  what: string;
  onRetry: () => void;
}) {
  if (!notSent(error)) return <LoadError error={error} what={what} onRetry={onRetry} />;
  return (
    <Card role="status">
      <EmptyState
        compact
        title="Not available in this version yet"
        body="This version of the Factory does not send the data for this page. Nothing is wrong with your work."
      />
    </Card>
  );
}

/** "billing #212": enough to name a run that has no title. */
export const runLabel = (run: { tracker: string; issue: number }) => `${run.tracker} #${run.issue}`;

/** "Run 41 · billing #212": both numbers a person may be looking for. */
export const runNumbers = (run: { run_id: number; tracker: string; issue: number }) =>
  `Run ${run.run_id} · ${runLabel(run)}`;

/** A program's code or role as words: `not_started` reads "Not started". */
export function words(code: string): string {
  const spaced = code.replaceAll("_", " ");
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

/** "45 s", "21 min", "2 h 5 min", "3 d 4 h". With `seconds`, minutes keep their seconds, for a running clock. */
export function durationText(value: number | null, { seconds = false } = {}): string {
  if (value === null) return NOT_KNOWN;
  const whole = Math.max(0, Math.floor(value));
  if (whole < 60) return `${whole} s`;
  if (seconds && whole < 3600) return `${Math.floor(whole / 60)} min ${whole % 60} s`;
  const minutes = Math.round(whole / 60);
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return minutes % 60 ? `${hours} h ${minutes % 60} min` : `${hours} h`;
  return hours % 24 ? `${Math.floor(hours / 24)} d ${hours % 24} h` : `${Math.floor(hours / 24)} d`;
}

export const rangeText = (range: { low_seconds: number; high_seconds: number }) =>
  `${durationText(range.low_seconds)} to ${durationText(range.high_seconds)}`;

export const earlierRuns = (runs: number) =>
  runs === 1 ? "1 earlier run" : `${runs} earlier runs`;

export const dollars = (usd: number | null) => (usd === null ? NOT_KNOWN : `$${usd.toFixed(2)}`);

/** Said beside an amount that leaves some calls out, or null when every call has a cost. */
export function costNote(money: Money): string | null {
  const missing = money.calls_without_cost;
  if (missing === 0) return null;
  const calls = money.calls_with_cost + missing;
  const part = money.usd === null ? "" : "known part: ";
  return `${part}${missing} of ${calls} calls ${missing === 1 ? "has" : "have"} no cost`;
}

export const timeText = (iso: string | null) => (iso ? formatDateTime(iso) : NOT_KNOWN);

export const since = (moment: string | null) => (moment ? formatRelative(moment) : NOT_KNOWN);

/** The decisions, read once for the inbox and for the count in the menu. */
export function useDecisions() {
  return useQuery({
    queryKey: ["factory", "decisions"],
    queryFn: ({ signal }) => readFactory<Decisions>("decisions", signal),
    refetchInterval: EVERY,
  });
}

/** The live view, read once for its page and for the count in the menu. */
export function useNow() {
  return useQuery({
    queryKey: ["factory", "now"],
    queryFn: ({ signal }) => readFactory<Now>("now", signal),
    refetchInterval: EVERY,
  });
}

/** The board, read once for its page and, unfiltered, for the count in the menu. */
export function useWork(project: string | null, only: Only | null) {
  return useQuery({
    queryKey: ["factory", "work", project, only],
    queryFn: ({ signal }) => readFactory<Work>(workAddress(project, only), signal),
    refetchInterval: EVERY,
    // Another project's board stays, dimmed, until the chosen one has been read.
    placeholderData: keepPreviousData,
  });
}

/** A number beside a menu entry: what is shown and, where the figure alone says too little, what is read out. */
export function MenuNote({ shown, said, pill }: { shown: string; said?: string; pill?: boolean }) {
  return (
    <span className={pill ? menu.pill : menu.note}>
      {said ? (
        <>
          <span aria-hidden>{shown}</span>
          <VisuallyHidden> {said}</VisuallyHidden>
        </>
      ) : (
        shown
      )}
    </span>
  );
}

/** How urgently something needs a person's attention. It says nothing about how much is at stake. */
const ATTENTION = {
  high: { tone: "bad", label: "Needs attention: high" },
  medium: { tone: "warn", label: "Needs attention: medium" },
  low: { tone: "neutral", label: "Needs attention: low" },
  unknown: { tone: "neutral", label: "Needs attention: not known" },
} as const;

export function Attention({ risk }: { risk: "high" | "medium" | "low" | null | undefined }) {
  const shown = ATTENTION[risk ?? "unknown"];
  return <StatusPill status={shown.label} tone={shown.tone} />;
}

export function RunLink({ id, children }: { id: number; children: ReactNode }) {
  return (
    <Anchor component={Link} to={"/run" as never} search={{ id } as never} fz="inherit">
      {children}
    </Anchor>
  );
}

/** Where the one list of what needs the owner is, linked from wherever a page states such a rule. */
export function MayDoAloneLink() {
  return (
    <Anchor
      component={Link}
      to={"/team" as never}
      search={{ section: "actions" } as never}
      fz="inherit"
    >
      What agents may do alone
    </Anchor>
  );
}

export function NewWorkNotice({ newWork }: { newWork: NewWork | null | undefined }) {
  if (!newWork?.paused) return null;
  return <Callout tone="warn" title={`New work is paused: ${newWork.sentence}`} role="status" />;
}

export function CommandBox({ command, label }: { command: string; label: string }) {
  return (
    <div className={s.command}>
      <code>{command}</code>
      <CopyIconButton value={command} label={label} size={32} />
    </div>
  );
}

/** What a command the program sent without a sentence does, and whether it can be taken back. */
export function commandSays(command: string): string {
  if (command.includes(" console show ")) return "Shows the run in a terminal. Changes nothing.";
  if (command.includes(" run cancel ")) {
    return "Stops the run for good: this cannot be undone. Money already spent stays spent.";
  }
  if (command.includes(" queue resume ")) return "Lets the held run go on.";
  if (/ run (release|raise)-limit /.test(command)) {
    return "Starts the run again from the approved base; the unfinished work is archived.";
  }
  return "Changes the run. Read the command before you run it.";
}

/** A command folded away, with the line that says what it does above it. */
export function FoldedCommand({
  summary,
  command,
  label,
}: {
  summary: string;
  command: string;
  label: string;
}) {
  return (
    <details className={s.fold}>
      <summary>{summary}</summary>
      <p className={s.says}>{commandSays(command)}</p>
      <CommandBox command={command} label={label} />
    </details>
  );
}

export function whoText(who: Who | null | undefined): string | null {
  const parts = [who?.name, who?.role && words(who.role)].filter(Boolean);
  return parts.length ? `Who can decide: ${parts.join(", ")}` : null;
}

/**
 * Whether the program refuses this option now. The service says so itself; an answer from a version that does
 * not send the field yet is read the old way, by an option with no command whose sentence says it is not possible.
 */
const refused = (option: Option) =>
  (option as Option & { refused?: boolean }).refused ??
  (!option.command && /^(not possible|cannot be done)/i.test(option.sentence));

/** The ways to decide: what each does, the command to copy when there is one, and the one recommended. */
export function OptionList({
  options,
  note,
  about,
  cards,
}: {
  options: Option[];
  note?: string | null;
  /** What the options are about, to tell the copy buttons apart: "run 41". */
  about: string;
  /** A class that draws each option as a card: the recommended one comes first, a refused one is marked. */
  cards?: string;
}) {
  if (options.length === 0) {
    return <p className={s.says}>{note ?? "No options were sent."}</p>;
  }
  const variables = ["OPERATOR", "REASON"].filter((name) =>
    options.some((option) => option.command?.includes(`$${name}`)),
  );
  const shown = cards
    ? [...options].sort((a, b) => Number(!!b.recommended) - Number(!!a.recommended))
    : options;
  return (
    <>
      <ul
        className={cards ? `${s.options} ${cards}` : s.options}
        aria-label={`Options for ${about}`}
      >
        {shown.map((option) => (
          <li
            key={option.label}
            data-recommended={option.recommended || undefined}
            data-refused={(cards && refused(option)) || undefined}
          >
            <p className={s.label}>
              {option.label}
              {option.recommended ? <StatusPill status="Recommended" tone="good" /> : null}
              {cards && refused(option) ? (
                <StatusPill status="Not possible" tone="neutral" />
              ) : null}
            </p>
            {/* A card says what the option does first; the plain list leads with why it is recommended. */}
            {cards ? <p className={s.says}>{option.sentence}</p> : null}
            {option.recommended && option.reason ? (
              <p className={s.reason}>Why: {option.reason}</p>
            ) : null}
            {cards ? null : <p className={s.says}>{option.sentence}</p>}
            {option.command ? (
              // Only the recommended option's command is open: a list of seven open commands hides the choice.
              <details className={s.fold} open={option.recommended || undefined}>
                <summary>Command</summary>
                <CommandBox command={option.command} label={`command: ${option.label}, ${about}`} />
              </details>
            ) : null}
          </li>
        ))}
      </ul>
      {variables.length ? (
        <p className={s.says}>Set {variables.join(" and ")} in your shell before you paste.</p>
      ) : null}
    </>
  );
}
