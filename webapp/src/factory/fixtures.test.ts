/** The four files of example data tell one story: a run has the same facts everywhere, and the totals add up. */
import { describe, expect, it } from "vitest";
import type { Decisions, InboxItem, Option } from "./api";
import decisionsFile from "./fixtures/decisions.json";
import nowFile from "./fixtures/now.json";
import runFile from "./fixtures/run.json";
import workFile from "./fixtures/work.json";
import type { Now } from "./now.types";
import type { RunAnswer } from "./oneRun.types";
import type { Work } from "./workData";

const decisions = decisionsFile.data as Decisions;
const now = nowFile.data as Now;
const work = workFile.data as Work;
const one = runFile.data as RunAnswer;

const readAt = Date.parse(nowFile.read_at);
const inbox = [...decisions.groups.blocking.items, ...decisions.groups.suggestions.items];
const inboxRuns = inbox.filter((item): item is Required<InboxItem> => item.run_id !== undefined);
const cards = work.stages.flatMap((stage) => stage.items.map((run) => ({ ...run, column: stage })));

type Facts = Record<string, unknown> & { run_id: number };

/** Every place a run is listed, with the file it is in. */
const listed: Facts[] = [
  ...inboxRuns,
  ...now.moving.items,
  ...now.waiting_on_you.items,
  ...now.queued.items,
  ...now.held.items,
  ...now.failed.items,
  ...cards,
  one.run,
] as unknown as Facts[];

const stateOfCard = (card: (typeof cards)[number]) => {
  if (card.decision) return "waiting";
  if (card.held) return "held";
  if (card.state?.code === "failed") return "failed";
  if (card.column.code === "waiting") return "queued";
  return card.column.code === "approved" ? "approved" : "moving";
};

const options: Option[] = [
  ...inbox.flatMap((item) => item.options),
  ...(one.run.decision?.options ?? []),
  ...one.steps.items.flatMap((step) => step.stuck?.options ?? []),
  ...one.findings.items.flatMap((finding) => finding.options ?? []),
];

