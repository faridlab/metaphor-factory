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
const listRow = (title: string) =>
  within(screen.getByRole("region", { name: "Waiting on you" })).getByRole("link", {
    name: new RegExp(`^${title}`),
  });
/** Opens an item from its row and returns the open decision. */
async function opened(title: string) {
  fireEvent.click(listRow(title));
  return within(await screen.findByRole("region", { name: title }));
}
const changed = (data: object) => ({ ...fixture, data: { ...fixture.data, ...data } });

describe("Needs you", () => {
  it("shows both groups with their counts and opens the first item", async () => {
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
    expect(card.getByText("Urgency high")).toBeTruthy();
    expect(listRow("Refund a partly paid invoice").getAttribute("aria-current")).toBeTruthy();
    expect(listRow("Export invoices as a file").getAttribute("aria-current")).toBeNull();
    expect(listRow("Quote for mixed container sizes").textContent).toContain(
      "Recommended: Read the plan first",
    );
    // Only one decision is open.
    expect(screen.queryByText(blocking[1].question)).toBeNull();
    expect(
      card.getByText("Blocks: The refund change cannot be approved or published."),
    ).toBeTruthy();
    expect(card.getByText(/Who can decide: Owner/)).toBeTruthy();
    const run = card.getByRole("link", { name: "Run 41 · billing #212" });
    expect(run.getAttribute("href")).toBe("/app/run?id=41");
    // A run without a title is named by its tracker and issue.
    expect(
      (await opened("shipping #9")).getByText("Is the reviewed change approved?"),
    ).toBeTruthy();
  });

  it("opens the decision of the row that is chosen", async () => {
    open(fixture);
    await screen.findByText(/^New work is paused/);
    const detail = await opened("Quote for mixed container sizes");
    expect(detail.getByText(blocking[1].question)).toBeTruthy();
    expect(listRow("Quote for mixed container sizes").getAttribute("aria-current")).toBeTruthy();
    expect(screen.queryByText(blocking[0].question)).toBeNull();
  });

  it("opens the item a link names, and says when it is no longer listed", async () => {
    open(fixture, "/app/?item=limit_hold:harbour:invoices:40");
    await screen.findByRole("region", { name: "Export invoices as a file" });
    expect(listRow("Export invoices as a file").getAttribute("aria-current")).toBeTruthy();
    cleanup();
    open(fixture, "/app/?item=run_decision:1");
    expect(await screen.findByText("That item is no longer listed")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Refund a partly paid invoice" })).toBeTruthy();
  });

  it("puts the recommended option first and marks a refused one as not possible", async () => {
    open(fixture);
    await screen.findByText(/^New work is paused/);
    const options = within(screen.getByRole("list", { name: "Options for run 41" })).getAllByRole(
      "listitem",
    );
    expect(options[0].textContent).toContain("Read the findings first");
    const refused = options.filter((option) => option.textContent?.includes("Not possible"));
    expect(refused).toHaveLength(1);
    expect(refused[0].getAttribute("data-refused")).toBeTruthy();
    // Leaving things as they are is a choice, not a refusal.
    const held = await opened("Export invoices as a file");
    expect(held.getByText("Leave it held")).toBeTruthy();
    expect(held.queryByText("Not possible")).toBeNull();
  });

  it("lists suggestions apart, and opens one without counting it as blocking", async () => {
    open(fixture);
    await screen.findByText(/^New work is paused/);
    const [suggestion] = suggestions.items;
    const aside = region("Suggestions");
    const link = aside.getByRole("link", { name: new RegExp(suggestion.title) });
    expect(region("Waiting on you").queryByText(suggestion.title)).toBeNull();
    fireEvent.click(link);
    const detail = within(await screen.findByRole("region", { name: suggestion.title }));
    expect(detail.getByText(suggestion.options[0].sentence)).toBeTruthy();
  });

  it("narrows the list by space and by kind, each with its count", async () => {
    open(fixture);
    await screen.findByText(/^New work is paused/);
    const chip = (name: string) => screen.getByRole("button", { name });
    expect(chip(`All spaces${listed.total}`)).toBeTruthy();
    expect(chip("harbour6")).toBeTruthy();
    fireEvent.click(chip("Runs4"));
    expect(await screen.findByRole("button", { name: "Runs4", pressed: true })).toBeTruthy();
    expect(region("Waiting on you").getAllByRole("link")).toHaveLength(4);
    fireEvent.click(chip("harbour6"));
    await screen.findByRole("button", { name: "harbour6", pressed: true });
    expect(region("Waiting on you").getAllByRole("link")).toHaveLength(3);
  });

  it("gives each option its sentence and command, and marks the recommended one with why", async () => {
    open(fixture);
    await screen.findByText(/^New work is paused/);
    const approve = region("Refund a partly paid invoice").getByText("Approve").closest("li");
    expect(approve?.textContent).toContain("Not possible yet");
    expect(approve?.querySelector("code")).toBeNull();
    const limit = await opened("Export invoices as a file");
    for (const option of blocking[3].options) {
      expect(limit.getByText(option.label)).toBeTruthy();
      expect(limit.getByText(option.sentence)).toBeTruthy();
      if (option.command) expect(limit.getByText(option.command)).toBeTruthy();
    }
    expect(limit.getByText("Recommended")).toBeTruthy();
    // On a card, why an option is recommended comes under what it does.
    const why = limit.getByText(`Why: ${blocking[3].options[0].reason}`);
    const does = limit.getByText(blocking[3].options[0].sentence);
    expect(does.compareDocumentPosition(why)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(limit.getByText("Held")).toBeTruthy();
    expect(limit.getByText("Set OPERATOR and REASON in your shell before you paste.")).toBeTruthy();
    const release = await opened("Release 2.4 of invoices");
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
    await screen.findByText("and 3 more");
    expect(screen.queryByText(/recommended/i)).toBeNull();
    const second = await opened("Quote for mixed container sizes");
    expect(second.getByText("This run cannot be decided from here yet.")).toBeTruthy();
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

  it("takes the service's word for a refused option, whatever its sentence says", async () => {
    const body = structuredClone(fixture);
    const option = body.data.groups.blocking.items[0].options[0] as Record<string, unknown>;
    option.refused = true;
    option.command = null;
    option.sentence = "The review requires changes before approval.";
    open(body);
    expect((await screen.findAllByText("Not possible")).length).toBeGreaterThan(0);
  });
});
