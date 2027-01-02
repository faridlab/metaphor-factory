import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import fixture from "./fixtures/knowledge.json";
import type { Knowledge } from "./knowledge.types";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

const knowledge = fixture.data as unknown as Knowledge;

function open(body: unknown, at = "/app/knowledge", status = 200) {
  const fetch = vi.fn(async () => new Response(JSON.stringify(body), { status }));
  vi.stubGlobal("fetch", fetch);
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const router = buildRouter(createMemoryHistory({ initialEntries: [at] }));
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider router={router as never} />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { router };
}

const changed = (data: Partial<Knowledge>) => ({ ...fixture, data: { ...knowledge, ...data } });
const region = async (name: string) => within(await screen.findByRole("region", { name }));
const text = () => screen.getByRole("main").textContent ?? "";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Knowledge", () => {
  it("shows what waits on the owner, each with one recommendation and a link to Needs you", async () => {
    open(fixture);
    const waiting = await region("Waiting on you");
    const total = knowledge.waiting?.total ?? 0;
    expect(waiting.getAllByRole("listitem")).toHaveLength(total);
    expect(waiting.getAllByText("Recommended")).toHaveLength(total);
    const links = waiting.getAllByRole("link", { name: "Decide on Needs you" });
    expect(links).toHaveLength(total);
    expect(links[0].getAttribute("href")).toBe("/app/");
  });

  it("shows sources and what was looked up, with no box to add a source", async () => {
    open(fixture);
    const sources = await region("What agents were given");
    expect(
      sources.getByText("6 sources given · 4 known to be up to date · this project only"),
    ).toBeTruthy();
    expect(sources.getByText(/out of date, changed 4 times/)).toBeTruthy();
    expect(sources.getByText("Last read not known")).toBeTruthy();
    expect(sources.getByRole("link", { name: "Decide on Needs you" })).toBeTruthy();
    const lookup = await region("What it looked up");
    expect(lookup.getByText("Score not known")).toBeTruthy();
    expect(lookup.getByText("Answer, written by a model")).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByRole("switch")).toBeNull();
  });

  it("names the project of every source, memory and hand-over note", async () => {
    open(fixture);
    const sources = await region("What agents were given");
    expect(sources.getAllByText(/^harbour\/invoices · /)).toHaveLength(
      knowledge.sources.items.length,
    );
    const notes = await region("Hand-over notes");
    expect(notes.getByText(/Implementer to Tester · .* · harbour\/invoices$/)).toBeTruthy();
    fireEvent.click(screen.getByRole("tab", { name: /Memories/ }));
    const memories = await region("What agents remember");
    expect(memories.getAllByText(/^harbour\/invoices · /)).toHaveLength(
      knowledge.memories.items.length,
    );
  });

  it("shows who handed work to whom", async () => {
    open(fixture);
    const notes = await region("Hand-over notes");
    expect(notes.getByText(/Implementer to Tester/)).toBeTruthy();
    expect(notes.getByRole("link", { name: "Run 41 · billing #212" })).toBeTruthy();
  });

  it("keeps the section in the address and opens the one it names", async () => {
    const { router } = open(fixture);
    await region("What agents were given");
    fireEvent.click(screen.getByRole("tab", { name: /Claims and gaps/ }));
    await region("Claims checked against sources");
    expect(router.state.location.search).toMatchObject({ section: "claims" });
  });

  it("marks what no person accepted as a guess, and filters only what is listed", async () => {
    open(fixture, "/app/knowledge?section=memories");
    const card = await region("What agents remember");
    expect(card.getByText("48 memories · 5 new this week")).toBeTruthy();
    expect(card.getAllByText(/agents see it marked as a guess/)).toHaveLength(2);
    expect(card.getByText("and 43 more")).toBeTruthy();
    fireEvent.change(card.getByRole("textbox"), { target: { value: "cookie" } });
    expect(
      within(card.getByRole("list", { name: "Memories" })).getAllByRole("listitem"),
    ).toHaveLength(1);
  });

  it("shows where the picked memory came from, and keeps the pick in the address", async () => {
    const { router } = open(fixture, "/app/knowledge?section=memories");
    const map = await region("Where a memory came from");
    expect(map.getByText("Incident 2")).toBeTruthy();
    expect(map.getByRole("link", { name: "Decide on Needs you" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /Where it came from: The browser walk/ }));
    await screen.findByText("Who uses it is not known.");
    expect(router.state.location.search).toMatchObject({ memory: "cookie_bar" });
  });

  it("shows the claims and the questions with no answer", async () => {
    open(fixture, "/app/knowledge?section=claims");
    const claims = await region("Claims checked against sources");
    expect(claims.getByText("1 wrong")).toBeTruthy();
    expect(
      claims.getByText(/6 claims · 4 supported · 1 contradicted · 1 with no source/),
    ).toBeTruthy();
    expect(claims.getByRole("link", { name: "Decide on Needs you" })).toBeTruthy();
    const gaps = await region("Questions with no answer");
    expect(gaps.getAllByRole("listitem")).toHaveLength(3);
  });

  it("tells a new person what to read, what they may do and who to ask", async () => {
    open(fixture, "/app/knowledge?section=start");
    const may = await region("What you may do");
    expect(may.getAllByText("Yes")).toHaveLength(2);
    expect(may.getAllByText("No")).toHaveLength(4);
    const people = await region("Who to ask");
    expect(people.getByText("The owner")).toBeTruthy();
    expect(people.getByText("What waits on them is not known.")).toBeTruthy();
    expect(text()).not.toMatch(/idle/i);
    expect(screen.queryByRole("region", { name: "Waiting on you" })).toBeNull();
    const read = await region("Read these first");
    expect(
      read.getByRole("link", { name: "Open Confirmed memories" }).getAttribute("href"),
    ).toContain("section=memories");
    await region("Going on today");
  });

  it("says in words what is not known or not recorded", async () => {
    open(changed({ lookup: null, gaps: { ...knowledge.gaps, lookups: null } as never }));
    await region("What agents were given");
    expect(screen.queryByRole("region", { name: "What it looked up" })).toBeNull();
    fireEvent.click(screen.getByRole("tab", { name: /Claims and gaps/ }));
    await region("Questions with no answer");
    expect(text()).toContain("lookups (total not known)");
  });

  const unrecorded = changed({
    scope: null,
    waiting: null,
    lookup: null,
    report: null,
    gaps: null,
    start: null,
    handovers: { items: [], total: 0 },
    sources: {
      items: [{ ...knowledge.sources.items[0], stale: null, on: null }],
      total: 1,
    },
    memories: {
      items: [
        {
          ...knowledge.memories.items[0],
          learned_by: "person",
          agent: null,
          accepted_by: null,
          options: [],
        },
      ],
      total: 1,
      new_this_week: 1,
    },
  });

  it("draws nothing about waiting, searches or switches where none is recorded", async () => {
    open(unrecorded);
    const sources = await region("What agents were given");
    expect(sources.getByText("1 source given")).toBeTruthy();
    expect(sources.getByText(/^harbour\/invoices · /)).toBeTruthy();
    expect(sources.queryByText(/whether it changed/)).toBeNull();
    expect(sources.queryByText(/Switching a source off/)).toBeNull();
    expect(sources.queryByText("On")).toBeNull();
    expect(screen.queryByRole("region", { name: "Waiting on you" })).toBeNull();
    expect(screen.queryByRole("region", { name: "What it looked up" })).toBeNull();
    expect(screen.getByText("No hand-over note is recorded yet")).toBeTruthy();
    expect(screen.getByRole("tab", { name: /Claims and gaps.*not yet/ })).toBeTruthy();
    expect(screen.getByRole("tab", { name: /Start here.*not yet/ })).toBeTruthy();
    expect(text()).toContain("Across the recorded work.");
  });

  it("says in one sentence that claims and a start page are not recorded", async () => {
    open(unrecorded, "/app/knowledge?section=claims");
    const claims = await region("Claims and gaps");
    expect(claims.getByText("The Factory does not record this yet.")).toBeTruthy();
    fireEvent.click(screen.getByRole("tab", { name: /Start here/ }));
    const start = await region("Start here");
    expect(start.getByText("The Factory does not record this yet.")).toBeTruthy();
  });

  it("does not call a person's own record a guess, and offers no choice that is not sent", async () => {
    open(unrecorded, "/app/knowledge?section=memories");
    const card = await region("What agents remember");
    expect(card.getByText(/written by a person/)).toBeTruthy();
    expect(card.queryByText(/marked as a guess/)).toBeNull();
    expect(screen.queryByText("Keep it or forget it?")).toBeNull();
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    const error = { code: "not_found", message: "There is no such address." };
    open({ version: 1, error }, "/app/knowledge", 404);
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
