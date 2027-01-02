import { afterEach, describe, expect, it, vi } from "vitest";
import { type Decisions, dataAddress, type FactoryError, readFactory } from "./api";
import fixture from "./fixtures/decisions.json";

const answers = (body: unknown, status = 200) =>
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(JSON.stringify(body), { status })));

const failure = () => readFactory("decisions").catch((error: FactoryError) => error);

afterEach(() => vi.unstubAllGlobals());

describe("the envelope reader", () => {
  it("reads the data, the time and the person from the versioned address", async () => {
    answers(fixture);
    const answer = await readFactory<Decisions>("decisions");
    expect(answer.readAt).toBe(fixture.read_at);
    expect(answer.person).toEqual({ name: null, role: null });
    expect(answer.data.groups.blocking.items[2].waiting_since).toBeNull();
    expect(fetch).toHaveBeenCalledWith(dataAddress("decisions"), expect.anything());
  });

  it("finds the data beside the page's folder, wherever the page is served", () => {
    expect(dataAddress("decisions", "http://127.0.0.1:7420/app/")).toBe(
      "http://127.0.0.1:7420/api/v1/decisions",
    );
    expect(dataAddress("work", "http://127.0.0.1:7420/console-abc/app/now")).toBe(
      "http://127.0.0.1:7420/console-abc/api/v1/work",
    );
    expect(dataAddress("decisions", "http://localhost:5173/")).toBe(
      "http://localhost:5173/api/v1/decisions",
    );
  });

  it("passes on the program's own error", async () => {
    answers({ version: 1, error: { code: "no_store", message: "There are no records yet." } }, 503);
    expect(await failure()).toMatchObject({
      code: "no_store",
      message: "There are no records yet.",
      status: 503,
    });
  });

  it("refuses an answer of another version or shape", async () => {
    answers({ version: 2, data: {} });
    expect(await failure()).toMatchObject({ code: "unreadable" });
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response("<html>", { status: 404 })));
    expect(await failure()).toMatchObject({ code: "unreadable", status: 404 });
  });

  it("says when nothing answers", async () => {
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("refused")));
    expect(await failure()).toMatchObject({ code: "unreachable", status: 0 });
  });
});
