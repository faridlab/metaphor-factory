import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import decisions from "./fixtures/decisions.json";
import fixture from "./fixtures/tools.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown, at = "/app/tools", status = 200) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response(JSON.stringify(body), { status })),
  );
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const history = createMemoryHistory({ initialEntries: [at] });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider router={buildRouter(history) as never} />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return history;
}

const region = (name: string | RegExp) => within(screen.getByRole("region", { name }));
const read = () => screen.findByRole("region", { name: "Needs a look" });
async function section(name: RegExp) {
  fireEvent.click(screen.getByRole("tab", { name }));
  await screen.findByRole("tab", { name, selected: true });
}
const none = { items: [], total: 0 };
const needsALook = () => screen.queryByRole("region", { name: "Needs a look" });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Tools and access", () => {
  it("sends every decision to Needs you", async () => {
    open(fixture);
    await read();
    const links = region("Needs a look").getAllByRole("link", { name: "Decide on Needs you" });
    expect(links).toHaveLength(3);
    for (const link of links) expect(link.getAttribute("href")).toBe("/app/");
    expect(screen.getByText("3 things need a look.")).toBeTruthy();
  });

  it("shows when each sign-in ends, and says not known where it is not", async () => {
    const history = open(fixture);
    await read();
    const git = region("Sign-in: Git host");
    expect(git.getAllByText("Ends in 1 d 3 h").length).toBeGreaterThan(0);
    const ending = region("Git host: renew it, or let it end?");
    expect(ending.getByRole("list", { name: "Options for Git host" })).toBeTruthy();
    expect(ending.getByRole("link", { name: "Decide on Needs you" })).toBeTruthy();
    expect(git.getByText("No: Merge into the main branch")).toBeTruthy();
    const roles = region("Who it is used for, by role");
    expect(roles.getByRole("rowheader", { name: "Implementer" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /^Error tracker/ }));
    const errors = within(await screen.findByRole("region", { name: "Sign-in: Error tracker" }));
    expect(
      errors.getByText("Who gave it, when, and how often it was used are not recorded yet."),
    ).toBeTruthy();
    expect(errors.getByText("Who it was used for: not known.")).toBeTruthy();
    expect(errors.getByText("End not known")).toBeTruthy();
    expect(history.location.search).toContain("signin=error_tracker");
  });

  it("says what each access mode means, and never lets a running build push", async () => {
    const history = open(fixture);
    await read();
    await section(/^Access mode/);
    expect(history.location.search).toContain("section=mode");
    const modes = region("How much a build may do without asking");
    const edit = within(modes.getByRole("listitem", { name: "Edit files" }));
    expect(edit.getByText("Recommended")).toBeTruthy();
    expect(edit.getByText("In use")).toBeTruthy();
    const table = region("What each mode means, action by action");
    const push = table.getByRole("row", { name: /^Push a branch of an approved change/ });
    expect(within(push).getAllByText("Asks you")).toHaveLength(4);
  });

  it("shows a role's tools as states, without a switch", async () => {
    open(fixture, "/app/tools?section=tools");
    await read();
    const tools = region("Tools of a role");
    expect(
      within(tools.getByRole("listitem", { name: "Deploy" })).getByText("Locked"),
    ).toBeTruthy();
    expect(screen.queryByRole("switch")).toBeNull();
    expect(region("Connections").getAllByText("Connected")).toHaveLength(2);
    fireEvent.click(tools.getByRole("button", { name: "Reviewer" }));
    expect(await screen.findByText(/The reviewer has no tools/)).toBeTruthy();
  });

  it("shows held outputs by kind and place, never a value, and keeps a planted instruction out", async () => {
    open(fixture, "/app/tools?section=held");
    await read();
    const key = within(region("Held back").getByRole("listitem", { name: "An API key in a file" }));
    expect(key.getByText("src/config/providers.env, line 4")).toBeTruthy();
    expect(key.getByText("Secret, value hidden: ••••7Q2f")).toBeTruthy();
    const planted = region("A planted instruction in Ticket booking #57");
    expect(planted.getByText("Kept out")).toBeTruthy();
    expect(planted.getByText(/sender: not known/)).toBeTruthy();
    // The box that quotes what was read recommends nothing.
    expect(planted.getByText("[passage omitted]").closest("div")?.textContent).not.toMatch(
      /Recommended/,
    );
    for (const output of fixture.data.held.outputs.items) {
      expect(Object.keys(output)).not.toContain("value");
      expect(output.masked_tail?.length ?? 0).toBeLessThanOrEqual(4);
    }
  });

  it("says when no request waits, and shows one that does", async () => {
    open(fixture, "/app/tools?section=requests");
    await read();
    expect(region("Waiting requests").getByText("No request is waiting")).toBeTruthy();
    expect(screen.getByText("Not known: none are recorded yet.")).toBeTruthy();
    cleanup();
    const request = {
      id: "r1",
      asks: "Read the production database",
      who: { name: "claude", role: "planner" },
      run_id: null,
      tracker: null,
      issue: null,
      purpose: "Count invoices with no tax",
      reason_source: "Written by the model, not checked",
      reads: null,
      cannot: "Change anything",
      how: null,
      durations: [{ label: "15 minutes", recommended: true, reason: "One count takes seconds." }],
      options: [{ label: "Refuse", sentence: "Nothing is given.", recommended: true, reason: "x" }],
    };
    const asked = structuredClone(fixture);
    asked.data.requests.waiting = { items: [request], total: 1 } as never;
    open(asked, "/app/tools?section=requests");
    const card = within(await screen.findByRole("region", { name: "Waiting requests" }));
    expect(card.getByText("run not known")).toBeTruthy();
    expect(card.getByRole("link", { name: "Decide on Needs you" })).toBeTruthy();
  });

  it("offers no form and nothing that changes anything", async () => {
    open(fixture);
    await read();
    for (const name of [/^Sign-ins/, /^Access mode/, /^Tools/, /^Held/, /^Access requests/]) {
      await section(name);
      for (const role of ["switch", "checkbox", "radio", "textbox", "combobox"]) {
        expect(screen.queryByRole(role)).toBeNull();
      }
    }
  });

  it("says when nothing is recorded yet", async () => {
    const empty = structuredClone(fixture);
    Object.assign(empty.data, {
      looks: none,
      sign_ins: none,
      role_access: none,
      role_tools: none,
    });
    empty.data.held.outputs = none as never;
    open(empty);
    await screen.findByText("Nothing needs a look.");
    expect(needsALook()).toBeNull();
    expect(screen.getByText("No sign-in is recorded")).toBeTruthy();
    await section(/^Tools/);
    expect(screen.getByText("No role's tools are recorded")).toBeTruthy();
    await section(/^Held/);
    expect(screen.getByText("Nothing waits for review")).toBeTruthy();
  });

  it("draws what is not recorded as one calm sentence", async () => {
    const bare = structuredClone(fixture);
    const signIn = {
      ...bare.data.sign_ins.items[0],
      given_by: null,
      given_at: null,
      ends_at: null,
      uses: null,
      on_end: null,
      may: [],
      used_by: null,
      recent: none,
      options: [],
      paused: { sentence: "The provider asked for a short pause.", until: null },
    };
    Object.assign(bare.data, {
      looks: null,
      sign_ins: { items: [signIn], total: 1 },
      role_access: none,
      access_mode: null,
      connections: none,
      tool_servers: none,
      held: null,
      requests: null,
    });
    open(bare);
    const recorded = "The Factory does not record this yet.";
    await screen.findByRole("region", { name: "Sign-in: Git host" });
    expect(needsALook()).toBeNull();
    expect(
      region("Sign-in: Git host").getByText(
        "Who gave it, when, and how often it was used are not recorded yet.",
      ),
    ).toBeTruthy();
    expect(screen.queryByText(/last use not known/)).toBeNull();
    expect(region("Access the Factory uses").getByText("End not known")).toBeTruthy();
    for (const name of ["Access mode", "Held back", "Access requests"]) {
      expect(screen.getByRole("tab", { name: new RegExp(`^${name}\\s*not yet$`) })).toBeTruthy();
    }
    expect(region("Sign-in: Git host").getByText(recorded)).toBeTruthy();
    expect(region("Sign-in: Git host").queryByText(/When it ends/)).toBeNull();
    expect(region("Sign-in: Git host").getByText(/asked for a short pause/)).toBeTruthy();
    expect(region("Who it is used for, by role").getByText(recorded)).toBeTruthy();
    expect(screen.queryByText(/Each one ends by itself/)).toBeNull();
    await section(/^Access mode/);
    expect(
      region("How much a build may do without asking").getByText(
        "The Factory does not record an access mode yet.",
      ),
    ).toBeTruthy();
    await section(/^Tools/);
    expect(region("Connections").getAllByText(recorded)).toHaveLength(2);
    await section(/^Held/);
    expect(
      region("Held back").getByText("The Factory does not hold back or record outputs yet."),
    ).toBeTruthy();
    await section(/^Access requests/);
    expect(
      region("Waiting requests").getByText("The Factory does not record access requests yet."),
    ).toBeTruthy();
  });

  it("keeps the one unknown of a sign-in row, and only what is recorded of its history", async () => {
    const partly = structuredClone(fixture);
    Object.assign(partly.data.sign_ins.items[0], {
      given_by: null,
      given_at: null,
      uses: 3,
      recent: none,
    });
    open(partly);
    await read();
    expect(region("Sign-in: Git host").getByText("Used 3 times")).toBeTruthy();
    expect(screen.getByRole("button", { name: /^Git host.*last use not known/ })).toBeTruthy();
  });

  it("counts no connection as connected when none is checked", async () => {
    const unchecked = structuredClone(fixture);
    for (const one of unchecked.data.connections.items) {
      Object.assign(one, { connected: null, open_items: null });
    }
    open(unchecked, "/app/tools?section=tools");
    await read();
    expect(
      region("Connections").getByText("2 trackers and code hosts · 4 tool servers recorded"),
    ).toBeTruthy();
  });

  it("agrees with Needs you about the sign-in that ends", () => {
    const item = decisions.data.groups.blocking.items.find((one) => one.kind === "access_ending");
    const signIn = fixture.data.sign_ins.items.find((one) => one.id === "git_host");
    expect(signIn?.ends_at).toBe(item?.deadline);
    expect(signIn?.project).toBe(item?.project);
    expect(signIn?.options.map((one) => one.label)).toEqual(item?.options.map((one) => one.label));
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    open(
      { version: 1, error: { code: "not_found", message: "There is no such address." } },
      "/app/tools",
      404,
    );
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
