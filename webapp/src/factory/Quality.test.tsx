import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import fixture from "./fixtures/quality.json";
import type { Quality } from "./quality.types";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown = fixture, at = "/app/quality", status = 200) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response(JSON.stringify(body), { status })),
  );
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
  return router;
}

const region = (name: string) => within(screen.getByRole("region", { name }));
const read = () => screen.findByRole("region", { name: "Needs a look" });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Quality", () => {
  it("opens on the scores, with a lower score that may be chance said as lower", async () => {
    open();
    await read();
    const roles = within(screen.getByRole("list", { name: "Roles" }));
    expect(roles.getByText("−5 pts lower").getAttribute("data-tone")).toBe("warn");
    expect(roles.getByText("no earlier version scored")).toBeTruthy();
    expect(roles.getByText(/Their work is not scored/)).toBeTruthy();
    const card = region("Scorecard");
    expect(card.getByText("Lower, may be chance")).toBeTruthy();
    expect(card.getByText(/2 of 14 shown/)).toBeTruthy();
    expect(screen.queryByText(/regress/i)).toBeNull();
    expect(region("Where cases come from").getByText("Bugs found after a merge")).toBeTruthy();
  });

  it("sends what needs a decision to Needs you, and offers no button that decides", async () => {
    open();
    await read();
    const links = region("Needs a look").getAllByRole("link", { name: "Decide on Needs you" });
    expect(links).toHaveLength(2);
    expect(links[0].getAttribute("href")).toBe("/app/");
    expect(region("Needs a look").queryByRole("button")).toBeNull();
  });

  it("keeps the section in the address", async () => {
    const router = open();
    await read();
    fireEvent.click(screen.getByRole("tab", { name: /^Versions/ }));
    await screen.findByRole("region", { name: "Version history" });
    expect(router.state.location.search).toEqual({ section: "versions" });
  });

  it("compares two versions on the same cases and narrows the list", async () => {
    open(fixture, "/app/quality?section=versions");
    await read();
    const compare = region("Compare versions");
    expect(compare.getByText("7 of 8")).toBeTruthy();
    expect(compare.getByText("5 of 8")).toBeTruthy();
    expect(compare.getByText(/3 newly fail, 1 newly pass/)).toBeTruthy();
    const rows = () =>
      within(compare.getByRole("list", { name: "Cases compared" })).getAllByRole("listitem");
    expect(rows()).toHaveLength(8);
    fireEvent.click(compare.getByRole("button", { name: /^Failing in v7/ }));
    expect(rows()).toHaveLength(3);
    expect(compare.getByRole("link", { name: "Decide on Needs you" })).toBeTruthy();
    const history = region("Version history");
    expect(history.getByText(/who: not known/)).toBeTruthy();
    expect(history.getByText(/what changed: not known/)).toBeTruthy();
    expect(history.getByRole("img", { name: /71%, 78%, 84%, 89%, 93%, 88%/ })).toBeTruthy();
  });

  it("shows a finding to grade with no suggested grade", async () => {
    open(fixture, "/app/quality?section=grading");
    await read();
    const grade = region("Grade findings");
    expect(grade.getByText("4 of 6 graded")).toBeTruthy();
    expect(grade.getByText("Your grade: not given yet.")).toBeTruthy();
    expect(grade.getByRole("link", { name: "Run 40" })).toBeTruthy();
    expect(grade.queryByText(/recommended/i)).toBeNull();
    expect(grade.queryByRole("button")).toBeNull();
    expect(screen.queryByRole("textbox")).toBeNull();
    const practice = region("Practice changes");
    expect(practice.getByText("Missed: Migration with no way back")).toBeTruthy();
    expect(practice.getAllByText(/missed, round/)).toHaveLength(2);
  });

  it("says what is not known in words, never as zero", async () => {
    const body = structuredClone(fixture) as unknown as { data: Quality };
    const [reviewer] = body.data.roles.items;
    reviewer.passed = null;
    reviewer.beyond_chance = null;
    const { focus } = body.data;
    if (focus) {
      focus.metrics[0].value = null;
      focus.rerun.cost_per_case_usd = null;
    }
    open(body);
    await read();
    const card = region("Scorecard");
    expect(card.getByText("not known of 120 cases passed")).toBeTruthy();
    expect(card.getAllByText("change not known").length).toBeGreaterThan(0);
    expect(card.queryByText("0%")).toBeNull();
    expect(screen.getByText(/estimated at not known a case/)).toBeTruthy();
  });

  it("says the page is not available when the service does not send it", async () => {
    open(
      { version: 1, error: { code: "not_found", message: "There is no such address." } },
      "/app/quality",
      404,
    );
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByRole("tab")).toBeNull();
  });
});
