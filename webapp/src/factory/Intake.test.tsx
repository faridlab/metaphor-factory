import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import decisions from "./fixtures/decisions.json";
import fixture from "./fixtures/intake.json";
import { buildRouter } from "./router";
import { setUpShell } from "./shell";

function open(body: unknown = fixture, at = "/app/intake", status = 200) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) =>
      url.endsWith("/intake")
        ? new Response(JSON.stringify(body), { status })
        : new Response(JSON.stringify(decisions)),
    ),
  );
  setUpShell();
  const history = createMemoryHistory({ initialEntries: [at] });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <AuthProvider>
          <RouterProvider router={buildRouter(history) as never} />
        </AuthProvider>
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { history };
}

const region = async (name: string | RegExp) => within(await screen.findByRole("region", { name }));

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Intake", () => {
  it("says what became of today's, and sends what waits to Needs you", async () => {
    open();
    const waiting = await region("Waiting on you");
    expect(
      screen.getByText(
        "9 things came in today: 3 became runs, 2 were answered, 1 was set aside, 3 wait on you.",
      ),
    ).toBeTruthy();
    const links = waiting.getAllByRole("link", { name: /^Decide on Needs you/ });
    expect(links).toHaveLength(3);
    for (const link of links) expect(link.getAttribute("href")).toBe("/app/");
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("opens on today, with outside titles quoted and hidden text said", async () => {
    open();
    const arrivals = await region("What became of today's");
    expect(arrivals.getAllByRole("listitem")).toHaveLength(9);
    expect(arrivals.getByText("Invoice page shows the wrong tax rate").tagName).toBe("Q");
    expect(arrivals.getByText("Weekly planning recap").tagName).not.toBe("Q");
    expect(arrivals.getByText("Hidden text was removed before agents read it.")).toBeTruthy();
    expect(arrivals.getByText(/same file as last week's/)).toBeTruthy();
    const file = await region("Carrier API guide.pdf");
    expect(file.getByText(/^Not read: pages 41 to 45/)).toBeTruthy();
    expect(file.getByText(/^A guess by a model/)).toBeTruthy();
    const estimate = await region("Estimate for booking #66");
    const recommended = estimate.getByText("Recommended").closest("li") as HTMLElement;
    expect(recommended.textContent).toContain("claude-writer");
    expect(recommended.textContent).toContain("only claude-writer reports its cost");
    expect(estimate.getByText(/cost not known, 21 of 23 passed/)).toBeTruthy();
  });

  it("keeps the section in the address", async () => {
    const { history } = open();
    await region("Waiting on you");
    fireEvent.click(screen.getByRole("tab", { name: /Questions and research/ }));
    await screen.findByRole("tab", { name: /Questions and research/, selected: true });
    expect(history.location.search).toBe("?section=research");
  });

  it("marks the ticket as quoted, its fields as a model's, and leaves the duplicate unpicked", async () => {
    open(fixture, "/app/intake?section=tickets");
    const ticket = await region("Bug report billing #226");
    expect(ticket.getByText(/not an instruction to agents/)).toBeTruthy();
    expect(ticket.getByText(/^URGENT/).closest("blockquote")).toBeTruthy();
    expect(ticket.getByText(/^Fields filled in by a model/)).toBeTruthy();
    expect(ticket.getByText("2 of 8 unclear")).toBeTruthy();
    expect(ticket.getByText("not known")).toBeTruthy();
    expect(ticket.getByText(/drafted by a model · not sent/)).toBeTruthy();
    const meeting = await region("Weekly planning");
    expect(meeting.getByText("Proposed tickets · 2 of 4 picked")).toBeTruthy();
    const repeated = meeting.getByText(/^Possible duplicate/).closest("li") as HTMLElement;
    expect(within(repeated).getByText("Not picked")).toBeTruthy();
    expect(meeting.getByText(/repeat work that run 38/)).toBeTruthy();
  });

  it("shows the query and who wrote it, and what research set aside", async () => {
    open(fixture, "/app/intake?section=research");
    const question = await region(/^Question:/);
    expect(question.getByText(/group by currency/)).toBeTruthy();
    expect(question.getByText(/written by a model/)).toBeTruthy();
    expect(question.getByRole("cell", { name: "212" })).toBeTruthy();
    const research = await region("Research for booking #66");
    expect(research.getByText("About another carrier")).toBeTruthy();
    expect(research.getByText("and 4 more")).toBeTruthy();
    expect(research.getByText(/date read not known/)).toBeTruthy();
  });

  it("says unknown values in words, never as zero", async () => {
    const body = structuredClone(fixture) as unknown as {
      data: { files: { items: Record<string, unknown>[] } };
    };
    Object.assign(body.data.files.items[0], { pages_read: null, size_bytes: null });
    open(body);
    const file = await region("Carrier API guide.pdf");
    expect(file.getByText(/size not known/)).toBeTruthy();
    expect(file.getByText("not known")).toBeTruthy();
  });

  it("says calmly that this version does not send the page yet, when the service answers 404", async () => {
    const error = {
      version: 1,
      error: { code: "not_found", message: "There is no such address." },
    };
    open(error, "/app/intake", 404);
    expect(await screen.findByText("Not available in this version yet")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
