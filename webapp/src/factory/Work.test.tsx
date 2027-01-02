import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import { dataAddress } from "./api";
import fixture from "./fixtures/work.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";
import { durationText, workAddress } from "./workData";

function open(body: unknown, address = "/app/work") {
  const ask = vi.fn(async (_address: string) => new Response(JSON.stringify(body)));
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
const asked = (ask: ReturnType<typeof open>["ask"]) => ask.mock.calls.at(-1)?.[0];

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Work", () => {
  it("shows the stages in order, with totals and the cards", async () => {
    open(fixture);
    expect(await screen.findByText("20 open, 37 done.")).toBeTruthy();
    const main = within(screen.getByRole("main"));
    expect(main.getAllByRole("region").map((r) => r.getAttribute("aria-label"))).toEqual(
      fixture.data.stages.map((s) => s.label),
    );
    const waiting = stage("Waiting to start");
    expect(waiting.getByRole("heading").textContent).toBe("Waiting to start14");
    expect(waiting.getByText("and 12 more")).toBeTruthy();
    expect(stage("Done").getByText("and 36 more")).toBeTruthy();
    expect(stage("Checks").queryByText(/more$/)).toBeNull();

    const approval = stage("Your approval");
    const full = approval.getByRole("link", { name: /billing #212/ });
    expect(full.getAttribute("href")).toBe("/app/run?id=41");
    for (const words of [
      "Refund a partly paid invoice",
      "invoices · harbour",
      "Time in stage: 16 min",
      "High risk",
      "Held",
      "Waits for you: something unusual needs your decision.",
    ]) {
      expect(within(full).getByText(words)).toBeTruthy();
    }
    expect(stage("In progress").getByText("implementer · claude")).toBeTruthy();
  });

  it("says what is not known and leaves out what is not recorded", async () => {
    open(fixture);
    const bare = await screen.findByRole("link", { name: /shipping #9/ });
    expect(bare.textContent).toBe(
      "shipping #9Time in stage: not knownHeldWaits for you: approve the reviewed change.",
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
    expect(await screen.findByText("20 open, 37 done in rate-quotes.")).toBeTruthy();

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
    await screen.findByText("20 open, 37 done.");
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

  it("writes an address and a time in stage", () => {
    expect(workAddress(null)).toBe("work");
    expect(workAddress("a&b c")).toBe("work?project=a%26b%20c");
    expect([null, 30, 720, 3600, 9120, 90000].map(durationText)).toEqual([
      "not known",
      "under a minute",
      "12 min",
      "1 h",
      "2 h 32 min",
      "1 d 1 h",
    ]);
  });
});
