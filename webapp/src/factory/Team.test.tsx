import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import now from "./fixtures/now.json";
import fixture from "./fixtures/team.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown, at = "/app/team", status = 200) {
  const fetch = vi.fn(async () => new Response(JSON.stringify(body), { status }));
  vi.stubGlobal("fetch", fetch);
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider
            router={buildRouter(createMemoryHistory({ initialEntries: [at] })) as never}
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
    expect(screen.getByText("4 roles. Agents ask you before 9 of 13 actions.")).toBeTruthy();
    expect(screen.getByText(/^Policies used in the last 30 days/)).toBeTruthy();
    expect(screen.queryByText(/members/i)).toBeNull();
  });

  it("lists the roles by policy, with the limits and what wins", async () => {
    open(fixture);
    await read();
    const team = region("Team");
    expect(team.getByRole("heading", { name: "plain policy · invoices" })).toBeTruthy();
    expect(
      team.getByRole("heading", { name: "planned policy · invoices, rate-quotes" }),
    ).toBeTruthy();
    expect(team.getAllByRole("listitem")).toHaveLength(4);
    expect(team.getAllByText("Substitute in use")).toHaveLength(1);
    expect(team.queryByText(/idle|working/i)).toBeNull();
    expect(region("Limits for every run").getByText("Money per day: $25.00")).toBeTruthy();
    expect(region("When two settings disagree").getAllByRole("listitem")).toHaveLength(5);
  });

  it("opens one role from the list and keeps the choice in the address", async () => {
    open(fixture);
    await read();
    fireEvent.click(screen.getByRole("link", { name: "Reviewer and planner, planned policy" }));
    const reviewer = within(
      await screen.findByRole("region", { name: "Reviewer and planner, planned policy" }),
    );
    expect(reviewer.getByText("not known")).toBeTruthy();
    expect(region("What it may touch").getByText(/No tools/)).toBeTruthy();
    expect(region("Instructions").getByText(/default instructions/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Implementer · plain" }));
    const substitute = within(
      await screen.findByRole("region", { name: "Implementer, plain policy" }),
    );
    expect(substitute.getByText("Substitute in use")).toBeTruthy();
    expect(substitute.getByText(/^claude-writer \(writer-large\)\. Edits files only/)).toBeTruthy();
    expect(substitute.getByText(/30 min per call; tries per call: 2/)).toBeTruthy();
  });

  it("says who may change a named agent's instructions", async () => {
    open(fixture, "/app/team?section=role&role=planned%3Aimplement");
    await screen.findByRole("region", { name: "Implementer, planned policy" });
    const instructions = region("Instructions");
    expect(instructions.getByText("backend-engineer, version 1")).toBeTruthy();
    expect(instructions.getByText("agents/engineering/backend-engineer.json")).toBeTruthy();
    expect(instructions.getByText(/No separate approval is recorded/)).toBeTruthy();
  });

  it("gives one answer per action, with owner-only actions as locked text", async () => {
    // Other pages link here as `section=actions`.
    open(fixture, "/app/team?section=actions");
    await read();
    const actions = region("What agents may do alone");
    expect(actions.getAllByRole("listitem")).toHaveLength(fixture.data.actions.total);
    const row = (name: string) => within(actions.getByRole("listitem", { name }));
    const production = row("Release to production, or go back");
    expect(production.getByText("Always asks you")).toBeTruthy();
    expect(production.getByText(/Wins over any recovery rule/)).toBeTruthy();
    const sensitive = row(
      "Every change needs your approval. Agents cannot dismiss findings that look sensitive, such as money or sign-in.",
    );
    expect(sensitive.getByText("Always asks you").querySelector("svg")).toBeTruthy();
    expect(sensitive.getByText(/so it can miss one/)).toBeTruthy();
    expect(actions.getAllByText("The Factory does not do this")).toHaveLength(2);
    expect(actions.getByText(/the plan is estimated above 150 lines/)).toBeTruthy();
  });

  it("puts the setting apart from a sentence that ends with a full stop", async () => {
    const [first] = fixture.data.actions.items;
    const kind = { code: "setting", sentence: "A setting controls this action." };
    const decided_by = { kind, key: "provider_limits", file: null };
    const action = { ...first, why: "A money limit counts reported cost.", decided_by, wins: null };
    open(
      { ...fixture, data: { ...fixture.data, actions: { items: [action], total: 1 } } },
      "/app/team?section=actions",
    );
    await read();
    const row = region("What agents may do alone").getByRole("listitem", { name: action.action });
    expect(within(row).getByText("provider_limits").parentElement?.textContent).toBe(
      "provider_limits",
    );
    expect(row.textContent).toContain("A setting controls this action.");
    expect(row.textContent).not.toMatch(/\.:|\.\./);
  });

  it("leaves an action that a policy decides out of the count", async () => {
    const [first] = fixture.data.actions.items;
    const undecided = {
      ...first,
      code: "edit_files",
      action: "Edit project files",
      locked: false,
      answer: { code: "by_policy", sentence: "The policy decides" },
      decided_by: { ...first.decided_by, key: "write_paths", file: null },
    };
    open({
      ...fixture,
      data: { ...fixture.data, actions: { items: [first, undecided], total: 2 } },
    });
    await read();
    const actions = region("What agents may do alone");
    expect(actions.getByText("Agents ask you before 1 of 1 actions")).toBeTruthy();
    const row = actions.getByRole("listitem", { name: "Edit project files" });
    expect(row.textContent).toContain("The policy decides");
    expect(row.textContent).toMatch(/write_paths$/);
  });

  it("says which rules are checked and which are only advice, and filters them", async () => {
    open(fixture);
    await read();
    await section(/^Rules/);
    const rules = region("Rules");
    expect(rules.getAllByText("Enforced by a check")).toHaveLength(7);
    expect(rules.getAllByText("Advice to agents, can be ignored")).toHaveLength(3);
    expect(rules.getByText("Written guidance in rate-quotes/CLAUDE.md")).toBeTruthy();
    expect(rules.queryByText(/broken|blocked \d+ times/)).toBeNull();
    fireEvent.click(rules.getByRole("button", { name: /^Advice/ }));
    await waitFor(() => expect(rules.queryByText("Enforced by a check")).toBeNull());
    expect(rules.getAllByText("Advice to agents, can be ignored")).toHaveLength(3);
  });

  it("offers no switch and no second place to decide", async () => {
    open(fixture);
    await read();
    for (const name of [/^Team/, /^Rules/, /^Role/]) {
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
    expect(region("Needs a look").getByText("and 3 more")).toBeTruthy();
    expect(screen.getByRole("heading", { name: "6 roles" })).toBeTruthy();
    expect(region("Team").getByText("and 2 more")).toBeTruthy();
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
    expect(screen.getByText("No actions are recorded yet")).toBeTruthy();
    await section(/^Role/);
    expect(screen.getByText("No roles are recorded yet")).toBeTruthy();
    await section(/^Rules/);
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
    open(
      { version: 1, error: { code: "not_found", message: "There is no such address." } },
      "/app/team",
      404,
    );
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByText("This was deleted or never existed")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
