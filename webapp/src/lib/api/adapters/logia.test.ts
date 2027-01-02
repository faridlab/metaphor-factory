import { describe, expect, it } from "vitest";
import {
  KNOWN_DEFECTS,
  logiaSession,
  logiaWire,
  mapLogiaPermissions,
  mapTail,
  registerRoutes,
  resolveCollection,
  rewrite,
  translateQuery,
} from "./logia";
import { UnsupportedOperation } from "./types";

const q = (s: string) => Object.fromEntries(translateQuery(new URLSearchParams(s)));
const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const req = { url: "u", init: {} };

describe("logia query", () => {
  it("pages as page[number] and page[size], clamped to the API's maximum", () => {
    expect(q("page=3&limit=25")).toEqual({ "page[number]": "3", "page[size]": "25" });
    expect(q("limit=500")["page[size]"]).toBe("100");
  });

  it("sends search as filter[search] and a keyset cursor as page[cursor]", () => {
    expect(q("search=kaos&after=abc")).toEqual({ "filter[search]": "kaos", "page[cursor]": "abc" });
  });

  it("refuses a backwards cursor", () => {
    expect(() => q("before=abc")).toThrow(UnsupportedOperation);
  });

  it("sends plain equality as filter[field]", () => {
    expect(q("status=active&status[eq]=draft")).toEqual({ "filter[status]": "draft" });
  });

  it("keeps ordered operators and spells >= and <= the way Logia does", () => {
    expect(q("price[gte]=10&price[gteq]=11&age[lt]=3&age[lteq]=4")).toMatchObject({
      "filter[price][gte]": "11",
      "filter[age][lt]": "3",
      "filter[age][lte]": "4",
    });
  });

  it("strips the wildcards a Backbone caller writes, because Logia adds its own", () => {
    expect(q("name[like]=%jo%")).toEqual({ "filter[name][like]": "jo" });
    expect(q("name[ilike]=%jo%")).toEqual({ "filter[name][ilike]": "jo" });
    expect(q("name[contain]=jo")).toEqual({ "filter[name][like]": "jo" });
  });

  it("maps set, range and null operators", () => {
    expect(q("s[in]=a,b&s[notin]=c&n[between]=1,3&d[isnull]=1&d[isnotnull]=1")).toEqual({
      "filter[s][in]": "a,b",
      "filter[s][nin]": "c",
      "filter[n][between]": "1,3",
      "filter[d][null]": "1",
      "filter[d][notnull]": "1",
    });
  });

  it("joins every sort form into one comma list", () => {
    expect(q("sort=-a,b")).toEqual({ sort: "-a,b" });
    expect(q("name[orderby]=desc&age[orderby]=asc")).toEqual({ sort: "-name,age" });
    expect(q("sort_by=name&sort_order=desc")).toEqual({ sort: "-name" });
  });

  it("drops what Logia has no use for, and passes include through", () => {
    expect(q("fields=a,b&searchfields=x&estimate=true&include=brand")).toEqual({
      include: "brand",
    });
  });

  it("refuses an operator it has no equivalent for, rather than drop the filter", () => {
    for (const op of ["notlike", "notcontain", "startwith", "endwith", "notbetween", "or"]) {
      expect(() => q(`name[${op}]=x`), op).toThrow(UnsupportedOperation);
    }
  });

  it("sends every spelling of not-equal as Logia's [neq], which it reads as the conventions say", () => {
    expect(KNOWN_DEFECTS.size).toBe(0);
    for (const op of ["ne", "noteq", "neq"]) {
      expect(q(`status[${op}]=draft`), op).toEqual({ "filter[status][neq]": "draft" });
    }
  });

  it("carries a list and a not-in list as comma lists, whatever their length", () => {
    expect(q("status[in]=draft,active&kind[notin]=a,b,c")).toEqual({
      "filter[status][in]": "draft,active",
      "filter[kind][nin]": "a,b,c",
    });
  });
});

