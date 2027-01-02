/** The files of example data tell one story: a run has the same facts everywhere, and the totals add up. */
import { describe, expect, it } from "vitest";
import type { Decisions, InboxItem, Option } from "./api";
import decisionsFile from "./fixtures/decisions.json";
import knowledgeFile from "./fixtures/knowledge.json";
import intakeFile from "./fixtures/intake.json";
import nowFile from "./fixtures/now.json";
import productionFile from "./fixtures/production.json";
import qualityFile from "./fixtures/quality.json";
import releasesFile from "./fixtures/releases.json";
import runFile from "./fixtures/run.json";
import spendFile from "./fixtures/spend.json";
import teamFile from "./fixtures/team.json";
import toolsFile from "./fixtures/tools.json";
import workFile from "./fixtures/work.json";
import workspacesFile from "./fixtures/workspaces.json";
import type { Now } from "./now.types";
import type { RunAnswer } from "./oneRun.types";
import type { Production } from "./production.types";
import type { Releases } from "./releases.types";
import type { Spend } from "./spend.types";
import type { Team } from "./team.types";
import type { Work } from "./workData";
import type { Workspaces } from "./workspaces.types";

const decisions = decisionsFile.data as Decisions;
const now = nowFile.data as Now;
const work = workFile.data as Work;
const one = runFile.data as RunAnswer;
const production = productionFile.data as unknown as Production;
const releases = releasesFile.data as unknown as Releases;
const spend = spendFile.data as unknown as Spend;
const team = teamFile.data as unknown as Team;
const registry = workspacesFile.data as unknown as Workspaces;
const files = [
  decisionsFile,
  nowFile,
  workFile,
  runFile,
  productionFile,
  releasesFile,
  spendFile,
  teamFile,
  workspacesFile,
  knowledgeFile,
  intakeFile,
  toolsFile,
  qualityFile,
];

