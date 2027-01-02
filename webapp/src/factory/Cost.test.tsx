import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import decisions from "./fixtures/decisions.json";
import now from "./fixtures/now.json";
import fixture from "./fixtures/spend.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";
import type { Period, Spend, Sum } from "./spend.types";

const spend = fixture.data as unknown as Spend;
const { today, month } = spend.periods;

function open(body: unknown, inbox: unknown = decisions, at = "/app/cost", status = 200) {
  const answers = { spend: body, decisions: inbox };
  const fetch = vi.fn(async (address: string | URL | Request) => {
    const found = String(address).endsWith("/spend") ? answers.spend : answers.decisions;
    return new Response(JSON.stringify(found), { status });
  });
  vi.stubGlobal("fetch", fetch);
  setUpShell();
  const router = buildRouter(createMemoryHistory({ initialEntries: [at] }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider router={router as never} />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { client, answers, router };
}

const changed = (data: Partial<Spend>) => ({ ...fixture, data: { ...spend, ...data } });
const region = (name: string) => within(screen.getByRole("region", { name }));
const list = (name: string) => within(screen.getByRole("list", { name }));
const row = (name: string, of: RegExp) => {
  const found = list(name)
    .getAllByRole("listitem")
    .find((item) => of.test(item.textContent ?? ""));
  if (!found) throw new Error(`no row ${of} in ${name}`);
  return found;
};
const tab = (name: RegExp) => fireEvent.click(screen.getByRole("tab", { name }));
const read = () => screen.findByText("Stopped by a limit");
const text = () => screen.getByRole("main").textContent ?? "";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Cost", () => {
  it("says first what was spent today, what is not counted and what still stops it", async () => {
    open(fixture);
    await read();
    const card = region("Spend today");
    expect(card.getByText("$11.04")).toBeTruthy();
    expect(card.getByText("At most $13.96 of $25.00 left, counted on known costs.")).toBeTruthy();
    expect(card.getByText("Not counted: 6 calls by codex have no cost.")).toBeTruthy();
    expect(
      card.getByText(
        /What still stops that work: 80 calls per day \(54 used\); 30 calls per run; 4 h of provider time per run; and each call's timeout and the number of tries/,
      ),
    ).toBeTruthy();
    const providers = list("Known spend by provider").getAllByRole("listitem");
    expect(providers.map((one) => one.textContent)).toEqual([
      "claude-writer $6.10",
      "claude $4.94",
      "codex not known",
    ]);
  });

  it("shows today's groupings as the known part, unknown prices as not known", async () => {
    open(fixture);
    await read();
    for (const name of ["Spend today", "Cost by work"]) {
      expect(region(name).getByText("Today, 2027-01-02 · known part")).toBeTruthy();
    }
    expect(row("By tracker issue", /billing #212/).textContent).toContain(
      "Refund a partly paid invoice",
    );
    expect(row("By tracker issue", /billing #212/).textContent).toContain("1 run");
    expect(row("By tracker issue", /booking #61/).textContent).toContain("tokens not known");
    expect(row("By project", /Project not known/)).toBeTruthy();
    expect(
      screen.getByText(/2 checks whether a paused provider is back, cost not known/),
    ).toBeTruthy();
  });

  it("names the agent a role has, and says when the policy names none", async () => {
    open(fixture);
    await read();
    const roles = list("By role").getAllByRole("listitem");
    expect(row("By role", /backend-engineer/).textContent).toContain("not known");
    expect(roles.filter((one) => one.textContent?.includes("No named agent"))).toHaveLength(3);
    expect(roles.some((one) => /claude|codex/.test(one.textContent ?? ""))).toBe(false);
  });

  it("shows each model in the section named in the address", async () => {
    open(fixture, decisions, "/app/cost?section=models");
    await read();
    const unpriced = row("By model", /coding-large/);
    expect(unpriced.textContent).toContain("codex");
    expect(unpriced.textContent).toContain("Known spendnot known");
    expect(unpriced.textContent).toContain("6 without a cost");
    expect(unpriced.textContent).toContain("at least 410,000");
    expect(row("By model", /Model not known/)).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Spend today" })).toBeNull();
  });

  it("switches to this month, keeps it in the address and says there is no monthly budget", async () => {
    const { router } = open(fixture);
    await read();
    fireEvent.click(screen.getByRole("radio", { name: "This month" }));
    const card = await screen.findByRole("region", { name: "Spend this month" });
    expect(within(card).getByText("This month, 2027-01 · known part")).toBeTruthy();
    expect(card.textContent).toContain("$17.24 known");
    expect(card.textContent).toContain("86 calls");
    expect(card.textContent).toContain("There is no monthly budget.");
    expect(row("By tracker issue", /shipping #7/)).toBeTruthy();
    tab(/Models/);
    await screen.findByRole("region", { name: "Models in use" });
    expect(router.state.location.search).toEqual({ section: "models", period: "month" });
  });

  it("lists each limit with what it counts, how close it is and what happens", async () => {
    open(fixture);
    await read();
    tab(/Limits/);
    const limits = within(await screen.findByRole("region", { name: "Limits" }));
    expect(
      limits.getByText("At least $11.04 known used of $25.00; at most $13.96 left."),
    ).toBeTruthy();
    expect(limits.getByText("54 calls used of 80 calls; 26 calls left.")).toBeTruthy();
    expect(
      limits.getByText("Run 40 · billing #215: at least $4.02 known used of $4.00. Reached."),
    ).toBeTruthy();
    expect(limits.getAllByText("How close any one is: not known.")).toHaveLength(2);
    const after = region("When a limit is reached");
    expect(after.getByText(/Factory refuses the next call/)).toBeTruthy();
    expect(after.getByText(/starts the run again from the approved base/)).toBeTruthy();
    expect(screen.queryByRole("radio")).toBeNull();
  });

  it("keeps apart the same limit of two runs", async () => {
    const limit = spend.limits.items.find((one) => one.run);
    if (!limit?.run) throw new Error("the example has no run limit");
    const other = { ...limit, run: { ...limit.run, run_id: limit.run.run_id + 1 } };
    const error = vi.spyOn(console, "error");
    open(
      changed({ limits: { items: [limit, other], total: 2 } }),
      decisions,
      "/app/cost?section=limits",
    );
    const limits = within(await screen.findByRole("region", { name: "Limits" }));
    expect(limits.getAllByRole("listitem")).toHaveLength(2);
    expect(error.mock.calls.flat().join(" ")).not.toContain("same key");
    error.mockRestore();
  });

  it("shows a run stopped by a limit as the inbox words it, and decides nothing itself", async () => {
    open(fixture);
    await screen.findByText("Export invoices as a file", { selector: "p" });
    const stopped = region("Stopped by a limit");
    expect(
      stopped.getByText("Waiting on you: Should the run be allowed to spend more?"),
    ).toBeTruthy();
    expect(stopped.getByRole("link", { name: "Decide on Needs you" }).getAttribute("href")).toMatch(
      /^\/app\/?$/,
    );
    expect(screen.getByRole("main").querySelector("code")).toBeNull();
    expect(text()).not.toMatch(/Recommended|Raise the limit to|Release the hold|Cancel the run/);
  });

  it("does not claim that nothing is stopped when the inbox was not read", async () => {
    open(fixture, { version: 1, error: { code: "x", message: "no" } });
    await screen.findByText("Whether a run is stopped: not known.");
  });

  it("says when more rows exist than were sent", async () => {
    const more: Period = { ...today, by_issue: { ...today.by_issue, total: 11 } };
    open(changed({ periods: { today: more, month } }));
    await read();
    expect(region("Cost by work").getByText("and 3 more")).toBeTruthy();
  });

  it("warns first when today's limit is used up", async () => {
    const items = spend.limits.items.map((limit) =>
      limit.metric === "attempts" ? { ...limit, used: 80, reached: true } : limit,
    );
    open(changed({ limits: { items, total: items.length } }));
    await read();
    expect(screen.getByRole("alert").textContent).toMatch(
      /Today's limit is reached: 80 calls per day.*refuses the next call/,
    );
  });

  it("says that nothing is recorded, and that no limit is set", async () => {
    const none: Sum = {
      cost: { usd: 0, calls_with_cost: 0, calls_without_cost: 0 },
      running: 0,
      tokens: 0,
      calls_without_tokens: 0,
    };
    const list = { items: [], total: 0 };
    const blank = (period: Period): Period => ({
      ...period,
      total: none,
      account_checks: none,
      by_role: list,
      by_model: list,
      by_project: list,
      by_issue: list,
    });
    open(
      changed({
        periods: { today: blank(today), month: blank(month) },
        limits: list,
        when_reached: null,
      }),
      {
        ...decisions,
        data: {
          ...decisions.data,
          groups: { blocking: list, suggestions: list },
        },
      },
    );
    expect(await screen.findByText("No spend recorded yet")).toBeTruthy();
    expect(screen.getByText("No run is listed as stopped by a limit.")).toBeTruthy();
    expect(screen.queryByRole("list", { name: "By role" })).toBeNull();
    tab(/Limits/);
    expect(await screen.findByText(/^No limit is set/)).toBeTruthy();
  });

  it("keeps what was read when a refresh fails, and says how old it is", async () => {
    const { client, answers } = open(fixture);
    await read();
    expect(screen.getByText(/not an invoice\. Read /)).toBeTruthy();
    answers.spend = { version: 1, error: { code: "x", message: "no" } } as never;
    await act(() => client.refetchQueries({ queryKey: ["factory", "spend"] }));
    expect(await screen.findByText("Could not refresh")).toBeTruthy();
    expect(region("Spend today")).toBeTruthy();
  });

  it("is listed in its own group of the menu", async () => {
    open(fixture);
    await read();
    expect(screen.getByText("Improve")).toBeTruthy();
    expect(screen.getAllByRole("link", { name: "Cost" }).length).toBeGreaterThan(0);
  });
});

describe("the example spend", () => {
  const add = (sums: Sum[]) =>
    sums.reduce(
      (total, sum) => [
        total[0] + Math.round((sum.cost.usd ?? 0) * 100),
        total[1] + sum.cost.calls_with_cost,
        total[2] + sum.cost.calls_without_cost,
        total[3] + (sum.tokens ?? 0),
        total[4] + sum.calls_without_tokens,
      ],
      [0, 0, 0, 0, 0],
    );

  it("adds up to the same total in every grouping", () => {
    for (const period of [today, month]) {
      for (const list of [period.by_role, period.by_model, period.by_project, period.by_issue]) {
        expect(add(list.items)).toEqual(add([period.total]));
        expect(list.total).toBe(list.items.length);
      }
    }
  });

  it("tells the story the other files tell", () => {
    expect(today.total.cost).toEqual(now.data.spend_today);
    const held = now.data.held.items[0];
    const limit = spend.limits.items.find((l) => l.run?.run_id === held.run_id);
    expect(held.reason.binds).toContain(`$${limit?.used?.toFixed(2)}`);
    expect(held.reason.sentence).toContain(`$${limit?.limit.toFixed(2)}`);
    for (const run of [...now.data.moving.items, ...now.data.held.items]) {
      const row = today.by_issue.items.find(
        (i) => i.tracker === run.tracker && i.issue === run.issue,
      );
      expect(row?.title ?? run.title).toBe(run.title);
      if ("cost" in run) expect(row?.cost).toEqual(run.cost);
    }
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    open(
      { version: 1, error: { code: "not_found", message: "There is no such address." } },
      decisions,
      "/app/cost",
      404,
    );
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByText("This was deleted or never existed")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