describe("logia paths", () => {
  const base = "http://api.test/api/v1";

  it("puts the context and resource under /admin, hyphenating the resource", () => {
    // A name no route map would hold: an app's own src/generated/logia-routes.json must not change this.
    expect(rewrite(`${base}/commerce/price_snapshots`, "GET").url).toBe(
      "http://api.test/api/v1/admin/commerce/price-snapshots",
    );
  });

  it("resolves a nested collection through the route map, whichever way the client spells it", () => {
    const routes = { "commerce/stock-levels": "stock/levels" };
    expect(resolveCollection("commerce", "stock-levels", routes)).toBe("stock/levels");
    expect(resolveCollection("commerce", "stock_levels", routes)).toBe("stock/levels");
    expect(resolveCollection("commerce", "products", routes)).toBe("products");
    expect(resolveCollection("payments", "stock-levels", routes)).toBe("stock-levels");
  });

  it("rewrites a nested collection's list, record and query to the real nested path", () => {
    registerRoutes({ "commerce/stock-levels": "stock/levels" });
    expect(rewrite(`${base}/commerce/stock_levels?page=2&limit=5`, "GET").url).toBe(
      "http://api.test/api/v1/admin/commerce/stock/levels?page[number]=2&page[size]=5",
    );
    expect(rewrite(`${base}/commerce/stock-levels/abc-123`, "GET").url).toBe(
      "http://api.test/api/v1/admin/commerce/stock/levels/abc-123",
    );
  });

  it("rewrites the query of a list in the same call", () => {
    const { url } = rewrite(`${base}/commerce/products?page=2&limit=10&status=active`, "GET");
    expect(decodeURIComponent(url)).toBe(
      "http://api.test/api/v1/admin/commerce/products?page[number]=2&page[size]=10&filter[status]=active",
    );
  });

  it("leaves a URL that is not a generated resource alone", () => {
    expect(rewrite("http://api.test/auth/login", "POST")).toEqual({
      url: "http://api.test/auth/login",
      method: "POST",
    });
  });

  it("maps the operations Logia offers", () => {
    expect(mapTail("GET", "")).toEqual({ method: "GET", tail: "" });
    expect(mapTail("PATCH", "/abc")).toEqual({ method: "PATCH", tail: "/abc" });
    expect(mapTail("GET", "/trash")).toEqual({ method: "GET", tail: "/trash" });
    expect(mapTail("POST", "/abc/restore")).toEqual({ method: "POST", tail: "/abc/restore" });
    expect(mapTail("DELETE", "/trash/abc")).toEqual({ method: "DELETE", tail: "/abc/force" });
    expect(mapTail("POST", "/bulk")).toEqual({ method: "POST", tail: "/bulk" });
    expect(mapTail("POST", "/delete/bulk")).toEqual({ method: "DELETE", tail: "/bulk" });
  });

  it("refuses the operations Logia does not offer, with a reason", () => {
    for (const [method, tail] of [
      ["GET", "/count"],
      ["GET", "/aggregate"],
      ["POST", "/upsert"],
      ["DELETE", "/empty"],
      ["GET", "/trash/abc"],
      ["HEAD", "/abc"],
      ["POST", "/restore/bulk"],
    ] as const) {
      expect(() => mapTail(method, tail), `${method} ${tail}`).toThrow(UnsupportedOperation);
    }
  });

  it("does not send credentials: a bearer token needs none", () => {
    expect(logiaWire.credentials).toBe("same-origin");
  });
});

