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

const region = (name: string) => within(screen.getByRole("region", { name }));
const { blocking: listed, suggestions } = fixture.data.groups;
const blocking = listed.items;
const counted = (n: number) => `${n} ${n === 1 ? "suggestion" : "suggestions"}`;
const none = { items: [], total: 0 };
const changed = (data: object) => ({ ...fixture, data: { ...fixture.data, ...data } });

describe("Needs you", () => {
  it("shows both groups with their counts, the work first and then the question", async () => {
    open(fixture);
    expect(
      await screen.findByText(
        `${listed.total} things block work or have a deadline; ${counted(suggestions.total)}.`,
      ),
    ).toBeTruthy();
    expect(screen.getByText(`Blocks work or has a deadline (${listed.total})`)).toBeTruthy();
    expect(screen.getByText(`Suggestions (${suggestions.total})`)).toBeTruthy();
    const card = region("Refund a partly paid invoice");
    expect(card.getByText(blocking[0].question)).toBeTruthy();
    expect(card.getByText("Needs attention: high")).toBeTruthy();
    expect(
      card.getByText("Blocks: The refund change cannot be approved or published."),
    ).toBeTruthy();
    expect(card.getByText(/Who can decide: Owner/)).toBeTruthy();
    const run = card.getByRole("link", { name: "Run 41 · billing #212" });
    expect(run.getAttribute("href")).toBe("/app/run?id=41");
    // A run without a title is named by its tracker and issue.
    expect(region("shipping #9").getByText("Is the reviewed change approved?")).toBeTruthy();
  });

  it("gives each option its sentence and command, and marks the recommended one with why", async () => {
    open(fixture);
    await screen.findByText(/^New work is paused/);
    const limit = region("Export invoices as a file");
    for (const option of blocking[3].options) {
      expect(limit.getByText(option.label)).toBeTruthy();
      expect(limit.getByText(option.sentence)).toBeTruthy();
      if (option.command) expect(limit.getByText(option.command)).toBeTruthy();
    }
    expect(limit.getByText("Recommended")).toBeTruthy();
    expect(limit.getByText(`Why: ${blocking[3].options[0].reason}`)).toBeTruthy();
    expect(limit.getByText("Held")).toBeTruthy();
    expect(limit.getByText("Set OPERATOR and REASON in your shell before you paste.")).toBeTruthy();
    const approve = region("Refund a partly paid invoice").getByText("Approve").closest("li");
    expect(approve?.textContent).toContain("Not possible yet");
    expect(approve?.querySelector("code")).toBeNull();
    const release = region("Release 2.4 of invoices");
    expect(release.getByText("Recommended")).toBeTruthy();
    // The program records no deadline for a release.
    expect(release.queryByText(/Deadline /)).toBeNull();
    expect(screen.queryByText(/<[a-z ]+>/)).toBeNull();
  });

  it("marks nothing when no option is recommended, and says why there are no options", async () => {
    const [first] = blocking;
    const items = [
      {
        ...first,
        options: first.options.map(({ recommended: _, ...option }) => option),
      },
      { ...blocking[1], options: [], options_note: "This run cannot be decided from here yet." },
    ];
    open(changed({ groups: { blocking: { items, total: 5 }, suggestions: none } }));
    await screen.findByText("This run cannot be decided from here yet.");
    expect(screen.queryByText(/recommended/i)).toBeNull();
    expect(screen.queryByText(/^Why:/)).toBeNull();
    expect(screen.getByText("and 3 more")).toBeTruthy();
    expect(screen.getByText("No suggestions listed.")).toBeTruthy();
  });

  it("leaves out a missing deadline, block, decider and workspace", async () => {
    const { workspace: _, ...first } = blocking[0];
    const items = [{ ...first, deadline: null, blocks: null, who: null }];
    open(
      changed({
        new_work: null,
        other_work: null,
        groups: { blocking: { items, total: 1 }, suggestions: none },
      }),
    );
    await screen.findByText("1 thing blocks work or has a deadline; 0 suggestions.");
    const main = screen.getByRole("main").textContent;
    for (const words of [/Deadline /, /Blocks:/, /Who can decide/, /paused/, /moving/]) {
      expect(main).not.toMatch(words);
    }
  });

  it("repeats the program's line about the other work and the paused notice", async () => {
    open(fixture);
    expect(await screen.findByText(fixture.data.other_work.sentence)).toBeTruthy();
    expect(screen.getByText(`New work is paused: ${fixture.data.new_work.sentence}`)).toBeTruthy();
  });

  it("claims nothing more when the list is empty", async () => {
    open(
      changed({ new_work: null, other_work: null, groups: { blocking: none, suggestions: none } }),
    );
    expect(await screen.findByText("Nothing is listed as blocking work or due")).toBeTruthy();
    expect(screen.getByRole("main").textContent).not.toMatch(/everything|moving|stuck/i);
  });

  it("offers no sign-out and no inbox, and does not make up who is looking", async () => {
    open(fixture);
    await screen.findByText(/^New work is paused/);
    expect(screen.queryByRole("button", { name: /inbox/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Account" }));
    expect(await screen.findByText("Appearance")).toBeTruthy();
    expect(screen.queryByText("Log out")).toBeNull();
  });

  it("lists three pages in the menu, with the count of what blocks on Needs you", async () => {
    open(fixture);
    await screen.findByText(/^New work is paused/);
    const [inbox] = screen.getAllByRole("link", { name: /^Needs you/ });
    expect(inbox.textContent).toBe(`Needs you${listed.total}`);
    for (const name of ["Factory now", "Work"]) {
      expect(screen.getAllByRole("link", { name }).length).toBeGreaterThan(0);
    }
    expect(screen.queryByRole("link", { name: "One run" })).toBeNull();
  });
});
