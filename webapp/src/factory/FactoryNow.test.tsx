import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import fixture from "./fixtures/now.json";
import { durationText, estimateText } from "./nowText";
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
const read = () => screen.findByText(fixture.data.summary.sentence);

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
    expect(totals.getByText("$6.42")).toBeTruthy();
    expect(totals.getByText("4 calls have no cost")).toBeTruthy();
  });

  it("shows each moving run with its command and link, and says what is not known", async () => {
    open(fixture);
    await read();
    const moving = region("Moving now");
    expect(moving.getByText("Round invoice totals per line")).toBeTruthy();
    expect(moving.getByText("In progress · Writing the change")).toBeTruthy();
    expect(moving.getByText("implementer · claude")).toBeTruthy();
    expect(
      moving.getByText(
        "Whole run: 33 min 0 s of active work, estimated 25 min to 45 min from 12 earlier runs; 5 min to 15 min of active work left",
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
    expect(moving.getByText("expected cost not known, 3 calls have no cost")).toBeTruthy();
  });

  it("lists what waits, is queued, is held and is shared, and how many more there are", async () => {
    open(fixture);
    await read();
    const yours = region("Waiting on you");
    expect(yours.getByText("Decide the technical plan")).toBeTruthy();
    expect(yours.getByText("Risk not known")).toBeTruthy();
    expect(yours.getByText(/Waiting since: not known/)).toBeTruthy();
    const queue = region("Queued");
    expect(queue.getByText("Waits for run 43, which it depends on.")).toBeTruthy();
    expect(queue.getByText("and 12 more")).toBeTruthy();
    expect(region("Held").getByText(fixture.data.held.items[0].command)).toBeTruthy();
    const work = region("Shared work");
    expect(work.getByRole("link", { name: "run 44" }).getAttribute("href")).toBe("/app/run?id=44");
    expect(work.getByText(/No run is waiting/)).toBeTruthy();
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
        shared_work: none,
      },
    });
    await read();
    for (const words of [
      "No runs are moving",
      "Nothing is waiting for you",
      "Nothing is queued",
      "Nothing is held",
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
    expect(durationText(95)).toBe("1 min 35 s");
    expect(durationText(7500)).toBe("2 h 5 min");
    expect(estimateText(1500, 5400)).toBe("25 min to 1 h 30 min");
  });
});
