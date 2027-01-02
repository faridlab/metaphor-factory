import ky from "ky";
import { beforeAll, describe, expect, it } from "vitest";
import { logiaSession, logiaWire, registerRoutes } from "./logia";
import { UnsupportedOperation } from "./types";

/**
 * The Logia adapter against a RUNNING Logia store. Skipped unless these are set:
 *
 *   LOGIA_LIVE_URL=http://localhost:18083 LOGIA_LIVE_EMAIL=… LOGIA_LIVE_PASSWORD=… pnpm test logia.live
 *
 * or, with a token already issued for a staff user, `LOGIA_LIVE_TOKEN=…` in place of the email and password.
 *
 * The fixtures in `logia.test.ts` prove the adapter does what its author believed; this proves
 * that belief against the real API. It reads only (a staff sign-in and list calls), and expects
 * a store with a `commerce/products` resource. Counts are compared, never hard-coded.
 */
// The app's tsconfig carries no Node types; the test runner provides `process`.
declare const process: { env: Record<string, string | undefined> };

const url = process.env.LOGIA_LIVE_URL;
const email = process.env.LOGIA_LIVE_EMAIL ?? "";
const password = process.env.LOGIA_LIVE_PASSWORD ?? "";
// An already-issued Sanctum token stands in for the sign-in, for a store whose password is not at hand.
const presetToken = process.env.LOGIA_LIVE_TOKEN ?? "";

describe.skipIf(!url)("logia adapter against a live store", () => {
  let token = "";
  // biome-ignore lint/suspicious/noExplicitAny: ky's instance type is not needed here
  let http: any;

  beforeAll(async () => {
    const anonymous = ky.create({ prefix: url, headers: { Accept: "application/json" } });
    // The live account has no two-factor on, so the sign-in answers a token.
    token =
      presetToken || ((await logiaSession.login(anonymous, email, password, false)) as string);
    http = ky.create({
      prefix: url,
      headers: { Accept: "application/json", Authorization: `Bearer ${token}` },
    });
  });

  /** One generated-style call (`/api/v1/<context>/<resource>?…`) through the adapter. */
  async function list(query: string) {
    const r = logiaWire.request({
      url: `${url}/api/v1/commerce/products${query}`,
      init: { method: "GET" },
    });
    const res = await fetch(r.url, {
      headers: { Accept: "application/json", Authorization: `Bearer ${token}` },
    });
    const adapted = await logiaWire.response(res, r);
    return { status: res.status, body: await adapted.json() };
  }

  it("lists a nested collection through the route map", async () => {
    registerRoutes({ "commerce/stock-levels": "stock/levels" });
    const r = logiaWire.request({
      url: `${url}/api/v1/commerce/stock-levels?page=1&limit=2`,
      init: { method: "GET" },
    });
    const res = await fetch(r.url, {
      headers: { Accept: "application/json", Authorization: `Bearer ${token}` },
    });
    expect(res.status).toBe(200);
    const body = await (await logiaWire.response(res, r)).json();
    expect(body.success).toBe(true);
    expect(Array.isArray(body.data)).toBe(true);
    expect(body.meta.total).toBeGreaterThanOrEqual(0);
  });

  it("signs in and reads who is signed in", async () => {
    expect(token.length).toBeGreaterThan(10);
    const me = await logiaSession.profile(http);
    if (email) expect(me.email).toBe(email);
    expect(me.id).toBeTruthy();
  });

  it("reads a list as the envelope the generated client expects", async () => {
    const { status, body } = await list("?page=1&limit=2");
    expect(status).toBe(200);
    expect(body.success).toBe(true);
    expect(body.data.length).toBeLessThanOrEqual(2);
    expect(body.meta.total).toBeGreaterThan(0);
    expect(body.meta.limit).toBe(2);
    expect(body.meta.total_pages).toBeGreaterThan(0);
  });

  it("pages: the second page holds other rows than the first", async () => {
    const a = await list("?page=1&limit=2&sort=created_at");
    const b = await list("?page=2&limit=2&sort=created_at");
    expect(b.body.meta.page).toBe(2);
    expect(b.body.data[0].id).not.toBe(a.body.data[0].id);
  });

  it("filters by equality and narrows the total", async () => {
    const all = await list("?limit=1");
    const some = await list("?limit=1&status=draft");
    expect(some.status).toBe(200);
    expect(some.body.meta.total).toBeLessThan(all.body.meta.total);
  });

  it("matches text with the wildcards stripped, as a Backbone caller writes them", async () => {
    const { body } = await list("?limit=1&name[ilike]=%25a%25");
    expect(body.meta.total).toBeGreaterThan(0);
  });

  it("refuses [neq] before sending it, because Logia applies it as equality", async () => {
    await expect(list("?limit=1&status[ne]=draft")).rejects.toBeInstanceOf(UnsupportedOperation);
  });

  it("answers an unknown sort with a Problem Details error", async () => {
    const { status, body } = await list("?limit=1&sort=no_such_column");
    expect(status).toBe(400);
    expect(body.code).toBe("invalid_query");
  });
});
