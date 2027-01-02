import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import fixture from "./fixtures/run.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown, address = "/app/run?id=41") {
  const fetched = vi.fn(async (_address: string) => new Response(JSON.stringify(body)));
  vi.stubGlobal("fetch", fetched);
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider
            router={buildRouter(createMemoryHistory({ initialEntries: [address] })) as never}
          />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { fetched, client };
}

const region = (name: string) => within(screen.getByRole("region", { name }));

/** What was asked for the run itself; the menu reads the decisions for its count on every page. */
const runAsks = (fetched: { mock: { calls: string[][] } }) =>
  fetched.mock.calls.map(([address]) => String(address)).filter((a) => a.includes("/runs/"));

const loaded = () => screen.findByText(fixture.data.run.state.sentence);

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("One run", () => {
  it("asks for the run in the address and shows its head and what is to decide", async () => {
    const { fetched } = open(fixture);
    await loaded();
    expect(runAsks(fetched)[0]).toMatch(/\/api\/v1\/runs\/41$/);
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
      "Refund a partly paid invoice",
    );
    const about = region("About this run");
    expect(about.getByText("Run 41 · billing #212")).toBeTruthy();
    expect(about.getByText("harbour")).toBeTruthy();
    expect(about.getByText("1 h 40 min")).toBeTruthy();
    expect(about.getByText("1 h 30 min to 2 h 30 min, from 8 earlier runs")).toBeTruthy();
    expect(about.getByText("$3.71")).toBeTruthy();
    expect(about.getByText("known part: 2 of 21 calls have no cost")).toBeTruthy();
    const decision = region("Waiting on you");
    expect(decision.getByText(fixture.data.run.decision.question)).toBeTruthy();
    expect(decision.getByText("Needs attention: high")).toBeTruthy();
    expect(decision.getByText(/Who can decide: Owner/)).toBeTruthy();
    expect(decision.getByText("Recommended")).toBeTruthy();
    for (const option of fixture.data.run.decision.options) {
      expect(decision.getByText(option.label)).toBeTruthy();
      if (option.command) expect(decision.getByText(option.command)).toBeTruthy();
    }
  });

  it("does not offer an approval that would be refused, and says why", async () => {
    open(fixture);
    await loaded();
    const decision = region("Waiting on you");
    const approve = decision.getByText("Approve").closest("li");
    expect(approve?.textContent).toContain("Not possible yet");
    expect(approve?.querySelector("code")).toBeNull();
    expect(screen.queryByText(/run approve/)).toBeNull();
    const can = region("What you can do");
    expect(can.getAllByRole("listitem")).toHaveLength(2);
    expect(can.getByText(/cannot be undone/)).toBeTruthy();
  });

  it("shows the stuck step with its ways out, and a finding with its reply and who decides", async () => {
    open(fixture);
    await loaded();
    const stuck = region("Stuck: Reviewing the change");
    expect(stuck.getByText(/The review did not pass 2 times in this run\./)).toBeTruthy();
    expect(stuck.getByText(/First failure .* · 2 failures/)).toBeTruthy();
    expect(stuck.getByText("Cost $1.02")).toBeTruthy();
    expect(stuck.getByText("known part: 1 of 6 calls has no cost")).toBeTruthy();
    expect(stuck.getByText("Leave it")).toBeTruthy();
    const findings = region("Findings");
    expect(
      findings.getByText("Implementer: The limit is checked by the payment service."),
    ).toBeTruthy();
    expect(findings.getByText("You decide: the reviewer and the builder disagree.")).toBeTruthy();
    expect(
      findings.getByText("Reject as wrong: A refund can be larger than what was paid"),
    ).toBeTruthy();
  });

  it("heads the run with where it stands, its work left and how far the steps are", async () => {
    open(fixture);
    await loaded();
    expect(screen.getByText("Stage: Approval")).toBeTruthy();
    expect(screen.getByRole("button", { name: "invoices" })).toBeTruthy();
    const about = region("About this run");
    expect(about.getByRole("heading", { name: "Active work left" })).toBeTruthy();
    expect(about.getByText("6 min to 1 h 6 min")).toBeTruthy();
    expect(region("Steps").getByText("3 of 5 steps done")).toBeTruthy();
    expect(region("Findings").getByText("2 of 3 open")).toBeTruthy();
    expect(region("Evidence").getByText("1 of 3 passed")).toBeTruthy();
  });

  it("puts the recommended way first, as a card, and marks a refused one", async () => {
    open(fixture);
    await loaded();
    const ways = within(screen.getByRole("list", { name: "Options for run 41" })).getAllByRole(
      "listitem",
    );
    expect(ways[0].textContent).toContain("Read the findings first");
    expect(ways.filter((way) => way.dataset.refused)).toHaveLength(1);
    expect(screen.getByText("Not possible")).toBeTruthy();
  });

  it("shows the steps, findings, evidence, messages and commands", async () => {
    open(fixture);
    await loaded();
    const steps = within(screen.getByRole("list", { name: "Steps" }));
    expect(steps.getAllByText("2 tries")).toHaveLength(2);
    expect(steps.getByText("Publishing the result")).toBeTruthy();
    expect(region("Findings").getByText("no description")).toBeTruthy();
    const evidence = region("Evidence")
      .getAllByRole("listitem")
      .map((row) => row.textContent);
    expect(evidence[0]).toContain("Failed");
    expect(evidence[1]).toContain("Not known");
    expect(evidence[1]).toContain("Recorded not known");
    expect(evidence[2]).toContain("Passed");
    const messages = region("Team messages");
    expect(messages.getByText("1 open disagreement")).toBeTruthy();
    expect(messages.getByText("no reason recorded")).toBeTruthy();
    expect(messages.getAllByRole("listitem")[0].textContent).toContain("reviewer to implementer");
  });

  it("says what is not known, what is empty and how many more there are", async () => {
    const empty = { items: [], total: 0 };
    open({
      ...fixture,
      data: {
        ...fixture.data,
        run: {
          ...fixture.data.run,
          title: null,
          project: null,
          estimate: null,
          cost: { usd: null, calls_with_cost: 0, calls_without_cost: 0 },
          cost_estimate: null,
          decision: null,
          held: { code: "limit", sentence: "The daily spending limit stopped the work." },
        },
        steps: {
          items: fixture.data.steps.items.map((step) => ({ ...step, stuck: null })),
          total: 9,
        },
        findings: empty,
        evidence: empty,
        messages: { ...empty, open_disagreements: 0 },
        commands: [],
      },
    });
    await loaded();
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("billing #212");
    expect(region("About this run").getAllByText("not known")).toHaveLength(4);
    expect(screen.queryByRole("region", { name: "Waiting on you" })).toBeNull();
    expect(screen.queryByText(/stuck/i)).toBeNull();
    // Some steps were not sent, so how far they are is not claimed.
    expect(screen.queryByText(/steps done/)).toBeNull();
    expect(screen.getByText("The daily spending limit stopped the work.")).toBeTruthy();
    expect(region("Steps").getByText("and 4 more")).toBeTruthy();
    expect(screen.getByText("Checked: there are no findings.")).toBeTruthy();
    expect(screen.getByText("No evidence recorded.")).toBeTruthy();
    expect(screen.getByText("No messages between the team.")).toBeTruthy();
    expect(screen.getByText("There is nothing to do for this run.")).toBeTruthy();
  });

  it("keeps the last answer with a warning when a refresh fails", async () => {
    const { client } = open(fixture);
    await loaded();
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("offline");
      }),
    );
    await client.refetchQueries();
    expect(await screen.findByText("Could not refresh")).toBeTruthy();
    expect(screen.getByText(fixture.data.run.state.sentence)).toBeTruthy();
  });

  it("offers to try again when nothing could be read", async () => {
    open("not an answer");
    expect(await screen.findByRole("button", { name: /try again/i })).toBeTruthy();
  });

  it("shows the program's own error as a plain message", async () => {
    open(
      { version: 1, error: { code: "not_found", message: "There is no run 99." } },
      "/app/run?id=99",
    );
    expect(await screen.findByText("Run not found")).toBeTruthy();
    expect(screen.getByText("There is no run 99.")).toBeTruthy();
  });

  it.each(["abc", "1.5", "-2", ""])("does not ask for the run number %j", async (id) => {
    const { fetched } = open(fixture, `/app/run?id=${id}`);
    expect(await screen.findByText("This is not a run number")).toBeTruthy();
    expect(runAsks(fetched)).toEqual([]);
  });

  it("without a run, says where one is opened from and asks for nothing", async () => {
    const { fetched } = open(fixture, "/app/run");
    expect(await screen.findByText("No run chosen")).toBeTruthy();
    const main = within(screen.getByRole("main"));
    expect(main.getByRole("link", { name: "Work" }).getAttribute("href")).toBe("/app/work");
    expect(main.getByRole("link", { name: "Factory now" }).getAttribute("href")).toBe("/app/now");
    expect(runAsks(fetched)).toEqual([]);
  });
});
