import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import fixture from "./fixtures/run.json";
import { durationText } from "./oneRunText";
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

const loaded = () => screen.findByText("Waits for your decision.");

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("One run", () => {
  it("asks for the run in the address and shows its head and what is to decide", async () => {
    const { fetched } = open(fixture);
    await loaded();
    expect(String(fetched.mock.calls[0][0])).toMatch(/\/api\/v1\/runs\/41$/);
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(
      "Refund a partly paid invoice",
    );
    const about = region("About this run");
    expect(about.getByText("billing #212")).toBeTruthy();
    expect(about.getByText("harbour")).toBeTruthy();
    expect(about.getByText("1 h 40 min")).toBeTruthy();
    expect(about.getByText("1 h 30 min to 2 h 30 min, from 8 earlier runs")).toBeTruthy();
    expect(about.getByText("$3.71")).toBeTruthy();
    expect(about.getByText("2 of 21 calls have no cost")).toBeTruthy();
    const decision = region("Needs your decision");
    expect(decision.getByText("Something unusual needs your decision")).toBeTruthy();
    expect(decision.getByText("High risk")).toBeTruthy();
    expect(decision.getByText(/console show 41 --findings/)).toBeTruthy();
  });

  it("shows the steps, findings, evidence, messages and commands", async () => {
    open(fixture);
    await loaded();
    const steps = region("Steps");
    expect(steps.getByText("2 tries")).toBeTruthy();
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
    expect(
      region("What you can do").getByRole("button", { name: "Copy command: Approve" }),
    ).toBeTruthy();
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
        steps: { ...fixture.data.steps, total: 9 },
        findings: empty,
        evidence: empty,
        messages: { ...empty, open_disagreements: 0 },
        commands: [],
      },
    });
    await loaded();
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("billing #212");
    expect(region("About this run").getAllByText("not known")).toHaveLength(4);
    expect(screen.queryByRole("region", { name: "Needs your decision" })).toBeNull();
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
    expect(screen.getByText("Waits for your decision.")).toBeTruthy();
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
    expect(fetched).not.toHaveBeenCalled();
  });

  it("without a run, says where one is opened from and asks for nothing", async () => {
    const { fetched } = open(fixture, "/app/run");
    expect(await screen.findByText("No run chosen")).toBeTruthy();
    const main = within(screen.getByRole("main"));
    expect(main.getByRole("link", { name: "Work" }).getAttribute("href")).toBe("/app/work");
    expect(main.getByRole("link", { name: "Factory now" }).getAttribute("href")).toBe("/app/now");
    expect(fetched).not.toHaveBeenCalled();
  });

  it("writes durations", () => {
    expect([null, 45, 420, 3600, 6000].map(durationText)).toEqual([
      "not known",
      "45 s",
      "7 min",
      "1 h",
      "1 h 40 min",
    ]);
  });
});
