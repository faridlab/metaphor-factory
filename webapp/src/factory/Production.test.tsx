import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import decisions from "./fixtures/decisions.json";
import fixture from "./fixtures/production.json";
import type { Production } from "./production.types";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

const data = fixture.data as unknown as Production;
const [incident] = data.open.items;

const changed = (part: Partial<Production>) => ({ ...fixture, data: { ...data, ...part } });

function open(body: unknown, status = 200) {
  const fetch = vi.fn(
    async (address: string) =>
      new Response(JSON.stringify(address.endsWith("decisions") ? decisions : body), { status }),
  );
  vi.stubGlobal("fetch", fetch);
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider
            router={
              buildRouter(createMemoryHistory({ initialEntries: ["/app/production"] })) as never
            }
          />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { client, fetch };
}

const region = (name: string) => within(screen.getByRole("region", { name }));
/** Inside the open incident: a closed one holds parts of the same names, folded. */
const part = (name: string) =>
  within(region("Incident 3 · invoices").getByRole("region", { name }));
const read = () => screen.findByRole("region", { name: "Watcher" });
const target = (name: string) => within(region("What is watched").getByRole("listitem", { name }));

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("Production", () => {
  it("says that the watcher runs, what customers get, and the state of each target", async () => {
    open(fixture);
    await read();
    expect(region("Watcher").getByText("Watching. Last reading 12 s ago.")).toBeTruthy();
    expect(region("Watcher").getByText("invoices does not answer properly yet.")).toBeTruthy();
    expect(region("Incident 3 · invoices").getByText("30 min")).toBeTruthy();
    expect(screen.queryByRole("region", { name: "While nothing is read" })).toBeNull();
    expect(target("invoices").getByText("Failing")).toBeTruthy();
    expect(target("rate-quotes").getByText("Healthy")).toBeTruthy();
    expect(target("rate-quotes").getByText(/version not known/)).toBeTruthy();
    expect(target("invoices-test").getByText(/at most once in 24 hours/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "What agents may do alone" })).toBeTruthy();
  });

  it("keeps facts, the estimate, what waits, what was done and what is still wrong apart", async () => {
    open(fixture);
    await read();
    const known = part("What is known");
    expect(known.getByText("Cause: a model's estimate, not verified")).toBeTruthy();
    expect(known.getByText(/Written by a model/)).toBeTruthy();
    const waiting = part("Waiting on you");
    expect(waiting.getByText(/The database is kept/)).toBeTruthy();
    expect(waiting.getByText("Which later fixes would be removed is not known.")).toBeTruthy();
    expect(waiting.getByText(/everything written since is lost/)).toBeTruthy();
    expect(waiting.getByRole("link", { name: "Decide it on Needs you" })).toBeTruthy();
    expect(part("Done").getByText("Nothing has been done to the service.")).toBeTruthy();
    const customers = part("For customers");
    expect(customers.getByText("Still wrong for customers: not known.")).toBeTruthy();
    expect(customers.getByText(/No message to customers is recorded/)).toBeTruthy();
    expect(part("Notices to you").getByText(/Not delivered yet.*2 tries/)).toBeTruthy();
    const after = part("After this incident");
    expect(after.getByText("Bug for this incident: state not known")).toBeTruthy();
    expect(after.getByText("Ticket billing #221 in the tracker")).toBeTruthy();
  });

  it("offers no second place to decide", async () => {
    open(fixture);
    await read();
    const page = screen.getByRole("main");
    expect(page.textContent).not.toMatch(/recovery approve|hotfix start|recovery show/);
    for (const name of [/approve/i, /cancel/i, /go back/i, /start/i]) {
      expect(within(page).queryByRole("button", { name })).toBeNull();
    }
  });

  it("states the limits of production and links to all the rules", async () => {
    open(fixture);
    await read();
    const limits = region("What happens in production");
    expect(limits.getByText("Waits for a signed approval")).toBeTruthy();
    expect(limits.getByRole("link", { name: "What agents may do alone" })).toBeTruthy();
  });

  it("shows closed incidents in one line each, with who approved what", async () => {
    open(fixture);
    await read();
    const closed = region("Closed incidents");
    expect(closed.getByText("Closed in the last 7 days, newest first.")).toBeTruthy();
    expect(closed.getByText(/Fixed by run 36, approved/)).toBeTruthy();
    expect(closed.getByText(/Restarted under the standing rule/)).toBeTruthy();
    expect(closed.getByText(/Production deployment approved by Owner with Touch ID/)).toBeTruthy();
    expect(closed.getByText("The fix is in main: Done")).toBeTruthy();
    expect(closed.getByText("Cause not known.")).toBeTruthy();
  });

  it("says a settling service answers again, apart from what is still wrong", async () => {
    const settling = {
      ...incident,
      state: { code: "settling", sentence: "Settling: it answers again and is still watched." },
      answers_again_at: "2027-01-02T04:30:00Z",
      still_wrong: { sentence: "212 invoices have a wrong total." },
    };
    open(changed({ open: { items: [settling], total: 3 } }));
    await read();
    const customers = part("For customers");
    expect(customers.getByText(/answers again since .* a time not known/)).toBeTruthy();
    expect(
      customers.getByText("Still wrong for customers: 212 invoices have a wrong total."),
    ).toBeTruthy();
    expect(screen.getByText("and 2 more")).toBeTruthy();
  });

  it("ends a sentence once when the service sends it with its full stop", async () => {
    const state = {
      code: "stopped",
      sentence: "The watcher stopped. No new readings are available.",
    };
    const health = { code: "failing", sentence: "A service check failed." };
    const [first] = data.targets.items;
    const closed = data.closed.items.find((one) => one.fix);
    if (!closed?.fix) throw new Error("the example has no fixed incident");
    const done = { ...closed.fix.steps.items[0], sentence: "The change needs approval." };
    const fix = { ...closed.fix, steps: { items: [{ ...done, method: "touch-id" }], total: 1 } };
    open(
      changed({
        watcher: { ...data.watcher, state },
        targets: { items: [{ ...first, health }], total: 1 },
        closed: { items: [{ ...closed, fix }], total: 1 },
      }),
    );
    await read();
    expect(
      region("Watcher").getByText(/No new readings are available\. Last reading: /),
    ).toBeTruthy();
    expect(target(first.name).getByText(/Last seen a service check failed, /)).toBeTruthy();
    expect(screen.getByRole("main").textContent).toMatch(
      /The change needs approval( by [^.]+)? with Touch ID/,
    );
    expect(screen.getByRole("main").textContent).not.toContain("..");
  });

  it("never shows a healthy target when the watcher is quiet or stopped", async () => {
    const heartbeat_at = "2027-01-02T04:00:00Z";
    open(changed({ watcher: { ...data.watcher, heartbeat_at }, open: { items: [], total: 0 } }));
    await read();
    expect(region("Watcher").getByText(/gone quiet.*not known/)).toBeTruthy();
    expect(region("What is watched").queryByText("Healthy")).toBeNull();
    expect(screen.getByText(/one may have started since/)).toBeTruthy();
    expect(region("While nothing is read").getByText("Cannot be noticed")).toBeTruthy();
    expect(target("invoices").getByText(/No fresh reading\. Last seen failing/)).toBeTruthy();
    cleanup();
    const state = { code: "stopped", sentence: "The watcher has stopped" };
    open(changed({ watcher: { ...data.watcher, state } }));
    await read();
    expect(region("What is watched").queryByText("Healthy")).toBeNull();
    expect(screen.getByText("Open when last recorded. Its state now is not known.")).toBeTruthy();
    expect(part("For customers").getByText(/answers now is not known/)).toBeTruthy();
  });

  it("lists the later fixes a way back removes when the program supplies them", async () => {
    const sentence = "The fix for incident 2, released in 2.3.1, is removed too.";
    const goes_with_it = { items: [{ sentence, incident: 2, run_id: 36 }], total: 1 };
    const step = incident.step && { ...incident.step, goes_with_it };
    open(changed({ open: { items: [{ ...incident, step }], total: 1 } }));
    await read();
    const waiting = part("Waiting on you");
    expect(waiting.getByText(/The fix for incident 2/)).toBeTruthy();
    expect(waiting.queryByText(/would be removed is not known/)).toBeNull();
  });

  it("shows a watcher the owner switched off with its reason", async () => {
    const state = { code: "off", sentence: "The watcher is switched off" };
    const off_reason = "Planned maintenance of the server.";
    open(changed({ watcher: { ...data.watcher, state, off_reason } }));
    await read();
    const watcher = region("Watcher");
    expect(watcher.getByText(/^The watcher is switched off\./)).toBeTruthy();
    expect(watcher.getByText(`Switched off: ${off_reason}`)).toBeTruthy();
    expect(region("What is watched").queryByText("Healthy")).toBeNull();
  });

  it("shows a watcher that stopped answering as quiet, with no reason to give", async () => {
    const heartbeat_at = "2027-01-02T04:00:00Z";
    open(changed({ watcher: { ...data.watcher, heartbeat_at } }));
    await read();
    expect(region("Watcher").getByText(/^The watcher has gone quiet/)).toBeTruthy();
    expect(region("Watcher").queryByText(/Switched off/)).toBeNull();
  });

  it("says nothing is watched yet", async () => {
    const none = { items: [], total: 0 };
    const watcher = {
      state: { code: "never_started", sentence: "The watcher was never started" },
      heartbeat_at: null,
      stale_after_seconds: null,
      off_reason: null,
      gaps: none,
      action: {
        label: "Start the watcher",
        refused: false,
        sentence: "Reads your checks until you stop it, and sends you notices.",
        command: "metaphor-factory --config ~/.metaphor-factory/factory.json watch run",
      },
    };
    open(changed({ watcher, targets: none, open: none, closed: none }));
    await read();
    expect(region("Nothing is watched yet").getAllByRole("listitem")).toHaveLength(3);
    expect(region("Watcher").getByText(/never started.*not known/)).toBeTruthy();
    expect(region("Watcher").getByText("Start the watcher").closest("details")?.open).toBe(false);
  });

  it("turns every target unknown when refreshes keep failing", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    const { client, fetch } = open(fixture);
    await read();
    fetch.mockRejectedValue(new Error("down"));
    await act(() => client.refetchQueries());
    expect(await screen.findByText("Could not refresh")).toBeTruthy();
    expect(target("rate-quotes").getByText("Healthy")).toBeTruthy();
    vi.setSystemTime(Date.now() + 300_000);
    expect(await screen.findByText(/gone quiet/, {}, { timeout: 2000 })).toBeTruthy();
    expect(target("rate-quotes").getByText("Not known")).toBeTruthy();
  });

  it("offers to try again when nothing was read", async () => {
    open({ version: 1, error: { code: "broken", message: "The records could not be read." } });
    expect(await screen.findByRole("button", { name: /try again|retry/i })).toBeTruthy();
  });

  it("has example data that agrees with the inbox", () => {
    const waiting = data.open.items.filter((i) => i.step?.state.code === "proposed");
    const items = decisions.data.groups.blocking.items.filter(
      (item) => item.source.code === "production",
    );
    expect(items).toHaveLength(waiting.length);
    for (const each of waiting) {
      const commands = items.flatMap((item) => item.options.map((o) => o.command ?? ""));
      expect(commands.some((c) => c.includes(`recovery approve ${each.id} `))).toBe(true);
    }
    for (const t of data.targets.items) {
      const failing = data.open.items.some((i) => i.target === t.name && i.state.code === "open");
      expect(t.health.code === "failing", t.name).toBe(failing);
    }
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    open({ version: 1, error: { code: "not_found", message: "There is no such address." } }, 404);
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByText("This was deleted or never existed")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
