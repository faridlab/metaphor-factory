import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import decisions from "./fixtures/decisions.json";
import now from "./fixtures/now.json";
import work from "./fixtures/work.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

/** Opens the page with each data address answering for itself; one that is not given answers with an error. */
function open(answers: Record<string, unknown>, address = "/app/") {
  const ask = vi.fn(async (url: string) => {
    const name = new URL(url).pathname.split("/").pop() as string;
    const error = { version: 1, error: { code: "x", message: "no" } };
    return new Response(JSON.stringify(answers[name] ?? error));
  });
  vi.stubGlobal("fetch", ask);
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
  return ask;
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const menu = async () => within(await screen.findByRole("navigation", { name: "Navigation" }));
const entries = async () => (await menu()).getAllByRole("link");

describe("the menu", () => {
  it("lists the pages that exist, in their groups and order", async () => {
    open({});
    const nav = await screen.findByRole("navigation", { name: "Navigation" });
    const read = [...nav.querySelectorAll("a, [class*=fullSectionLabel]")].map(
      (one) => one.textContent,
    );
    expect(read).toEqual([
      "Needs you",
      "Intake",
      "Factory now",
      "Work",
      "Ship",
      "Production",
      "Releases",
      "Improve",
      "Quality",
      "Cost",
      "Knowledge",
      "Set up",
      "Workspaces",
      "Team and rules",
      "Tools and access",
    ]);
  });

  it("marks the page that is open, and only it", async () => {
    open({}, "/app/work");
    const current = (await entries()).filter((one) => one.getAttribute("aria-current") === "page");
    expect(current.map((one) => one.textContent)).toEqual(["Work"]);
  });

  it("puts a number beside an entry when what the page reads gives one", async () => {
    open({ decisions, now, work });
    const nav = await menu();
    const blocking = decisions.data.groups.blocking.total;
    const open_ = work.data.stages
      .filter((stage) => stage.code !== "approved")
      .reduce((sum, stage) => sum + stage.total, 0);
    await waitFor(() => {
      expect(nav.getByRole("link", { name: new RegExp(`^Needs you.*${blocking} waiting$`) }));
      expect(nav.getByRole("link", { name: new RegExp(`${now.data.summary.moving} running$`) }));
      expect(nav.getByRole("link", { name: new RegExp(`^Work.*${open_} open$`) }));
    });
  });

  it("leaves the entry bare without a number: unread, not known, or none", async () => {
    const ask = open(
      {
        now: { ...now, data: { ...now.data, summary: { ...now.data.summary, moving: null } } },
        work: { ...work, data: { ...work.data, stages: [] } },
      },
      "/app/team",
    );
    await waitFor(() => expect(ask.mock.calls.length).toBeGreaterThanOrEqual(4));
    await new Promise((done) => setTimeout(done, 20));
    expect((await entries()).slice(0, 4).map((one) => one.textContent)).toEqual([
      "Needs you",
      "Intake",
      "Factory now",
      "Work",
    ]);
  });
});