describe("logia responses", () => {
  it("reads a list as the Backbone envelope the generated client expects", async () => {
    const res = await logiaWire.response(
      json({
        data: [{ id: "a" }],
        links: {},
        meta: { current_page: 2, per_page: 25, last_page: 13, total: 312 },
      }),
      req,
    );
    expect(await res.json()).toMatchObject({
      success: true,
      data: [{ id: "a" }],
      meta: { total: 312, page: 2, limit: 25, total_pages: 13, count_mode: "exact" },
    });
  });

  it("reads a list with no total as uncounted, carrying the cursor", async () => {
    const res = await logiaWire.response(
      json({ data: [{ id: "a" }], meta: { per_page: 25, next_cursor: "n" } }),
      req,
    );
    const body = await res.json();
    expect(body.meta).toMatchObject({ count_mode: "none", next_cursor: "n", has_more: true });
  });

  it("reads a list answered whole, with no page around it, as one page holding every row", async () => {
    const res = await logiaWire.response(json({ data: [{ id: "a" }, { id: "b" }] }), req);
    expect(await res.json()).toMatchObject({
      success: true,
      data: [{ id: "a" }, { id: "b" }],
      meta: { total: 2, page: 1, limit: 2, total_pages: 1, count_mode: "exact" },
    });
    // An empty one too: the list then says it holds nothing, rather than failing to read.
    const empty = await logiaWire.response(json({ data: [] }), req);
    expect((await empty.json()).meta).toMatchObject({ total: 0, total_pages: 1 });
  });

  it("wraps one record", async () => {
    const res = await logiaWire.response(json({ data: { id: "a", name: "x" } }), req);
    expect(await res.json()).toEqual({ success: true, data: { id: "a", name: "x" } });
  });

  it("leaves an envelope that already says success, an empty body and non-JSON alone", async () => {
    expect(await (await logiaWire.response(json({ success: true, data: 1 }), req)).json()).toEqual({
      success: true,
      data: 1,
    });
    const empty = await logiaWire.response(new Response(null, { status: 204 }), req);
    expect(empty.status).toBe(204);
    expect(await (await logiaWire.response(new Response("plain"), req)).text()).toBe("plain");
  });
});

