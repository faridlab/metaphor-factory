import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import decisions from "./fixtures/decisions.json";
import fixture from "./fixtures/releases.json";
import work from "./fixtures/work.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown, status = 200) {
  const fetch = vi.fn(
    async (address: string) =>
      new Response(JSON.stringify(String(address).includes("releases") ? body : decisions), {
        status,
      }),
  );
  vi.stubGlobal("fetch", fetch);
  setUpShell();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider
            router={
              buildRouter(createMemoryHistory({ initialEntries: ["/app/releases"] })) as never
            }
          />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { client, fetch };
}

const region = (name: string) => within(screen.getByRole("region", { name }));
const read = () => screen.findByText(/^Read /);
const { prepared, deployments } = fixture.data;
const [release] = prepared.items;
const [newest] = deployments.items;
const changed = (data: object) => ({ ...fixture, data: { ...fixture.data, ...data } });
const withRelease = (part: object) =>
  changed({ prepared: { items: [{ ...release, ...part }], total: 1 } });
const main = () => screen.getByRole("main").textContent ?? "";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Releases", () => {
  it("sums up the release and puts the one that waits first, sent to Needs you", async () => {
    open(fixture);
    await read();
    expect(
      screen.getByText("invoices 2.4.0 is prepared with 3 changes: 6 of 6 gates passed."),
    ).toBeTruthy();
    const look = region("Needs a look");
    expect(look.getByText("invoices 2.4.0 waits for your approval.")).toBeTruthy();
    // One for the way back that waits, one for the release that waits.
    expect(look.getAllByRole("link", { name: "Decide it on Needs you" })).toHaveLength(2);
    expect(look.getByText(/Weekly checks for rate-quotes: Did not run/)).toBeTruthy();
  });

  it("shows what is in the release, its gates, the two signed steps and when it was checked", async () => {
    open(fixture);
    await read();
    const card = region("Prepared: invoices 2.4.0");
    expect(card.getByText("Nothing ships unless approved.")).toBeTruthy();
    expect(
      card.getByText(
        "Whether this release changes the database is not known until a deployment reads it",
      ),
    ).toBeTruthy();
    expect(card.queryByText(/Cannot go back automatically/)).toBeNull();
    expect(card.getByText(/^Checked when a deployment starts/)).toBeTruthy();
    expect(card.getByText(/Opening this page does not check them again/)).toBeTruthy();
    expect(card.getByText("Upgrade from the previous package")).toBeTruthy();
    expect(card.getByRole("heading", { name: "6 of 6 gates passed" })).toBeTruthy();
    expect(card.getByText("Approve the release")).toBeTruthy();
    expect(card.getByText("Approve the production deployment")).toBeTruthy();
    expect(card.getAllByText("Not signed")).toHaveLength(2);
    expect(card.getByText("Includes every hotfix now running")).toBeTruthy();
    expect(card.getByRole("link", { name: "Decide it on Needs you" })).toBeTruthy();
    const contents = region("In invoices 2.4.0");
    expect(contents.getByRole("link", { name: "Run 33" }).getAttribute("href")).toBe(
      "/app/run?id=33",
    );
    expect(contents.getByText(/^Title not known/)).toBeTruthy();
    expect(contents.getByText(/^Run not known · billing #203/)).toBeTruthy();
    expect(contents.getByText(/Incident 2: title not known/)).toBeTruthy();
  });

  it("offers no second place to decide and no command that changes anything", async () => {
    open(fixture);
    await read();
    const commands = [...screen.getByRole("main").querySelectorAll("code")].map(
      (c) => c.textContent,
    );
    expect(commands.filter((c) => c?.startsWith("metaphor-factory"))).toEqual([
      release.check_command,
    ]);
    expect(screen.queryByRole("button", { name: /approve|go back|deploy/i })).toBeNull();
  });

  it("agrees with the inbox item and with the run on the board", () => {
    const item = decisions.data.groups.blocking.items.find((i) => i.kind === "release_approval");
    expect(item?.title).toBe("Release 2.4 of invoices");
    expect(item?.project).toBe(release.project);
    expect(item?.deadline).toBeNull();
    expect(item?.options.some((o) => o.command?.includes(release.digest))).toBe(true);
    const cards = work.data.stages.flatMap((stage): { run_id: number }[] => stage.items);
    const run = release.contents.items[0];
    expect(cards.find((c) => c.run_id === run.run_id)).toMatchObject({
      title: run.title,
      tracker: run.tracker,
      issue: run.issue,
    });
  });

  it("puts the proposed way back first, with what is lost and the fixes that go with it", async () => {
    open(fixture);
    await read();
    const [first] = region("Needs a look").getAllByRole("listitem");
    expect(first.textContent).toContain(`2.3.1 on invoices: ${newest.way_back?.sentence}`);
    expect(within(first).getByRole("link", { name: "Decide it on Needs you" })).toBeTruthy();
    const back = region("Going back");
    expect(back.getByText(newest.way_back?.loses ?? "")).toBeTruthy();
    expect(back.getByText("Which later fixes would be removed is not known")).toBeTruthy();
    expect(back.queryByText(/Incident 2|Run 36/)).toBeNull();
    expect(back.getByRole("link", { name: "Decide it on Needs you" })).toBeTruthy();
    expect(screen.getAllByRole("region", { name: "Going back" })).toHaveLength(1);
    expect(region("Deployments").getByText("and 4 more")).toBeTruthy();
  });

  it("offers no way back when none is proposed, and shows a stopped deployment without one", async () => {
    const stopped = {
      ...newest,
      phase: { code: "blocked", sentence: "The update did not finish." },
      way_back: {
        offered: false,
        sentence: "No way back is proposed.",
        returns: "Not known.",
        loses: "Not known.",
        removes_fixes: { items: [], total: 0 },
      },
    };
    open(changed({ deployments: { items: [stopped], total: 1 } }));
    await read();
    const look = region("Needs a look");
    expect(look.getByText("2.3.1 on invoices: The update did not finish.")).toBeTruthy();
    const back = region("Going back");
    expect(back.getByText("None recorded")).toBeTruthy();
    expect(back.queryByRole("link", { name: "Decide it on Needs you" })).toBeNull();
  });

  it("calls out a signature that is no longer valid and says who signed the other step", async () => {
    open(
      withRelease({
        state: { code: "signature_invalid", sentence: "The signature is no longer valid." },
        steps: [
          { ...release.steps[0], state: { code: "invalid", sentence: "The key was removed." } },
          {
            ...release.steps[1],
            state: { code: "signed", sentence: "Signed" },
            by: null,
            signed_at: null,
          },
        ],
      }),
    );
    await read();
    expect(
      region("Needs a look").getByText("invoices 2.4.0: The signature is no longer valid."),
    ).toBeTruthy();
    const card = region("Prepared: invoices 2.4.0");
    expect(card.getByText("Not valid")).toBeTruthy();
    expect(card.getByText("By not known, not known")).toBeTruthy();
  });

  it("leaves no gap before the colon when the version cannot be read", async () => {
    const state = { code: "signature_invalid", sentence: "The release approval is not valid." };
    open(withRelease({ version: "", state }));
    await read();
    expect(
      region("Needs a look").getByText("invoices: The release approval is not valid."),
    ).toBeTruthy();
  });

  it("gives no counts or empty facts when the evidence cannot be trusted", async () => {
    const state = { code: "evidence_changed", sentence: "The release evidence cannot be trusted." };
    const none = { items: [], total: 0 };
    const empty = { version: "", tag: "", commit: "", previous_version: null, workspace: null };
    open(withRelease({ ...empty, state, contents: none, gates: none }));
    await read();
    expect(screen.getAllByText("invoices: The release evidence cannot be trusted.")).toHaveLength(
      2,
    );
    expect(main()).not.toContain("is prepared with");
    const card = screen.getByRole("region", { name: "Prepared: invoices" });
    expect(card.textContent).not.toMatch(/commit|tag ·|after not known|Workspace not known/);
  });

  it("counts no gates or changes that were lost with the evidence, and keeps real ones", async () => {
    const state = { code: "evidence_changed", sentence: "The release evidence cannot be trusted." };
    const none = { items: [], total: 0 };
    open(withRelease({ state, contents: none, gates: none }));
    await read();
    expect(main()).not.toMatch(/0 of 0|0 changes|Nothing is listed/);
    expect(
      screen.getByText("What is in this release is not known until it is prepared again."),
    ).toBeTruthy();
    cleanup();
    open(withRelease({ state }));
    await read();
    const card = region("Prepared: invoices 2.4.0");
    expect(card.getByRole("heading", { name: "6 of 6 gates passed" })).toBeTruthy();
    expect(region("In invoices 2.4.0").getByText("invoices 2.4.0 · 3 changes")).toBeTruthy();
  });

  it("warns that it cannot go back only when the release is known to change the database", async () => {
    const database = { code: "changed", sentence: "This release changes the database." };
    open(withRelease({ database }));
    await read();
    expect(
      region("Prepared: invoices 2.4.0").getByText(
        "Cannot go back automatically: this release changes the database",
      ),
    ).toBeTruthy();
    expect(main()).not.toContain("is not known until a deployment reads it");
    cleanup();
    open(
      withRelease({
        hotfixes: { code: "not_checked", sentence: "Not checked.", items: [], total: 0 },
      }),
    );
    await read();
    expect(main()).toContain("Hotfixes now running: not known");
  });

  it("lists the fixes a way back would remove when the program supplies them", async () => {
    const removes_fixes = { items: [{ incident: 2, run_id: 36, title: null }], total: 1 };
    const way_back = { ...newest.way_back, removes_fixes };
    open(changed({ deployments: { items: [{ ...newest, way_back }], total: 1 } }));
    await read();
    const back = region("Going back");
    expect(back.getByText(/Incident 2: title not known/)).toBeTruthy();
    expect(back.queryByText(/is not known/)).toBeNull();
  });

  it("lists past releases and weekly checks, with what is not known and how many more", async () => {
    open(fixture);
    await read();
    const past = region("Past releases");
    expect(past.getByText("and 6 more")).toBeTruthy();
    expect(past.getByText("10 releases")).toBeTruthy();
    expect(past.getByText("Approved by not known")).toBeTruthy();
    expect(past.getByText("Where it went is not known")).toBeTruthy();
    const weekly = region("Weekly checks");
    expect(weekly.getByText("Not run")).toBeTruthy();
    expect(weekly.getByText(/Commit not known · time of check not recorded/)).toBeTruthy();
    expect(weekly.getByText("Browser walk")).toBeTruthy();
    expect(region("Deployments").getAllByText(/checked when a deployment starts/)).toHaveLength(2);
  });

  it("counts only the listed gates when the list is cut short, and names a failed one", async () => {
    const [gate] = release.gates.items;
    const outcome = { code: "failed", sentence: "Failed" };
    open(withRelease({ gates: { items: [{ ...gate, outcome }], total: 4 } }));
    await read();
    const card = region("Prepared: invoices 2.4.0");
    expect(card.getByRole("heading", { name: "0 of 1 listed gates passed" })).toBeTruthy();
    expect(card.getByText("Failed")).toBeTruthy();
    expect(card.getByText("and 3 more")).toBeTruthy();
  });

  it("says when nothing is recorded yet", async () => {
    const none = { items: [], total: 0 };
    open(changed({ prepared: none, deployments: none, past: none, weekly: null }));
    expect(await screen.findByText("Nothing recorded yet")).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Needs a look" })).toBeNull();
  });

  it("claims nothing for the sections that are empty", async () => {
    const none = { items: [], total: 0 };
    open(changed({ prepared: none, deployments: none, weekly: null }));
    await read();
    expect(screen.getByText("No release is prepared.")).toBeTruthy();
    expect(
      screen.getByText("What is about to go out, what has gone out, and is it safe?"),
    ).toBeTruthy();
    expect(screen.getByText("Nothing has been deployed.")).toBeTruthy();
    expect(screen.getByText("No weekly checks are recorded.")).toBeTruthy();
    expect(screen.getByText("Nothing here needs a look.")).toBeTruthy();
  });

  it("keeps what was read and says so when a refresh fails", async () => {
    const { client, fetch } = open(fixture);
    await read();
    fetch.mockRejectedValue(new Error("down"));
    await act(() => client.refetchQueries());
    expect(await screen.findByText("Could not refresh")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Prepared: invoices 2.4.0" })).toBeTruthy();
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    open({ version: 1, error: { code: "not_found", message: "There is no such address." } }, 404);
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByText("This was deleted or never existed")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
