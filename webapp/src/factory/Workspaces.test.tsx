import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import fixture from "./fixtures/workspaces.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";
import type { Workspaces } from "./workspaces.types";

const registry = fixture.data as unknown as Workspaces;
const changed = (data: Partial<Workspaces>) => ({ ...fixture, data: { ...registry, ...data } });

function open(body: unknown, status = 200) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response(JSON.stringify(body), { status })),
  );
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider
            router={
              buildRouter(createMemoryHistory({ initialEntries: ["/app/workspaces"] })) as never
            }
          />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
}

const read = () => screen.findByRole("region", { name: "Your workspaces" });
const region = (name: string) => within(screen.getByRole("region", { name }));
const item = (name: string) => within(screen.getByRole("listitem", { name }));
const text = () => screen.getByRole("main").textContent ?? "";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Workspaces", () => {
  it("lists each workspace with its spaces, and what waits across them", async () => {
    open(fixture);
    await read();
    expect(text()).toContain("3 workspaces, 4 spaces.");
    expect(text()).toContain("7 items wait on you across all of them.");
    expect(
      region("Your workspaces").getByRole("link", { name: "Open Needs you" }).getAttribute("href"),
    ).toMatch(/\/app\/?$/);
    const harbour = item("harbour");
    expect(harbour.getByText(/^Client: .* · 2 spaces · \$10\.40 known today$/)).toBeTruthy();
    expect(item("invoices").getByText("$10.08")).toBeTruthy();
    expect(item("personal").getByText(/^Your own work · 1 space/)).toBeTruthy();
    expect(text()).toContain("Not tied to any space: 0 running, 1 waiting on you, $0.64 today.");
    expect(text()).toContain("Costs are the known part: 6 of 54 calls today have no cost.");
  });

  it("shows connections, what is kept apart, and the shared sign-in as a note", async () => {
    open(fixture);
    await read();
    const links = within(screen.getByRole("list", { name: "Connections in harbour" }));
    expect(links.getByRole("listitem").textContent).toContain(
      "rate-quotes uses invoices: Quotes call the invoices API",
    );
    expect(links.getByRole("listitem").textContent).toContain("Memory not shared");
    expect(screen.queryByRole("list", { name: "Connections in orchard" })).toBeNull();
    expect(screen.getByRole("list", { name: "Shared today" }).textContent).toContain(
      "harbour/invoices and harbour/rate-quotes use the same provider sign-ins",
    );
    expect(screen.getByRole("list", { name: "Planned" }).textContent).toContain(
      "Rules handed down by the workspace",
    );
    expect(screen.getByRole("list", { name: "Paused sign-ins" }).textContent).toContain("codex");
  });

  it("names a paused sign-in of a space's own as the program sends it", async () => {
    const [pause] = registry.paused.items;
    open(
      changed({ paused: { items: [{ ...pause, name: "claude (orchard/shop-web)" }], total: 1 } }),
    );
    await read();
    expect(text()).toContain("claude (orchard/shop-web)");
  });

  it("says what reaches another space, and sends the decision to Needs you", async () => {
    open(fixture);
    await read();
    const reaches = region("Changes that reach another space");
    expect(reaches.getAllByText("Whether rate-quotes is affected: not known.")).toHaveLength(2);
    expect(reaches.getByRole("link", { name: "Open incident 3" })).toBeTruthy();
    expect(reaches.getByRole("link", { name: "Decide on Needs you" })).toBeTruthy();
  });

  it("offers commands to copy, one recommended with its reason, and no form", async () => {
    open(fixture);
    await read();
    const add = region("Add a space or a workspace");
    expect(add.getAllByText("Recommended")).toHaveLength(1);
    expect(add.getByText(/^Why: /)).toBeTruthy();
    expect(add.getByText(/space detect "\$FOLDER"/)).toBeTruthy();
    expect(region("Change a space").getByText("Remove a space")).toBeTruthy();
    const main = screen.getByRole("main");
    expect(main.querySelector("form, input, textarea, select")).toBeNull();
  });

  it("says in words what is not known, never zero", async () => {
    const [harbour, ...rest] = registry.workspaces.items;
    const [invoices, quotes] = harbour.spaces.items;
    const unknown = {
      ...invoices,
      runs_moving: null,
      decisions_waiting: null,
      spend_today: { usd: null, calls_with_cost: 0, calls_without_cost: 2 },
    };
    open(
      changed({
        workspaces: {
          items: [
            {
              ...harbour,
              decisions_waiting: null,
              spend_today: unknown.spend_today,
              spaces: { items: [unknown, quotes], total: 2 },
            },
            ...rest,
          ],
          total: 3,
        },
        reaches: null,
      }),
    );
    await read();
    expect(item("invoices").getAllByText("not known")).toHaveLength(3);
    expect(text()).toContain("How many items wait on you is not known.");
    expect(text()).toContain("cost today not known");
    expect(text()).toContain("Which changes reach another space is not known.");
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    open({ version: 1, error: { code: "not_found", message: "There is no such address." } }, 404);
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
