import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import { durationText, rangeText } from "./common";
import fixture from "./fixtures/now.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown) {
  const fetch = vi.fn(async () => new Response(JSON.stringify(body)));
  vi.stubGlobal("fetch", fetch);
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider
            router={buildRouter(createMemoryHistory({ initialEntries: ["/app/now"] })) as never}
          />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { client, fetch };
}

const region = (name: string) => within(screen.getByRole("region", { name }));
const read = () => screen.findByText("Spent today");

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("Factory now", () => {
  it("shows the summary, the counts and today's spend with the calls it leaves out", async () => {
    open(fixture);
    await read();
    const totals = region("Totals");
    expect(totals.getByText("14")).toBeTruthy();
    expect(totals.getByText("$11.04")).toBeTruthy();
    expect(totals.getByText("known part: 6 of 54 calls have no cost")).toBeTruthy();
    expect(totals.getByText("Failed")).toBeTruthy();
  });

  it("shows each moving run with its command and link, and says what is not known", async () => {
    open(fixture);
    await read();
    const moving = region("Moving now");
    expect(moving.getByText("Round invoice totals per line")).toBeTruthy();
    expect(moving.getByText("In progress · Writing the change")).toBeTruthy();
    expect(moving.getByText("implementer · claude-writer")).toBeTruthy();
    expect(
      moving.getByText(
        "Whole run: 33 min of active work, estimate 25 min to 45 min (12 earlier runs); 5 min to 15 min left",
      ),
    ).toBeTruthy();
    expect(moving.getByText("$1.18")).toBeTruthy();
    expect(moving.getByText(fixture.data.moving.items[0].command)).toBeTruthy();
    const link = moving.getByRole("link", { name: "Run 44 · billing #219" });
    expect(link.getAttribute("href")).toBe("/app/run?id=44");
    // The second run has no title, role, provider, estimate or cost.
    expect(moving.getByText("booking #61")).toBeTruthy();
    expect(moving.getByText("Role not known · Provider not known")).toBeTruthy();
    expect(moving.getByText("Estimate of active work not known")).toBeTruthy();
    expect(moving.getByText("not known")).toBeTruthy();
    expect(moving.getByText("expected cost not known, 3 of 3 calls have no cost")).toBeTruthy();
    expect(moving.getByText("The same test failed 3 times in this run.")).toBeTruthy();
    expect(moving.getAllByText("Stuck")).toHaveLength(1);
  });

  it("folds the cancel command away under a line that says what it does", async () => {
    open(fixture);
    await read();
    const fold = region("Moving now").getAllByText("Cancel this run")[0].closest("details");
    expect(fold?.open).toBe(false);
    expect(fold?.textContent).toMatch(
      /this cannot be undone\. Money already spent stays spent\..*run cancel 44/,
    );
  });

  it("lists what waits, is queued, is held, has failed and is shared", async () => {
    open(fixture);
    await read();
    const yours = region("Waiting on you");
    expect(yours.getByText("Decide the technical plan")).toBeTruthy();
    expect(yours.getByText("Needs attention: high")).toBeTruthy();
    expect(yours.getByText(/since not known/)).toBeTruthy();
    const queue = region("Queued");
    expect(queue.getByText("No new run starts while 3 decisions are open.")).toBeTruthy();
    expect(queue.getByText("Waits for run 43, which it depends on.")).toBeTruthy();
    expect(queue.getByText("and 12 more")).toBeTruthy();
    const held = region("Held");
    expect(held.getByText(fixture.data.held.items[0].command)).toBeTruthy();
    expect(held.getByText(fixture.data.held.items[0].reason.binds)).toBeTruthy();
    expect(held.getByRole("link", { name: "Decide it on Needs you" })).toBeTruthy();
    const broken = region("Failed");
    expect(broken.getByText("The tests failed and no tries are left.")).toBeTruthy();
    expect(broken.getByRole("link", { name: "Run 42 · billing #217" })).toBeTruthy();
    const overlaps = region("Overlaps");
    expect(overlaps.getByText("Runs 44 and 41 change the same 2 files.")).toBeTruthy();
    expect(overlaps.getByRole("link", { name: "run 41" })).toBeTruthy();
    const trouble = region("Provider trouble");
    expect(trouble.getByText(/codex: Rate limited/)).toBeTruthy();
    expect(trouble.queryByText(/claude/)).toBeNull();
    const work = region("Shared work");
    expect(work.getByRole("link", { name: "run 44" }).getAttribute("href")).toBe("/app/run?id=44");
    expect(work.getByText(/No run is waiting/)).toBeTruthy();
  });

  it("says at the top that new work is paused, only when it is", async () => {
    open(fixture);
    await read();
    expect(screen.getByText(`New work is paused: ${fixture.data.new_work.sentence}`)).toBeTruthy();
    cleanup();
    open({ ...fixture, data: { ...fixture.data, new_work: null } });
    await read();
    expect(screen.queryByText(/New work is paused/)).toBeNull();
  });

  it("says nothing about stuck runs when none is marked", async () => {
    const items = fixture.data.moving.items.map((run) => ({ ...run, stuck: null }));
    open({ ...fixture, data: { ...fixture.data, moving: { items, total: 2 } } });
    await read();
    expect(screen.queryByText(/stuck/i)).toBeNull();
  });

  it("says when a list is empty", async () => {
    const none = { items: [], total: 0 };
    open({
      ...fixture,
      data: {
        ...fixture.data,
        moving: none,
        waiting_on_you: none,
        queued: none,
        held: none,
        failed: none,
        overlaps: none,
        providers: [],
        shared_work: none,
      },
    });
    await read();
    for (const words of [
      "No runs are moving",
      "Nothing is waiting on you",
      "Nothing is queued",
      "Nothing is held",
      "No failed runs recorded",
      "No overlapping files recorded",
      "No provider trouble recorded",
      "No shared work is held",
    ]) {
      expect(screen.getByText(words)).toBeTruthy();
    }
  });

  it("gives many moving runs a row each", async () => {
    const [first] = fixture.data.moving.items;
    const items = Array.from({ length: 12 }, (_, i) => ({ ...first, run_id: 100 + i }));
    open({ ...fixture, data: { ...fixture.data, moving: { items, total: 30 } } });
    await read();
    const moving = region("Moving now");
    expect(moving.getAllByRole("listitem")).toHaveLength(12);
    expect(moving.getByText("and 18 more")).toBeTruthy();
  });

  it("counts on the time in a step, and keeps the value read when a refresh fails", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    const { client, fetch } = open(fixture);
    await read();
    expect(screen.getByText("21 min 0 s")).toBeTruthy();
    vi.setSystemTime(Date.now() + 5000);
    expect(await screen.findByText("21 min 5 s", {}, { timeout: 2000 })).toBeTruthy();

    fetch.mockRejectedValue(new Error("down"));
    await act(() => client.refetchQueries());
    expect(await screen.findByText("Could not refresh")).toBeTruthy();
    expect(screen.getByText("21 min 0 s")).toBeTruthy();
    expect(screen.getByText("Round invoice totals per line")).toBeTruthy();
  });

  it("offers to try again when nothing was read", async () => {
    open({ version: 1, error: { code: "broken", message: "The records could not be read." } });
    expect(await screen.findByRole("button", { name: /try again|retry/i })).toBeTruthy();
  });

  it("writes durations and estimates in words", () => {
    expect(durationText(null)).toBe("not known");
    expect(durationText(95, { seconds: true })).toBe("1 min 35 s");
    expect([45, 420, 3600, 7500, 90000].map((s) => durationText(s))).toEqual([
      "45 s",
      "7 min",
      "1 h",
      "2 h 5 min",
      "1 d 1 h",
    ]);
    expect(rangeText({ low_seconds: 1500, high_seconds: 5400 })).toBe("25 min to 1 h 30 min");
  });
});
