import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import { dataAddress } from "./api";
import decisions from "./fixtures/decisions.json";
import fixture from "./fixtures/work.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";
import { workAddress } from "./workData";

function open(body: unknown, address = "/app/work", inbox: unknown = body) {
  const ask = vi.fn(
    async (asked: string) =>
      new Response(JSON.stringify(asked === dataAddress("decisions") ? inbox : body)),
  );
  vi.stubGlobal("fetch", ask);
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const history = createMemoryHistory({ initialEntries: [address] });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider router={buildRouter(history) as never} />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { ask, client, history };
}

const stage = (name: string) => within(screen.getByRole("region", { name }));
/** The last address of the board that was asked for; the menu and the notice ask for others. */
const asked = (ask: ReturnType<typeof open>["ask"]) =>
  [...ask.mock.calls].reverse().find(([address]) => /\/work(\?|$)/.test(address))?.[0];

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Work", () => {
  it("shows the stages in order, with totals and the cards", async () => {
    open(fixture);
    expect(await screen.findByText("21 open, 37 approved.")).toBeTruthy();
    const main = within(screen.getByRole("main"));
    expect(main.getAllByRole("region").map((r) => r.getAttribute("aria-label"))).toEqual(
      fixture.data.stages.map((s) => s.label),
    );
    const waiting = stage("Queued");
    expect(waiting.getByRole("heading").textContent).toBe("Queued14");
    expect(waiting.getByText("and 12 more")).toBeTruthy();
    expect(stage("Approved").getByText("and 36 more")).toBeTruthy();
    expect(stage("Checks").queryByText(/ more$/)).toBeNull();

    const approval = stage("Approval");
    const full = approval.getByRole("link", { name: /billing #212/ });
    expect(full.getAttribute("href")).toBe("/app/run?id=41");
    for (const words of [
      "Refund a partly paid invoice",
      "invoices · harbour",
      "Time in stage: 16 min",
      "Needs attention: high",
      "Waiting on you: The review requires changes: 2 findings are open.",
      "Stuck: The review did not pass 2 times in this run.",
    ]) {
      expect(within(full).getByText(words)).toBeTruthy();
    }
    expect(stage("In progress").getByText("implementer · claude-writer")).toBeTruthy();
  });

  it("says what is not known and leaves out what is not recorded", async () => {
    open(fixture);
    const bare = await screen.findByRole("link", { name: /shipping #9/ });
    expect(bare.textContent).toBe(
      "Run 35 · shipping #9Time in stage: not knownNeeds attention: lowWaiting on you: Approve the reviewed change",
    );
  });

  it("says when a stage and the projects are empty", async () => {
    open({
      ...fixture,
      data: {
        ...fixture.data,
        projects: { items: [], total: 0 },
        stages: [{ code: "review", label: "Review", items: [], total: 0 }],
      },
    });
    expect(await screen.findByText("No runs")).toBeTruthy();
    expect(screen.getByText("No projects recorded")).toBeTruthy();
  });

  it("says how many projects are not listed", async () => {
    open({ ...fixture, data: { ...fixture.data, projects: { items: ["invoices"], total: 4 } } });
    expect(await screen.findByText("and 3 more")).toBeTruthy();
  });

  it("asks for the chosen project and keeps it in the page's address", async () => {
    const { ask, history } = open(fixture);
    fireEvent.click(await screen.findByRole("button", { name: "rate-quotes" }));
    await waitFor(() => expect(asked(ask)).toBe(dataAddress("work?project=rate-quotes")));
    expect(history.location.search).toBe("?project=rate-quotes");
    expect(await screen.findByText("21 open, 37 approved in rate-quotes.")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "All projects" }));
    await waitFor(() => expect(history.location.search).toBe(""));
  });

  it("reads the project from the address it was opened with", async () => {
    const { ask } = open(fixture, "/app/work?project=invoices");
    const chip = await screen.findByRole("button", { name: "invoices" });
    expect(chip.getAttribute("aria-pressed")).toBe("true");
    expect(asked(ask)).toBe(dataAddress("work?project=invoices"));
  });

  it("keeps the last answer and warns when a refresh fails", async () => {
    const { ask, client } = open(fixture);
    await screen.findByText("21 open, 37 approved.");
    ask.mockRejectedValue(new TypeError("refused"));
    await client.refetchQueries();
    expect(await screen.findByText("Could not refresh")).toBeTruthy();
    expect(screen.getByRole("link", { name: /billing #212/ })).toBeTruthy();
  });

  it("offers to try again when nothing was read", async () => {
    open({ version: 1, error: { code: "no_store", message: "There are no records yet." } });
    await waitFor(() =>
      expect(screen.getByRole("main").querySelector("[data-load-error]")).toBeTruthy(),
    );
    expect(screen.getByRole("button", { name: "All projects" })).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Review" })).toBeNull();
  });

  it("shows failed, held, stuck and approved runs, and how many are not shown", async () => {
    open(fixture);
    await screen.findByText("21 open, 37 approved.");
    const failed = stage("Checks").getByRole("link", { name: /billing #217/ });
    expect(
      within(failed).getByText("Failed: The tests failed and no tries are left."),
    ).toBeTruthy();
    const held = stage("In progress").getByRole("link", { name: /billing #215/ });
    expect(
      within(held).getByText("Held: The run's spending limit of $4.00 stopped the work."),
    ).toBeTruthy();
    const stuck = stage("In progress").getByRole("link", { name: /billing #219/ });
    expect(
      within(stuck).getByText("Stuck: The same test failed 3 times in this run."),
    ).toBeTruthy();
    expect(stage("Approved").getByText("Report ready")).toBeTruthy();
    expect(screen.getByText("Showing all 58 · not shown: 3 cancelled, 1 replaced")).toBeTruthy();
  });

  it("links to Needs you only where the decision is made there", async () => {
    open(fixture);
    await screen.findByText("21 open, 37 approved.");
    const decide = (name: string) =>
      stage(name)
        .queryAllByRole("link", { name: "Decide on Needs you" })
        .map((link) => link.closest("li")?.textContent?.match(/#\d+/)?.[0]);
    // A limit hold and a review that requires changes; not a technical plan or an approval.
    expect(decide("In progress")).toEqual(["#215"]);
    expect(decide("Approval")).toEqual(["#212"]);
    expect(
      stage("Approval").getByRole("link", { name: "Decide on Needs you" }).getAttribute("href"),
    ).toBe("/app/");
  });

  it("says when new work is paused", async () => {
    open(fixture, "/app/work", decisions);
    expect(await screen.findByText(/^New work is paused: 3 decisions are open/)).toBeTruthy();
  });

  it("keeps the state filter in the address, beside the project", async () => {
    const { ask, history } = open(fixture, "/app/work?project=invoices");
    fireEvent.click(await screen.findByRole("button", { name: "Waiting on me" }));
    await waitFor(() =>
      expect(asked(ask)).toBe(dataAddress("work?project=invoices&only=waiting_on_you")),
    );
    expect(history.location.search).toBe("?project=invoices&only=waiting_on_you");
    fireEvent.click(screen.getByRole("button", { name: "Held" }));
    await waitFor(() => expect(history.location.search).toBe("?project=invoices&only=held"));
    fireEvent.click(screen.getByRole("button", { name: "Held" }));
    await waitFor(() => expect(history.location.search).toBe("?project=invoices"));
  });

  it("reads the state filter from the address it was opened with", async () => {
    const { ask } = open(fixture, "/app/work?only=held");
    const chip = await screen.findByRole("button", { name: "Held" });
    expect(chip.getAttribute("aria-pressed")).toBe("true");
    expect(asked(ask)).toBe(dataAddress("work?only=held"));
  });

  it("writes an address", () => {
    expect(workAddress(null)).toBe("work");
    expect(workAddress("a&b c", "held")).toBe("work?project=a%26b%20c&only=held");
  });
});
