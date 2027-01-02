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
    expect(waiting.getAllByRole("listitem")).toHaveLength(knowledge.waiting.total);
    expect(waiting.getAllByText("Recommended")).toHaveLength(knowledge.waiting.total);
    const links = waiting.getAllByRole("link", { name: "Decide on Needs you" });
    expect(links).toHaveLength(knowledge.waiting.total);
    expect(links[0].getAttribute("href")).toBe("/app/");
  });

  it("shows sources and what was looked up, with no box to add a source", async () => {
    open(fixture);
    const sources = await region("What agents read");
    expect(
      sources.getByText("4 of 6 sources known to be up to date · this project only"),
    ).toBeTruthy();
    expect(sources.getByText(/out of date, changed 4 times/)).toBeTruthy();
    expect(sources.getByText("Last read not known · whether it changed since is not known"));
    expect(sources.getByRole("link", { name: "Decide on Needs you" })).toBeTruthy();
    const lookup = await region("What it looked up");
    expect(lookup.getByText("Score not known")).toBeTruthy();
    expect(lookup.getByText("Answer, written by a model")).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByRole("switch")).toBeNull();
  });

  it("keeps the section in the address and opens the one it names", async () => {
    const { router } = open(fixture);
    await region("What agents read");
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
    await region("What it looked up");
    expect(screen.getByText("No lookup is recorded yet")).toBeTruthy();
    fireEvent.click(screen.getByRole("tab", { name: /Claims and gaps/ }));
    await region("Questions with no answer");
    expect(text()).toContain("lookups (total not known)");
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    const error = { code: "not_found", message: "There is no such address." };
    open({ version: 1, error }, "/app/knowledge", 404);
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