describe("the example data", () => {
  it("gives a run the same facts in every file", () => {
    const seen = new Map<string, unknown>();
    for (const run of listed) {
      for (const fact of ["tracker", "issue", "title", "project", "workspace", "risk"]) {
        if (!(fact in run)) continue;
        const key = `${run.run_id} ${fact}`;
        if (!seen.has(key)) seen.set(key, run[fact]);
        expect(run[fact], key).toEqual(seen.get(key));
      }
    }
  });

  it("puts each run in one state, the same on every page", () => {
    const expected: [string, { run_id: number }[]][] = [
      ["moving", now.moving.items],
      ["waiting", now.waiting_on_you.items],
      ["waiting", inboxRuns.filter((item) => item.kind === "run_decision")],
      ["held", now.held.items],
      ["held", inboxRuns.filter((item) => item.kind === "limit_hold")],
      ["queued", now.queued.items],
      ["failed", now.failed.items],
    ];
    for (const [state, runs] of expected) {
      for (const { run_id } of runs) {
        const card = cards.find((c) => c.run_id === run_id);
        expect(card && stateOfCard(card), `run ${run_id}`).toBe(state);
      }
    }
  });

  it("says the same decision, stage, hold and stuck mark in every file", () => {
    for (const item of now.waiting_on_you.items) {
      const inboxItem = inboxRuns.find((i) => i.run_id === item.run_id);
      expect(inboxItem?.decision).toEqual(item.decision);
      expect(inboxItem?.waiting_since).toBe(item.waiting_since);
      expect(cards.find((c) => c.run_id === item.run_id)?.decision).toEqual(item.decision);
    }
    for (const item of now.held.items) {
      expect(cards.find((c) => c.run_id === item.run_id)?.held).toEqual(item.reason);
      expect(inboxRuns.find((i) => i.run_id === item.run_id)?.decision).toEqual(item.reason);
    }
    for (const item of now.moving.items) {
      const card = cards.find((c) => c.run_id === item.run_id);
      expect(card?.column.code).toBe(item.stage.code);
      expect(card?.stuck).toEqual(item.stuck);
    }
    const mine = inboxRuns.find((i) => i.run_id === one.run.run_id);
    const card = cards.find((c) => c.run_id === one.run.run_id);
    expect(one.run.stage?.code).toBe(card?.column.code);
    expect(one.run.decision?.options).toEqual(mine?.options);
    expect(one.run.decision?.question).toBe(mine?.question);
    const stuck = one.steps.items.find((s) => s.stuck)?.stuck;
    expect(stuck).toMatchObject({ ...card?.stuck });
  });

  it("has totals that add up", () => {
    const { summary } = now;
    expect(summary.moving).toBe(now.moving.total);
    expect(summary.waiting_on_you).toBe(now.waiting_on_you.total);
    expect(summary.queued).toBe(now.queued.total);
    expect(summary.held).toBe(now.held.total);
    expect(summary.failed).toBe(now.failed.total);
    expect(inboxRuns.filter((i) => i.kind === "run_decision")).toHaveLength(
      now.waiting_on_you.total,
    );
    const open = work.stages.filter((s) => s.code !== "approved").reduce((n, s) => n + s.total, 0);
    const { moving, waiting_on_you, queued, held, failed } = now;
    expect(open).toBe(
      [moving, waiting_on_you, queued, held, failed].reduce((n, list) => n + list.total, 0),
    );
    expect(work.stages.find((s) => s.code === "waiting")?.total).toBe(queued.total);
    for (const group of [decisions.groups.blocking, decisions.groups.suggestions]) {
      expect(group.total).toBe(group.items.length);
    }
    expect(decisions.new_work).toEqual(now.new_work);
    const costs = [one.run.cost.usd, ...now.moving.items.map((run) => run.cost.usd)].reduce<number>(
      (sum, usd) => sum + (usd ?? 0),
      0,
    );
    expect(now.spend_today.usd).toBeGreaterThan(costs);
  });

  it("has times that can be", () => {
    const moments = JSON.stringify([decisions, now, work, one]).match(
      /"(since|waiting_since|held_since|failed_at|queued_at|updated_at|started_at|created_at|recorded_at|finished_at)":"[^"]+"/g,
    );
    for (const moment of moments ?? []) {
      expect(Date.parse(moment.split('":"')[1].slice(0, -1)), moment).toBeLessThanOrEqual(readAt);
    }
    for (const card of cards) {
      const waiting = inboxRuns.find((i) => i.run_id === card.run_id)?.waiting_since;
      if (waiting && card.in_stage_seconds !== null) {
        expect((readAt - Date.parse(waiting)) / 1000).toBe(card.in_stage_seconds);
      }
    }
    const worked = one.steps.items.reduce((n, s) => n + (s.duration_seconds ?? 0), 0);
    expect(one.run.active_seconds).toBe(worked);
    expect(one.run.elapsed_seconds).toBe((readAt - Date.parse(one.run.started_at ?? "")) / 1000);
  });

  it("offers commands that can be pasted, and at most one recommendation with its reason", () => {
    for (const option of options) {
      if (option.command) {
        expect(option.command).toMatch(
          /^metaphor-factory --config ~\/\.metaphor-factory\/factory\.toml /,
        );
        expect(option.command).not.toMatch(/[<>]/);
        if (option.command.includes("--operator")) {
          expect(option.command).toContain('--operator "$OPERATOR"');
        }
      }
      expect(option.sentence).toBeTruthy();
      if (option.recommended) expect(option.reason).toBeTruthy();
    }
    for (const item of inbox) {
      expect(item.options.filter((o) => o.recommended).length).toBeLessThanOrEqual(1);
      if (item.options.length === 0) expect(item.options_note).toBeTruthy();
    }
  });

  it("offers no approval while a finding is open", () => {
    expect(one.findings.items.some((f) => f.state === "open")).toBe(true);
    const everywhere = [...options, ...one.commands].map((o) => o.command ?? "");
    expect(everywhere.filter((c) => c.includes("run approve 41"))).toEqual([]);
  });

  it("keeps the envelope's version", () => {
    for (const file of [decisionsFile, nowFile, workFile, runFile]) expect(file.version).toBe(1);
  });
});
