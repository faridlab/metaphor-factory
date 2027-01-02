import { beforeEach, describe, expect, it, vi } from "vitest";

const get = vi.fn();
vi.mock("@/lib/api/client", () => ({ api: { get: (...args: unknown[]) => get(...args) } }));

import { COUNT_ONLY, readAllLogiaPages, readLogiaPage } from "./logiaPage";

beforeEach(() => get.mockReset());

const answers = (...bodies: unknown[]) => {
  for (const body of bodies) get.mockReturnValueOnce({ json: async () => body });
};

describe("reading a page of a Logia list", () => {
  it("sends the page, its size, the order (a leading minus for descending), the search and the fixed filters", async () => {
    answers({ data: [{ id: "a" }], meta: { total: 41, last_page: 3, owed: [1] } });
    const page = await readLogiaPage<{ id: string }, { owed: number[] }>("api/v1/admin/x", {
      page: 2,
      pageSize: 20,
      sort: { id: "clicks_count", desc: true },
      search: "  bio ",
      params: { "filter[status]": "confirmed" },
    });
    expect(get).toHaveBeenCalledWith("api/v1/admin/x", {
      searchParams: {
        "filter[status]": "confirmed",
        "page[number]": "2",
        "page[size]": "20",
        sort: "-clicks_count",
        "filter[search]": "bio",
      },
    });
    expect(page).toEqual({
      rows: [{ id: "a" }],
      total: 41,
      lastPage: 3,
      meta: { total: 41, last_page: 3, owed: [1] },
    });
  });

  it("sends only what was asked, and falls back to the rows and the page asked for when the service sends no paging", async () => {
    answers({ data: [{ id: "a" }, { id: "b" }] });
    const page = await readLogiaPage("p", { search: "  ", sort: null });
    expect(get.mock.calls[0]?.[1].searchParams).toEqual({ "page[number]": "1" });
    expect(page).toEqual({ rows: [{ id: "a" }, { id: "b" }], total: 2, lastPage: 1, meta: {} });
  });
});

describe("counting a Logia list", () => {
  it("asks for the total without the rows, with one row for a service that sends them anyway", async () => {
    answers({ data: [], meta: { total: 7 } });
    await expect(readLogiaPage("p", { params: COUNT_ONLY })).resolves.toMatchObject({ total: 7 });
    expect(get.mock.calls[0]?.[1].searchParams).toMatchObject({
      "page[count_only]": "1",
      "page[size]": "1",
    });
  });
});

describe("reading every page of a Logia list", () => {
  it("follows the pages until the last one", async () => {
    answers(
      { data: [{ id: "a" }], meta: { last_page: 3 } },
      { data: [{ id: "b" }], meta: { last_page: 3 } },
      { data: [{ id: "c" }], meta: { last_page: 3 } },
    );
    const rows = await readAllLogiaPages<{ id: string }>("p", { pageSize: 1 });
    expect(rows.map((r) => r.id)).toEqual(["a", "b", "c"]);
    expect(get.mock.calls.map((c) => c[1].searchParams["page[number]"])).toEqual(["1", "2", "3"]);
  });

  it("stops at maxPages when the service never says it is done", async () => {
    get.mockImplementation(() => ({
      json: async () => ({ data: [{ id: "x" }], meta: { last_page: 99 } }),
    }));
    const rows = await readAllLogiaPages("p", { maxPages: 4 });
    expect(rows).toHaveLength(4);
    expect(get).toHaveBeenCalledTimes(4);
  });

  it("reads one page when the service sends no last page", async () => {
    answers({ data: [{ id: "a" }] });
    expect(await readAllLogiaPages("p")).toEqual([{ id: "a" }]);
    expect(get).toHaveBeenCalledTimes(1);
  });
});
