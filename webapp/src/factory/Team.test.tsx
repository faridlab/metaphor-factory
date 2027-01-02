import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import now from "./fixtures/now.json";
import fixture from "./fixtures/team.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown, status = 200) {
  const fetch = vi.fn(async () => new Response(JSON.stringify(body), { status }));
  vi.stubGlobal("fetch", fetch);
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider
            router={buildRouter(createMemoryHistory({ initialEntries: ["/app/team"] })) as never}
          />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { client, fetch };
}

const region = (name: string) => within(screen.getByRole("region", { name }));
const read = () => screen.findByRole("region", { name: "Needs a look" });
async function section(name: RegExp) {
  fireEvent.click(screen.getByRole("tab", { name }));
  await screen.findByRole("tab", { name, selected: true });
}
const none = { items: [], total: 0 };

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Team and rules", () => {
  it("starts with what needs a look and counts roles, not members", async () => {
    open(fixture);
    await read();
    const looks = region("Needs a look");
    expect(looks.getByText(/substitute is doing the implementing/)).toBeTruthy();
    expect(looks.getByText(/has no named agent/)).toBeTruthy();
    expect(screen.getByRole("heading", { name: "4 roles" })).toBeTruthy();
    expect(screen.getByText(/^Policies used in the last 30 days/)).toBeTruthy();
    expect(screen.queryByText(/members/i)).toBeNull();
  });

  it("shows each role with its access, limits and what is not known", async () => {
    open(fixture);
    await read();
    const substitute = region("Implementer, plain policy");
    expect(substitute.getByText("Substitute in use")).toBeTruthy();
    expect(substitute.getByText(/^claude-writer \(writer-large\)\. Edits files only/)).toBeTruthy();
    expect(substitute.getByText(/30 min per call; tries per call: 2/)).toBeTruthy();
    const reviewer = region("Reviewer and planner, planned policy");
    expect(reviewer.getByText("not known")).toBeTruthy();
    expect(reviewer.getByText(/No tools/)).toBeTruthy();
    expect(region("Limits for every run").getByText("Money per day: $25.00")).toBeTruthy();
  });

  it("gives one answer per action, with owner-only actions as locked text", async () => {
    open(fixture);
    await read();
    await section(/Without asking/);
    const rows = screen.getAllByRole("row").slice(1);
    expect(rows).toHaveLength(fixture.data.actions.total);
    const production = within(
      screen.getByRole("rowheader", { name: "Release to production, or go back" })
        .parentElement as HTMLElement,
    );
    expect(production.getByText("Always asks you")).toBeTruthy();
    expect(production.getByText(/Wins over any recovery rule/)).toBeTruthy();
    const sensitive = within(
      screen.getByRole("rowheader", {
        name: "Every change needs your approval. Agents cannot dismiss findings that look sensitive, such as money or sign-in.",
      }).parentElement as HTMLElement,
    );
    expect(sensitive.getByText("Always asks you").querySelector("svg")).toBeTruthy();
    expect(sensitive.getByText(/so it can miss one/)).toBeTruthy();
    expect(screen.getAllByText("The Factory does not do this")).toHaveLength(2);
    expect(screen.getByText(/the plan is estimated above 150 lines/)).toBeTruthy();
  });

  it("says which rules are checked and which are only advice", async () => {
    open(fixture);
    await read();
    await section(/Rules/);
    const rules = region("Rules");
    expect(rules.getAllByText("Enforced by a check")).toHaveLength(7);
    expect(rules.getAllByText("Advice to agents, can be ignored")).toHaveLength(3);
    expect(rules.getByText("Written guidance in rate-quotes/CLAUDE.md")).toBeTruthy();
    expect(rules.queryByText(/broken|blocked \d+ times/)).toBeNull();
  });

  it("offers no switch and no second place to decide", async () => {
    open(fixture);
    await read();
    for (const name of [/Roles/, /Without asking/, /Rules/]) {
      await section(name);
      for (const role of ["switch", "checkbox", "radio", "textbox", "combobox"]) {
        expect(screen.queryByRole(role)).toBeNull();
      }
      expect(screen.queryByText(/ run (approve|cancel|raise-limit) /)).toBeNull();
    }
  });

  it("says how many more there are", async () => {
    const more = structuredClone(fixture);
    more.data.roles.total = 6;
    more.data.looks.total = 5;
    open(more);
    await read();
    expect(screen.getByText("and 3 more", { selector: "section p" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "6 roles" })).toBeTruthy();
  });

  it("says when nothing is recorded yet", async () => {
    const empty = {
      ...fixture,
      data: {
        ...fixture.data,
        looks: none,
        roles: none,
        limits: none,
        actions: none,
        precedence: none,
        rules: none,
      },
    };
    open(empty);
    await read();
    expect(screen.getByText("Nothing in the setup needs a look.")).toBeTruthy();
    expect(screen.getByText("No roles are recorded yet")).toBeTruthy();
    await section(/Without asking/);
    expect(screen.getByText("No actions are recorded yet")).toBeTruthy();
    await section(/Rules/);
    expect(screen.getByText("No rules are recorded yet")).toBeTruthy();
  });

  it("warns when the files could not be read again", async () => {
    const old = structuredClone(fixture);
    old.data.configuration.state = {
      code: "unreadable",
      sentence: "A policy file could not be read. This is what was last read.",
    };
    open(old);
    await read();
    expect(screen.getByText(/could not be read/)).toBeTruthy();
  });

  it("keeps what was read when a refresh fails", async () => {
    const { client, fetch } = open(fixture);
    await read();
    fetch.mockRejectedValue(new Error("down"));
    await act(() => client.refetchQueries());
    expect((await screen.findByRole("alert")).textContent).toMatch(/Could not refresh/);
    expect(region("Needs a look").getByText(fixture.data.looks.items[0].sentence)).toBeTruthy();
  });

  it("agrees with the live view", () => {
    const used = fixture.data.roles.items.find((r) => r.substitute_in_use)?.substitute_in_use;
    const run = now.data.moving.items.find((r) => r.run_id === used?.run_id);
    expect(run?.provider).toBe(used?.provider);
    expect(now.data.providers.find((p) => p.name === used?.instead_of)?.retry_at).toBe(
      used?.retry_at,
    );
    const limit = fixture.data.limits.items.find((l) => l.code === "run_cost")?.value;
    expect(now.data.held.items[0].reason.sentence).toContain(`$${limit?.toFixed(2)}`);
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    open({ version: 1, error: { code: "not_found", message: "There is no such address." } }, 404);
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByText("This was deleted or never existed")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