describe("logia session", () => {
  it("has no refresh: the token is kept and a 401 ends the session", () => {
    expect(logiaSession.refresh).toBe("none");
  });

  it("signs in with a device name and reads the token", async () => {
    let sent: { url: string; json: Record<string, unknown> } | undefined;
    const http = {
      post: (url: string, opts: { json: Record<string, unknown> }) => {
        sent = { url, json: opts.json };
        return { json: async () => ({ data: { token: "1|abc", user: { id: "u" } } }) };
      },
    };
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    expect(await logiaSession.login(http as any, "a@b.c", "pw", true)).toBe("1|abc");
    expect(sent?.url).toBe("api/v1/auth/login");
    expect(sent?.json).toMatchObject({ email: "a@b.c", password: "pw" });
    expect(String(sent?.json.device_name)).toMatch(/web$/);
  });

  it("hands on the date two-factor becomes required when the sign-in names it", async () => {
    const answer = (data: Record<string, unknown>) =>
      ({ post: () => ({ json: async () => ({ data }) }) }) as never;

    expect(
      await logiaSession.login(
        answer({ token: "1|abc", two_factor_due_at: "2027-02-01T00:00:00+00:00" }),
        "a@b.c",
        "pw",
        true,
      ),
    ).toEqual({ kind: "signed-in", token: "1|abc", twoFactorDueAt: "2027-02-01T00:00:00+00:00" });
    // A service without the key, or with an empty one, answers the token alone.
    expect(
      await logiaSession.login(
        answer({ token: "1|abc", two_factor_due_at: null }),
        "a@b.c",
        "pw",
        true,
      ),
    ).toBe("1|abc");
  });

  it("signs in with a phone number when what was typed is not an email", async () => {
    let sent: { url: string; json: Record<string, unknown> } | undefined;
    const http = {
      post: (url: string, opts: { json: Record<string, unknown> }) => {
        sent = { url, json: opts.json };
        return { json: async () => ({ data: { token: "1|abc", user: { id: "u" } } }) };
      },
    };
    expect(logiaSession.phoneSignIn).toBe(true);
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    expect(await logiaSession.login(http as any, " 0812 3456 7890 ", "pw", false)).toBe("1|abc");
    expect(sent?.json).toMatchObject({ phone: "0812 3456 7890", password: "pw" });
    expect(sent?.json).not.toHaveProperty("email");
  });

  /** A ky stand-in that records each call and answers from `answers`, keyed by "<METHOD> <url>". */
  function recorder(answers: Record<string, unknown>) {
    const calls: { method: string; url: string; json?: Record<string, unknown> }[] = [];
    const call =
      (method: string) =>
      (url: string, opts: { json?: Record<string, unknown> } = {}) => {
        calls.push({ method, url, json: opts.json });
        const body = answers[`${method} ${url}`];
        return Object.assign(Promise.resolve(new Response(null, { status: 204 })), {
          json: async () => body,
        });
      };
    return { calls, http: { get: call("GET"), post: call("POST"), delete: call("DELETE") } };
  }

  it("answers a challenge instead of a token for an account with two-factor on", async () => {
    const { http } = recorder({
      "POST api/v1/auth/login": {
        data: { two_factor: { challenge: "ch-1", expires_at: "2026-12-01T10:05:00+00:00" } },
      },
    });
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    expect(await logiaSession.login(http as any, "a@b.c", "pw", false)).toEqual({
      kind: "two-factor",
      challenge: "ch-1",
      expiresAt: "2026-12-01T10:05:00+00:00",
    });
  });

  it("completes the challenge with a code from the app, or with a recovery code", async () => {
    const { http, calls } = recorder({
      "POST api/v1/auth/two-factor/challenge": { data: { token: "2|xyz", user: { id: "u" } } },
    });
    const challenge = { kind: "two-factor" as const, challenge: "ch-1" };
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    const ky = http as any;
    expect(await logiaSession.completeSignIn?.(ky, challenge, { code: "123 456" }, false)).toBe(
      "2|xyz",
    );
    expect(calls[0].url).toBe("api/v1/auth/two-factor/challenge");
    expect(calls[0].json).toMatchObject({ challenge: "ch-1", code: "123456" });
    expect(calls[0].json).not.toHaveProperty("recovery_code");
    expect(String(calls[0].json?.device_name)).toMatch(/web$/);

    await logiaSession.completeSignIn?.(ky, challenge, { recoveryCode: " abcde-fghij " }, false);
    expect(calls[1].json).toMatchObject({ challenge: "ch-1", recovery_code: "abcde-fghij" });
    expect(calls[1].json).not.toHaveProperty("code");
  });

  it("reads the two-factor state and drives Identity's two-factor endpoints", async () => {
    const { http, calls } = recorder({
      "GET api/v1/auth/two-factor": {
        data: { enabled: true, confirmed_at: "2026-12-01T09:00:00+00:00", recovery_codes_left: 7 },
      },
      "POST api/v1/auth/two-factor": {
        data: { secret: "JBSWY3DP", otpauth_url: "otpauth://totp/x", qr_svg: "<svg/>" },
      },
      "POST api/v1/auth/two-factor/confirm": { data: { recovery_codes: ["a-1", "b-2"] } },
      "POST api/v1/auth/two-factor/recovery-codes": { data: { recovery_codes: ["c-3"] } },
    });
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    const ky = http as any;
    const tf = logiaSession.twoFactor;
    expect(await tf?.status(ky)).toEqual({
      enabled: true,
      confirmedAt: "2026-12-01T09:00:00+00:00",
      recoveryCodesLeft: 7,
    });
    expect(await tf?.enable(ky, "pw")).toEqual({
      secret: "JBSWY3DP",
      otpauthUrl: "otpauth://totp/x",
      qrSvg: "<svg/>",
    });
    expect(calls[1].json).toEqual({ current_password: "pw" });
    expect(await tf?.confirm(ky, "654321")).toEqual(["a-1", "b-2"]);
    expect(calls[2].json).toEqual({ code: "654321" });
    await tf?.disable(ky, { password: "pw", recoveryCode: "a-1" });
    expect(calls[3]).toMatchObject({
      method: "DELETE",
      url: "api/v1/auth/two-factor",
      json: { current_password: "pw", recovery_code: "a-1" },
    });
    expect(await tf?.regenerateRecoveryCodes(ky, { password: "pw", code: "111222" })).toEqual([
      "c-3",
    ]);
    expect(calls[4].json).toEqual({ current_password: "pw", code: "111222" });
  });

  it("asks for a reset link with the address alone and holds Resend shut for the service's two-minute window", async () => {
    let sent: { url: string; json: Record<string, unknown> } | undefined;
    const http = {
      post: async (url: string, opts: { json: Record<string, unknown> }) => {
        sent = { url, json: opts.json };
        return new Response(JSON.stringify({ data: { message: "requested" } }), { status: 202 });
      },
    };
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    await logiaSession.forgotPassword?.(http as any, "a@b.c");
    expect(sent).toEqual({ url: "api/v1/auth/password/forgot", json: { email: "a@b.c" } });
    expect(logiaSession.forgotPasswordResendSeconds).toBe(120);
  });

  it("lets the service's refusal of a request (a throttled or malformed address) reach the page", async () => {
    const http = {
      post: async () => {
        throw new Error("Too many attempts; try again later.");
      },
    };
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    await expect(logiaSession.forgotPassword?.(http as any, "a@b.c")).rejects.toThrow(/Too many/);
  });

  it("sets a new password from a reset link's token and sends the confirmation under the service's own name", async () => {
    let sent: { url: string; json: Record<string, unknown> } | undefined;
    const http = {
      post: async (url: string, opts: { json: Record<string, unknown> }) => {
        sent = { url, json: opts.json };
        return new Response(null, { status: 204 });
      },
    };
    await logiaSession.resetPassword?.(
      // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
      http as any,
      {
        token: "t0k",
        email: "a@b.c",
        password: "new-secret-1",
        passwordConfirmation: "new-secret-1",
      },
    );
    expect(sent).toEqual({
      url: "api/v1/auth/password/reset",
      json: {
        email: "a@b.c",
        token: "t0k",
        password: "new-secret-1",
        password_confirmation: "new-secret-1",
      },
    });
  });

  it("lets the service's refusal of a bad or expired link reach the page", async () => {
    const http = {
      post: async () => {
        throw new Error("This reset link is wrong or has expired; ask for a new one.");
      },
    };
    await expect(
      // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
      logiaSession.resetPassword?.(http as any, {
        token: "old",
        email: "a@b.c",
        password: "new-secret-1",
        passwordConfirmation: "new-secret-1",
      }),
    ).rejects.toThrow(/expired/);
  });

  it("asks for a hand-over code for one store, and trades a code for a token with a device name", async () => {
    const sent: { url: string; json: Record<string, unknown> }[] = [];
    const http = {
      post: (url: string, opts: { json: Record<string, unknown> }) => {
        sent.push({ url, json: opts.json });
        return {
          json: async () =>
            url.endsWith("/redeem") ? { data: { token: "2|xyz" } } : { data: { code: "c0de" } },
        };
      },
    };
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    expect(await logiaSession.handover?.create(http as any, "tenant-b")).toBe("c0de");
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    expect(await logiaSession.handover?.redeem(http as any, "c0de")).toBe("2|xyz");
    expect(sent[0]).toEqual({ url: "api/v1/auth/handover", json: { tenant_id: "tenant-b" } });
    expect(sent[1].url).toBe("api/v1/auth/handover/redeem");
    expect(sent[1].json).toMatchObject({ code: "c0de" });
    expect(String(sent[1].json.device_name)).toMatch(/web$/);
  });

  it("gives a member one synthetic role and NO permission list, from a service that sends none", async () => {
    const http = {
      get: () => ({ json: async () => ({ data: { id: "u1", name: null, email: "a@b.c" } }) }),
    };
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    const profile = await logiaSession.profile(http as any);
    expect(profile).toEqual({ id: "u1", name: "a@b.c", email: "a@b.c", roles: ["member"] });
    // Absent, not empty: an empty list would read as "holds nothing".
    expect("permissions" in profile).toBe(false);
    expect("contexts" in profile).toBe(false);
    expect("isOwner" in profile).toBe(false);
  });

  describe("the grants a store session carries", () => {
    const read = (data: object) =>
      // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
      logiaSession.profile({ get: () => ({ json: async () => ({ data }) }) } as any);
    const me = { id: "u1", name: "Ann", email: "a@b.c" };

    it("passes roles through as given, with no synthetic member, and maps the permissions", async () => {
      const profile = await read({
        ...me,
        roles: ["manager"],
        permissions: ["commerce.orders.viewAny", "commerce.orders.ship"],
        contexts: ["commerce", "content"],
        is_owner: false,
      });
      expect(profile.roles).toEqual(["manager"]);
      expect(profile.permissions).toEqual(
        expect.arrayContaining(["commerce.orders.viewAny", "commerce.orders.ship", "order:read"]),
      );
      expect(profile.contexts).toEqual(["commerce", "content"]);
      expect(profile.isOwner).toBe(false);
    });

    it("passes on what the service says about the store, and nothing when it says nothing", async () => {
      const facts = { purchasing: { offered: true, kept: false } };
      expect((await read({ ...me, roles: ["owner"], facts })).facts).toEqual(facts);
      expect("facts" in (await read({ ...me, roles: ["owner"] }))).toBe(false);
    });

    it("gives a buyer an empty role list and an empty (present) permission list", async () => {
      const profile = await read({
        ...me,
        roles: [],
        permissions: [],
        contexts: [],
        is_owner: false,
      });
      expect(profile.roles).toEqual([]);
      expect(profile.permissions).toEqual([]);
    });

    it("says the account is not on the team when a store sent it no role", async () => {
      const gone = await read({ ...me, roles: [], permissions: [], contexts: ["commerce"] });
      expect(gone.member).toBe(false);
      // A member, an owner and a host with no store are never marked.
      expect("member" in (await read({ ...me, roles: ["staff"], permissions: [] }))).toBe(false);
      expect("member" in (await read({ ...me, roles: [], permissions: [], is_owner: true }))).toBe(
        false,
      );
      expect("member" in (await read({ ...me }))).toBe(false);
    });

    it("keeps the owner flag when it is true, and ignores one that is not a boolean", async () => {
      expect(
        (await read({ ...me, roles: ["owner"], permissions: [], is_owner: true })).isOwner,
      ).toBe(true);
      expect("isOwner" in (await read({ ...me, is_owner: "yes" }))).toBe(false);
    });

    it("reads a profile that lists permissions but sends no roles as role-less, not a member", async () => {
      expect((await read({ ...me, permissions: ["commerce.orders.view"] })).roles).toEqual([]);
    });

    it("keeps the old behaviour when only roles are sent: given roles, no list", async () => {
      const profile = await read({ ...me, roles: ["manager"] });
      expect(profile.roles).toEqual(["manager"]);
      expect("permissions" in profile).toBe(false);
    });
  });

  it("reads the language saved on the account, null when none, and nothing when the service has no such field", async () => {
    const reply = (data: object) => ({ get: () => ({ json: async () => ({ data }) }) });
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    const read = (data: object) => logiaSession.profile(reply(data) as any);
    expect((await read({ id: "u", email: "a@b.c", locale: "id" })).locale).toBe("id");
    expect((await read({ id: "u", email: "a@b.c", locale: null })).locale).toBeNull();
    expect("locale" in (await read({ id: "u", email: "a@b.c" }))).toBe(false);
  });

  it("saves the language on the account with a partial profile update", async () => {
    let sent: { url: string; json: Record<string, unknown> } | undefined;
    const http = {
      patch: async (url: string, opts: { json: Record<string, unknown> }) => {
        sent = { url, json: opts.json };
        return {};
      },
    };
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    await logiaSession.saveLocale?.(http as any, "id");
    expect(sent).toEqual({ url: "api/v1/auth/me", json: { locale: "id" } });
  });

  it("reads a profile that is not wrapped in data", async () => {
    const http = { get: () => ({ json: async () => ({ id: "u2", name: "Ann", email: "a@b.c" }) }) };
    // biome-ignore lint/suspicious/noExplicitAny: a stand-in for the ky instance
    expect((await logiaSession.profile(http as any)).name).toBe("Ann");
  });
});