/** Every object anywhere inside a value. */
function objects(value: unknown): Record<string, unknown>[] {
  if (Array.isArray(value)) return value.flatMap(objects);
  if (typeof value !== "object" || value === null) return [];
  return [value as Record<string, unknown>, ...Object.values(value).flatMap(objects)];
}
const everything = objects(files.map((file) => file.data));
const waits = (kind: string) =>
  decisions.groups.blocking.items.filter((item) => item.kind === kind);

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
          /^metaphor-factory --config ~\/\.metaphor-factory\/factory\.json /,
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

  it("names one configuration file in every command and path", () => {
    expect(JSON.stringify(files)).not.toContain("factory.toml");
    for (const { command } of everything) {
      if (typeof command !== "string") continue;
      expect(command).toMatch(/^metaphor-factory --config ~\/\.metaphor-factory\/factory\.json /);
    }
  });

  it("claims no time of verification and no database effect nobody records", () => {
    const releaseItems = [...releases.prepared.items, ...releases.deployments.items];
    for (const item of releaseItems) expect(item.checked_at).toBeNull();
    for (const release of releases.prepared.items) expect(release.database).toBeNull();
    for (const repository of releases.weekly?.repositories.items ?? []) {
      expect(repository.checked_at).toBeNull();
    }
  });

  it("names as agent of a spend row only a named agent of some role", () => {
    const named = team.roles.items.flatMap((role) => (role.agent ? [role.agent.id] : []));
    for (const period of [spend.periods.today, spend.periods.month]) {
      const rows = period.by_role.items;
      for (const row of rows) if (row.agent !== null) expect(named).toContain(row.agent);
      expect(new Set(rows.map((row) => `${row.role} ${row.agent}`)).size).toBe(rows.length);
    }
  });

  it("lists incidents closed in the last 7 days, newest first", () => {
    const closed = production.closed.items.map((i) => Date.parse(i.closed_at ?? ""));
    expect(closed).toEqual([...closed].sort((a, b) => b - a));
    for (const at of closed) expect(readAt - at).toBeLessThanOrEqual(7 * 24 * 3600 * 1000);
  });

  it("offers no approval while a finding is open", () => {
    expect(one.findings.items.some((f) => f.state === "open")).toBe(true);
    const everywhere = [...options, ...one.commands].map((o) => o.command ?? "");
    expect(everywhere.filter((c) => c.includes("run approve 41"))).toEqual([]);
  });

  it("keeps the envelope's version", () => {
    for (const file of files) expect(file.version).toBe(1);
  });

  it("names one run, issue, title and incident the same way in every file", () => {
    const seen = new Map<string, unknown>();
    const same = (key: string, value: unknown) => {
      if (value === null || value === undefined) return;
      if (!seen.has(key)) seen.set(key, value);
      expect(value, key).toEqual(seen.get(key));
    };
    for (const each of everything) {
      const { run_id, tracker, issue, title, incident } = each;
      if (typeof run_id === "number") {
        same(`run ${run_id} tracker`, tracker);
        same(`run ${run_id} issue`, issue);
      }
      if (typeof tracker === "string" && typeof issue === "number") {
        same(`${tracker} #${issue} title`, title);
      }
      if (typeof incident === "number") same(`incident ${incident} run`, run_id);
    }
  });

  it("tells one story about what runs in production", () => {
    for (const target of production.targets.items) {
      const deployment = releases.deployments.items.find((d) => d.target === target.name);
      if (!deployment) continue;
      expect(deployment.version, target.name).toBe(target.version);
      expect(Date.parse(deployment.started_at ?? ""), target.name).toBeLessThan(
        Date.parse(target.deployed_at ?? ""),
      );
    }
    const [running] = releases.deployments.items;
    expect(releases.past.items[0].version).toBe(running.version);
    for (const release of releases.prepared.items) {
      expect(release.previous_version).toBe(running.version);
    }
    for (const incident of production.open.items) {
      if (incident.step?.state.code !== "proposed") continue;
      const deployment = releases.deployments.items.find((d) => d.target === incident.target);
      expect(deployment?.way_back?.offered).toBe(true);
      expect(deployment?.version).toBe(incident.step.from);
      expect(deployment?.previous_version).toBe(incident.step.to);
      // The program supplies this list on neither page.
      expect(deployment?.way_back?.removes_fixes).toBeNull();
      expect(incident.step.goes_with_it).toBeNull();
    }
  });

  it("has an item on Needs you for everything a page sends there", () => {
    const offered = releases.deployments.items.filter((d) => d.way_back?.offered);
    expect(waits("recovery_approval")).toHaveLength(offered.length);
    expect(waits("recovery_approval")).toHaveLength(
      production.open.items.filter((i) => i.step?.state.code === "proposed").length,
    );
    for (const release of releases.prepared.items) {
      if (release.state.code !== "waiting_for_approval") continue;
      const commands = waits("release_approval").flatMap((item) =>
        item.options.map((option) => option.command ?? ""),
      );
      expect(commands.some((command) => command.includes(release.digest))).toBe(true);
    }
    for (const limit of spend.limits.items) {
      if (limit.scope !== "run" || !limit.reached) continue;
      expect(waits("limit_hold").map((item) => item.run_id)).toContain(limit.run?.run_id);
    }
  });

  it("states one set of limits and one amount for today", () => {
    expect(spend.periods.today.total.cost).toEqual(now.spend_today);
    const set = (code: string) => team.limits.items.find((limit) => limit.code === code)?.value;
    const counted = (scope: string, metric: string) =>
      spend.limits.items.find((limit) => limit.scope === scope && limit.metric === metric)?.limit;
    expect(set("run_cost")).toBe(counted("run", "cost_usd"));
    expect(set("day_cost")).toBe(counted("day", "cost_usd"));
    expect(set("run_attempts")).toBe(counted("run", "attempts"));
    expect(set("day_attempts")).toBe(counted("day", "attempts"));
  });

  it("counts each space's work as the other pages do", () => {
    const parts = [...registry.workspaces.items, registry.unassigned];
    const total = (pick: (part: (typeof parts)[number]) => number | null) =>
      parts.reduce((n, part) => n + (pick(part) ?? 0), 0);
    expect(total((p) => p.runs_moving)).toBe(now.moving.total);
    expect(total((p) => p.decisions_waiting)).toBe(decisions.groups.blocking.total);
    expect(total((p) => p.spend_today.calls_with_cost)).toBe(now.spend_today.calls_with_cost);
    expect(total((p) => p.spend_today.calls_without_cost)).toBe(now.spend_today.calls_without_cost);
    expect(total((p) => p.spend_today.usd)).toBeCloseTo(now.spend_today.usd ?? 0);
    for (const workspace of registry.workspaces.items) {
      for (const space of workspace.spaces.items) {
        const row = spend.periods.today.by_project.items.find(
          (r) => r.workspace === workspace.name && r.project === space.name,
        );
        if (row) expect(space.spend_today, space.name).toEqual(row.cost);
      }
      const names = workspace.spaces.items.map((space) => space.name);
      for (const { from, to } of workspace.connections.items) {
        expect(names).toContain(from);
        expect(names).toContain(to);
      }
    }
    for (const pause of registry.paused.items) {
      expect(now.providers.find((p) => p.name === pause.name)?.retry_at).toBe(pause.retry_at);
    }
    for (const reach of registry.reaches?.items ?? []) {
      if (reach.incident === null) continue;
      expect(production.open.items.map((i) => i.id)).toContain(reach.incident);
    }
  });

  it("names the same substitute, and the same paused provider", () => {
    for (const role of team.roles.items) {
      const used = role.substitute_in_use;
      if (!used) continue;
      const run = now.moving.items.find((r) => r.run_id === used.run_id);
      expect(run?.provider).toBe(used.provider);
      expect(now.providers.find((p) => p.name === used.instead_of)?.retry_at).toBe(used.retry_at);
    }
  });
});
