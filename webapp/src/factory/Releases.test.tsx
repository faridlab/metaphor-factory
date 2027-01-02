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

function open(body: unknown) {
  const fetch = vi.fn(
    async (address: string) =>
      new Response(JSON.stringify(String(address).includes("releases") ? body : decisions)),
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
  it("says what it is for and puts the release that waits first, sent to Needs you", async () => {
    open(fixture);
    await read();
    expect(
      screen.getByText("What is about to go out, what has gone out, and is it safe?"),
    ).toBeTruthy();
    const look = region("Needs a look");
    expect(look.getByText("invoices 2.4.0 waits for your approval.")).toBeTruthy();
    expect(look.getByRole("link", { name: "Decide it on Needs you" })).toBeTruthy();
    expect(look.getByText(/Weekly checks for rate-quotes: Did not run/)).toBeTruthy();
  });

  it("shows what is in the release, its gates, the two signed steps and when it was checked", async () => {
    open(fixture);
    await read();
    const card = region("Prepared: invoices 2.4.0");
    expect(card.getByText("Nothing ships unless approved.")).toBeTruthy();
    expect(
      card.getByText("Cannot go back automatically: this release changes the database"),
    ).toBeTruthy();
    expect(card.getByText(/Opening this page does not check them again/)).toBeTruthy();
    expect(card.getByRole("link", { name: "Run 33" }).getAttribute("href")).toBe("/app/run?id=33");
    expect(card.getByText("Title not known")).toBeTruthy();
    expect(card.getByText(/^Run not known · billing #204/)).toBeTruthy();
    expect(card.getByText("Upgrade from the previous package")).toBeTruthy();
    expect(card.getByText("Approve the release")).toBeTruthy();
    expect(card.getByText("Approve the production deployment")).toBeTruthy();
    expect(card.getByText("Includes every hotfix now running")).toBeTruthy();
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

  it("offers no way back for a deployment that passed, and says what would return and be lost", async () => {
    open(fixture);
    await read();
    const back = region("Going back");
    expect(back.getByText(newest.way_back?.sentence ?? "")).toBeTruthy();
    expect(back.getByText(newest.way_back?.loses ?? "")).toBeTruthy();
    expect(back.getByText("None recorded")).toBeTruthy();
    expect(back.queryByRole("link", { name: "Decide it on Needs you" })).toBeNull();
    expect(screen.getAllByRole("region", { name: "Going back" })).toHaveLength(1);
  });

  it("puts a stopped deployment first, with what is lost and the fixes that go with it", async () => {
    const stopped = {
      ...newest,
      phase: { code: "proposed", sentence: "A check failed after the update." },
      way_back: {
        offered: true,
        sentence: "A way back is proposed.",
        returns: "2.2.1 and the database as it was at the backup.",
        loses: "Everything written after the backup.",
        removes_fixes: { items: [{ incident: 7, run_id: null, title: null }], total: 3 },
      },
    };
    open(changed({ deployments: { items: [stopped], total: 5 } }));
    await read();
    const look = region("Needs a look");
    expect(look.getAllByRole("listitem")[0].textContent).toContain(
      "2.3.0 on primary: A check failed after the update.",
    );
    const back = region("Going back");
    expect(back.getByText("Everything written after the backup.")).toBeTruthy();
    expect(back.getByText(/Incident 7: title not known/)).toBeTruthy();
    expect(back.getByText("and 2 more")).toBeTruthy();
    expect(back.getByRole("link", { name: "Decide it on Needs you" })).toBeTruthy();
    expect(region("Deployments").getByText("and 4 more")).toBeTruthy();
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

  it("says when the evidence is old, never checked, or the database effect is not known", async () => {
    open(withRelease({ checked_at: "2026-12-30T00:00:00Z" }));
    await read();
    expect(region("Needs a look").getByText(/It may have changed since/)).toBeTruthy();
    cleanup();
    open(
      withRelease({
        checked_at: null,
        database: { code: "not_known", sentence: "Whether it changes the database is not known" },
        hotfixes: { code: "not_checked", sentence: "Not checked.", items: [], total: 0 },
      }),
    );
    await read();
    expect(region("Needs a look").getByText(/has not been checked/)).toBeTruthy();
    expect(main()).toContain("Evidence and signature not checked.");
    expect(main()).toContain("Whether it changes the database is not known");
    expect(main()).toContain("Hotfixes now running: not known");
  });

  it("lists past releases and weekly checks, with what is not known and how many more", async () => {
    open(fixture);
    await read();
    const past = region("Past releases");
    expect(past.getByText("and 6 more")).toBeTruthy();
    expect(past.getByText(/approved not known by not known/)).toBeTruthy();
    const weekly = region("Weekly checks");
    expect(weekly.getByText("Not run")).toBeTruthy();
    expect(weekly.getByText(/Commit not known · not checked/)).toBeTruthy();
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
});