describe("mapLogiaPermissions", () => {
  // The route map the schema export writes: only the collections whose admin path is not their own.
  const routes = {
    "commerce/stock-levels": "stock/levels",
    "commerce/stock-movements": "stock/movements",
    "commerce/quote-requests": "quotes",
    "commerce/pre-order-batches": "pre-orders",
  };
  const map = (...raw: string[]) => new Set(mapLogiaPermissions(raw, routes));

  it.each([
    ["viewAny", "read"],
    ["view", "read"],
    ["create", "create"],
    ["update", "update"],
    ["delete", "delete"],
    ["restore", "restore"],
    ["forceDelete", "purge"],
  ])("maps the ability %s to the generated action %s", (ability, action) => {
    const out = map(`commerce.products.${ability}`);
    expect(out).toEqual(new Set([`commerce.products.${ability}`, `product:${action}`]));
  });

  it("keeps every raw string, and maps nothing for an ability the generated spelling has no word for", () => {
    expect(map("commerce.orders.ship", "commerce.stock.adjust")).toEqual(
      new Set(["commerce.orders.ship", "commerce.stock.adjust"]),
    );
  });

  it("singularizes the collection into the entity, in snake_case", () => {
    expect(map("commerce.categories.viewAny")).toContain("category:read");
    expect(map("commerce.customer-groups.viewAny")).toContain("customer_group:read");
    expect(map("commerce.addresses.viewAny")).toContain("address:read");
    expect(map("commerce.promotions.viewAny")).toContain("promotion:read");
  });

  it("follows the route map from an admin path back to the generated collection", () => {
    // `quotes` is the Logia path; the generated entity is a quote request.
    expect(map("commerce.quotes.viewAny")).toContain("quote_request:read");
    expect(map("commerce.pre-orders.update")).toContain("pre_order_batch:update");
  });

  it("maps a resource that names a parent path to every nested collection under it", () => {
    const out = map("commerce.stock.view");
    expect(out).toContain("stock_level:read");
    expect(out).toContain("stock_movement:read");
    // A nested resource named in full reaches only its own collection.
    const levels = map("commerce.stock.levels.update");
    expect(levels).toContain("stock_level:update");
    expect(levels).not.toContain("stock_movement:update");
  });

  it("reads a collection the map does not know as its own, hyphenated, so it still maps", () => {
    expect(map("engagement.conversations.viewAny")).toContain("conversation:read");
    expect(map("engagement.conversations.viewAny")).not.toContain("stock_level:read");
  });

  it("does not take a route of another context for the permission's context", () => {
    // `quotes` is commerce's path; a `content.quotes` resource is its own collection.
    expect(map("content.quotes.viewAny")).toContain("quote:read");
    expect(map("content.quotes.viewAny")).not.toContain("quote_request:read");
  });

  it("leaves a string that is not `<context>.<resource>.<ability>` as it is", () => {
    expect(map("*", "commerce.viewAny")).toEqual(new Set(["*", "commerce.viewAny"]));
  });

  it("uses the registered route map by default", () => {
    registerRoutes({ "fixtureshop/gadget-parts": "parts" });
    expect(mapLogiaPermissions(["fixtureshop.parts.viewAny"])).toContain("gadget_part:read");
  });
});

describe("logia query with two conditions on one field", () => {
  it("names the equality, so the other condition does not replace it", () => {
    expect(q("status[eq]=paid&status[notin]=expired&carrier[eq]=post")).toEqual({
      "filter[status][eq]": "paid",
      "filter[status][nin]": "expired",
      "filter[carrier]": "post",
    });
  });
});
