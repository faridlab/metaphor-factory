import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import fixture from "./fixtures/decisions.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown, address = "/app/") {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response(JSON.stringify(body))),
  );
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
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Needs you", () => {
  it("lists what waits, in plain words, with the command to copy and unknown values said", async () => {
    open(fixture);
    expect(await screen.findByText("3 decisions are waiting.")).toBeTruthy();
    const main = within(screen.getByRole("main"));
    expect(main.getByText("Something unusual needs your decision")).toBeTruthy();
    expect(main.getByText("Decide the technical plan")).toBeTruthy();
    expect(main.getByText("High risk")).toBeTruthy();
    expect(main.getByText("metaphor-factory console show 41 --findings")).toBeTruthy();
    expect(main.getByText("Project not known · Waiting since: not known")).toBeTruthy();
    const run = main.getByRole("link", { name: "Run 41 · billing #212" });
    expect(run.getAttribute("href")).toBe("/app/run?id=41");
  });

  it("says when nothing waits", async () => {
    open({ ...fixture, data: { decisions: [] } });
    expect(await screen.findByText("No decisions waiting")).toBeTruthy();
  });

  it("offers no sign-out and no inbox, and does not make up who is looking", async () => {
    open(fixture);
    await screen.findByText("3 decisions are waiting.");
    expect(screen.queryByRole("button", { name: /inbox/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Account" }));
    expect(await screen.findByText("Appearance")).toBeTruthy();
    expect(screen.queryByText("Log out")).toBeNull();
  });

  it("lists the four pages in the menu and says which are not built", async () => {
    open(fixture, "/app/work");
    expect(await screen.findByText("Not built yet")).toBeTruthy();
    for (const name of ["Needs you", "Factory now", "Work", "One run"]) {
      expect(screen.getAllByRole("link", { name }).length).toBeGreaterThan(0);
    }
  });
});
