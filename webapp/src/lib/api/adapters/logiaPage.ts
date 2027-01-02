import { api } from "@/lib/api/client";

/** What a Logia list answers: the rows in `data`, and how the list is paged in `meta` (plus any figures of its own). */
interface Answer<T, Meta> {
  data: T[];
  meta?: Meta & { total?: number; last_page?: number };
}

/** What to ask of a list the service pages, sorts and searches itself. Every part is optional. */
export interface LogiaPageAsk {
  /** The page wanted, from 1. Default 1. */
  page?: number;
  /** Rows to a page; absent, the service's own size. */
  pageSize?: number;
  /** The column to sort by (`desc` sends a leading minus); absent, the service's own order. */
  sort?: { id: string; desc: boolean } | null;
  /** Words to search for (`filter[search]`); an empty or blank text sends none. */
  search?: string;
  /** Filters and other query parameters the read always sends. */
  params?: Record<string, string>;
}

/** One page of a list, in the shape screens read: the rows, the whole count, the last page, and the answer's `meta`. */
export interface LogiaPage<T, Meta = Record<string, never>> {
  rows: T[];
  /** The whole count of the list; the rows of this page when the service sent no count. */
  total: number;
  /** The last page there is; the page asked for when the service sent none. */
  lastPage: number;
  /** The answer's `meta` as it came (figures a list carries beside its paging, such as a total owed); empty when none. */
  meta: Meta;
}

/**
 * The query of a read that wants a list's total and no rows. A service that knows `page[count_only]` answers none;
 * an older one ignores it, so one row is asked for beside it.
 */
export const COUNT_ONLY = { "page[count_only]": "1", "page[size]": "1" } as const;

/**
 * One page of a Logia list (`page[number]`, `page[size]`, `sort`, `filter[search]`), through the app's `api` client so
 * sign-in, refresh, tenant and language apply. A screen reads its lists through this and never builds the page
 * parameters or reads `meta` by hand.
 */
export async function readLogiaPage<T, Meta extends object = Record<string, never>>(
  path: string,
  ask: LogiaPageAsk = {},
): Promise<LogiaPage<T, Meta>> {
  const page = ask.page ?? 1;
  const searchParams: Record<string, string> = { ...ask.params, "page[number]": String(page) };
  if (ask.pageSize !== undefined) searchParams["page[size]"] = String(ask.pageSize);
  if (ask.sort) searchParams.sort = `${ask.sort.desc ? "-" : ""}${ask.sort.id}`;
  const search = ask.search?.trim();
  if (search) searchParams["filter[search]"] = search;
  const answer = (await api.get(path, { searchParams }).json()) as Answer<T, Meta>;
  return {
    rows: answer.data,
    total: answer.meta?.total ?? answer.data.length,
    lastPage: answer.meta?.last_page ?? page,
    meta: (answer.meta ?? {}) as Meta,
  };
}

/**
 * Every row of a Logia list, following the pages one after another. `maxPages` (default 50) ends a list that never
 * says it is done, so a faulty answer cannot read for ever; rows past it are not returned.
 */
export async function readAllLogiaPages<T>(
  path: string,
  ask: Omit<LogiaPageAsk, "page"> & { maxPages?: number } = {},
): Promise<T[]> {
  const { maxPages = 50, ...rest } = ask;
  const rows: T[] = [];
  for (let page = 1; page <= maxPages; page++) {
    const read = await readLogiaPage<T>(path, { ...rest, page });
    rows.push(...read.rows);
    if (page >= read.lastPage) break;
  }
  return rows;
}
