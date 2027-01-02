import { HTTPError } from "ky";
import { APP_NAME } from "@/lib/config";
import {
  type SessionAdapter,
  type SessionProfile,
  type SignInAnswer,
  type SignInChallenge,
  type SignInPhoneAdapter,
  type TwoFactorAdapter,
  UnsupportedOperation,
  type WireAdapter,
  type WireRequest,
} from "./types";

/**
 * The Logia backend (Laravel, Sanctum bearer tokens, spatie query-builder).
 *
 * The generated clients are Backbone-shaped, so this adapter translates at the transport.
 * Everything below was checked against a running store (2026-11-15) unless it says
 * "unverified"; what the real API did is recorded in `docs/reference/transport-adapters.md`.
 *
 * Contract with the schema export (`logia:schema:export`): every entity's module is its Logia
 * context, so a generated URL is `/api/v1/<context>/<resource>[/…]` and becomes
 * `/api/v1/admin/<context>/<resource>[/…]`. Bodies and responses are already snake_case, so
 * there is no casing bridge.
 */

/**
 * Operators the Logia API takes wrongly: refused rather than sent, because a silently wrong answer reads as a
 * correct one. Empty since Logia 1.110, which reads every bracketed operator on its lists (`neq`, `in`, `nin`,
 * `null`, `notnull`) as the API conventions say; keep the map for the next defect, and delete an entry when the
 * service fixes it.
 */
export const KNOWN_DEFECTS = new Map<string, string>();

const MAX_PAGE_SIZE = 100; // Logia caps page[size]; asking for more is refused or clamped.

// Query keys the Backbone list wire uses that are not column filters.
const RESERVED = new Set([
  "page",
  "limit",
  "search",
  "searchfields",
  "sort",
  "sort_by",
  "sort_order",
  "include",
  "fields",
  "after",
  "before",
  "estimate",
]);

/** `[like]` and `[ilike]` on Logia add the wildcards themselves: `%a%` matches nothing, `a`
 *  matches "contains a". A Backbone caller writes the wildcards, so strip one from each end. */
const bare = (v: string): string => v.replace(/^%/, "").replace(/%$/, "");

interface Translated {
  op: string | null; // null: plain equality, `filter[field]=value`
  value: (v: string) => string;
}
const same = (v: string) => v;

function translateOp(op: string): Translated {
  const defect = KNOWN_DEFECTS.get(op);
  if (defect) throw new UnsupportedOperation(`Filter operator [${op}] is not sent: ${defect}.`);
  switch (op) {
    case "eq":
    case "where":
      return { op: null, value: same };
    case "gt":
    case "lt":
      return { op, value: same };
    case "gte":
    case "gteq":
      return { op: "gte", value: same };
    case "lte":
    case "lteq":
      return { op: "lte", value: same };
    case "like":
    case "ilike":
      return { op, value: bare };
    case "contain":
      return { op: "like", value: bare };
    case "ne":
    case "noteq":
    case "neq":
      // Rows with no value in the column are left out, as in SQL; ask for them with `isnull`.
      return { op: "neq", value: same };
    case "in":
    case "between":
      return { op, value: same }; // `in` takes a comma list
    case "notin":
      return { op: "nin", value: same }; // like `neq`, rows with no value are left out
    case "isnull":
      return { op: "null", value: () => "1" }; // the service reads 1 or 0
    case "isnotnull":
      return { op: "notnull", value: () => "1" };
    default:
      throw new UnsupportedOperation(
        `Filter operator [${op}] has no equivalent on the Logia API (it offers eq, neq, gt, gte, lt, lte, like, ilike, in, nin, between, null and notnull).`,
      );
  }
}

/** Backbone list query → Logia (`page[number]`, `page[size]`, `filter[…]`, `sort`). */
export function translateQuery(from: URLSearchParams): URLSearchParams {
  const out = new URLSearchParams();
  const sorts: string[] = [];
  let sortBy: string | null = null;
  let sortOrder = "asc";
  // A plain `filter[field]` beside `filter[field][op]` is replaced by it on the server, so an equality that shares
  // its field with another condition names its operator too.
  const operated = new Set(
    [...from.keys()].flatMap((key) => {
      const [, field, op] = key.match(/^([^[\]]+)\[([a-z]+)\]$/) ?? [];
      return op && !["eq", "where", "orderby"].includes(op) ? [field] : [];
    }),
  );

  for (const [key, value] of from) {
    const bracket = key.match(/^([^[\]]+)\[([a-z]+)\]$/);
    if (bracket) {
      const [, field, op] = bracket;
      if (op === "orderby") {
        sorts.push(`${value.toLowerCase() === "desc" ? "-" : ""}${field}`);
        continue;
      }
      const t = translateOp(op);
      const named = t.op ?? (operated.has(field) ? "eq" : null);
      out.append(named ? `filter[${field}][${named}]` : `filter[${field}]`, t.value(value));
      continue;
    }
    switch (key) {
      case "page":
        out.set("page[number]", value);
        break;
      case "limit":
        out.set("page[size]", String(Math.min(Number(value) || MAX_PAGE_SIZE, MAX_PAGE_SIZE)));
        break;
      case "search":
        out.set("filter[search]", value);
        break;
      case "after":
        out.set("page[cursor]", value);
        break;
      case "before":
        throw new UnsupportedOperation(
          "Paging backwards by cursor is not offered by the Logia API.",
        );
      case "sort":
        sorts.push(value);
        break;
      case "sort_by":
        sortBy = value;
        break;
      case "sort_order":
        sortOrder = value;
        break;
      case "include":
        out.set("include", value); // unverified: relation names pass through as the engine names them
        break;
      case "fields": // a projection is a speed-up only; Logia projects with fields[<type>] (unverified)
      case "searchfields": // Logia decides which columns search covers
      case "estimate": // no count-estimate mode
        break;
      default:
        if (!RESERVED.has(key)) out.append(`filter[${key}]`, value); // plain `field=value` is equality
    }
  }
  if (sortBy) sorts.push(`${sortOrder.toLowerCase() === "desc" ? "-" : ""}${sortBy}`);
  if (sorts.length) out.set("sort", sorts.join(","));
  return out;
}

const RESERVED_TAIL = new Set(["trash", "count", "aggregate", "empty", "upsert", "bulk", "delete"]);

/** Backbone sub-path → Logia (`logiaResource` options: trash, bulk). Anything else is refused. */
export function mapTail(method: string, tail: string): { method: string; tail: string } {
  const m = method.toUpperCase();
  if (tail === "") return { method: m, tail };
  if (m === "GET" && tail === "/trash") return { method: m, tail };
  if (m === "POST" && tail === "/bulk") return { method: m, tail };
  if (m === "POST" && tail === "/delete/bulk") return { method: "DELETE", tail: "/bulk" };

  const one = tail.match(/^\/([^/]+)$/);
  if (one && !RESERVED_TAIL.has(one[1])) {
    if (m === "GET" || m === "PUT" || m === "PATCH" || m === "DELETE") return { method: m, tail };
    throw new UnsupportedOperation(`${m} on a single record is not offered by the Logia API.`);
  }
  const restore = tail.match(/^\/([^/]+)\/restore$/);
  if (restore && m === "POST") return { method: m, tail };
  const forced = tail.match(/^\/trash\/([^/]+)$/);
  if (forced && m === "DELETE") return { method: "DELETE", tail: `/${forced[1]}/force` };

  throw new UnsupportedOperation(
    `${m} ${tail} has no equivalent on the Logia API (it offers list, show, create, update, delete, trash, restore, force-delete and bulk).`,
  );
}

const PATH = /^\/api\/v1\/([^/]+)\/([^/?]+)(\/[^?]*)?$/;

/**
 * Where a generated collection really lives when its admin path is nested. A generated client builds one
 * resource segment, so the export names `stock/levels` as `stock-levels` and writes `routes.json`
 * (`{"commerce/stock-levels": "stock/levels"}`) beside the model files. Copy it to
 * `src/generated/logia-routes.json` and it is read here; an app may also call `registerRoutes`.
 * Without the file the map is empty and every collection is its own path.
 */
const routeFiles = import.meta.glob<Record<string, string>>("/src/generated/logia-routes.json", {
  eager: true,
  import: "default",
});
const ROUTES: Record<string, string> = Object.assign({}, ...Object.values(routeFiles));

/** Add `<context>/<collection>` → admin path entries (keys as the export writes them). */
export function registerRoutes(routes: Record<string, string>): void {
  Object.assign(ROUTES, routes);
}

/** The admin path of a generated collection: the map's entry, else the collection hyphenated. */
export function resolveCollection(
  context: string,
  collection: string,
  routes: Readonly<Record<string, string>> = ROUTES,
): string {
  const hyphenated = collection.replace(/_/g, "-");
  return routes[`${context}/${collection}`] ?? routes[`${context}/${hyphenated}`] ?? hyphenated;
}

/** Rewrite one generated URL and method into the Logia form. */
export function rewrite(url: string, method: string): { url: string; method: string } {
  const u = new URL(url, window.location.origin);
  const match = u.pathname.match(PATH);
  if (!match) return { url, method }; // not a generated resource URL: leave it alone
  const [, context, collection, tail = ""] = match;
  const mapped = mapTail(method, tail);
  u.pathname = `/api/v1/admin/${context}/${resolveCollection(context, collection)}${mapped.tail}`;
  u.search = translateQuery(u.searchParams).toString().replace(/%5B/gi, "[").replace(/%5D/gi, "]");
  return { url: u.toString(), method: mapped.method };
}

interface LogiaMeta {
  total?: number;
  current_page?: number;
  per_page?: number;
  last_page?: number;
  next_cursor?: string | null;
  prev_cursor?: string | null;
  has_more?: boolean;
}

export const logiaWire: WireAdapter = {
  name: "logia",
  credentials: "same-origin", // a bearer token, no cookies

  request({ url, init }: WireRequest): WireRequest {
    const { url: next, method } = rewrite(url, init.method ?? "GET");
    return { url: next, init: { ...init, method } };
  },

  // Logia answers `{ data, links, meta }` for a list and `{ data }` for one record; the
  // generated client reads `{ success, data, meta: { total, page, limit, total_pages } }`.
  async response(res) {
    const text = await res.text();
    const headers = new Headers(res.headers);
    headers.delete("content-length");
    const pass = () =>
      new Response(text || null, { status: res.status, statusText: res.statusText, headers });
    if (!text) return pass();
    let body: Record<string, unknown>;
    try {
      body = JSON.parse(text) as Record<string, unknown>;
    } catch {
      return pass();
    }
    if (!body || typeof body !== "object" || Array.isArray(body) || "success" in body)
      return pass();
    if (!("data" in body)) return pass();

    // A list the service answers whole, with no page around it (a short list of saved texts), is one page that
    // holds every row.
    const meta =
      (body.meta as LogiaMeta | undefined) ??
      (Array.isArray(body.data)
        ? ({ total: body.data.length, current_page: 1, last_page: 1 } as LogiaMeta)
        : undefined);
    const envelope =
      Array.isArray(body.data) && meta
        ? {
            success: true,
            data: body.data,
            meta: {
              total: meta.total ?? body.data.length,
              page: meta.current_page ?? 1,
              limit: meta.per_page ?? body.data.length,
              total_pages: meta.last_page ?? 1,
              next_cursor: meta.next_cursor ?? undefined,
              prev_cursor: meta.prev_cursor ?? undefined,
              has_more: meta.has_more ?? (meta.next_cursor != null ? true : undefined),
              count_mode: meta.total == null ? "none" : "exact",
            },
          }
        : { success: true, data: body.data };
    headers.set("content-type", "application/json");
    return new Response(JSON.stringify(envelope), {
      status: res.status,
      statusText: res.statusText,
      headers,
    });
  },
};

interface LogiaUser {
  id: string;
  name?: string | null;
  email: string;
  /** The language the person saved; null follows the store's. Absent from an older service. */
  locale?: string | null;
  /** The next four are sent together, when a store is resolved. All four are absent on a host with no store
   *  and from an older service. */
  roles?: string[];
  /** Logia's spelling: `<context>.<resource>.<ability>` (`commerce.orders.ship`). */
  permissions?: string[];
  contexts?: string[];
  /** Sent with a store when a context has something to tell this person about it. */
  facts?: Record<string, unknown>;
  is_owner?: boolean;
}

/** The generated permission action a Logia policy ability stands for; abilities not listed here have none. */
const ABILITY_ACTION: Readonly<Record<string, string>> = {
  viewAny: "read",
  view: "read",
  create: "create",
  update: "update",
  delete: "delete",
  restore: "restore",
  forceDelete: "purge",
};

/** One generated entity name (`stock_level`) from a generated collection (`stock-levels`): the last word in the
 *  singular, snake_case. Regular English plurals only (`ies`, `-ss/x/z/ch/sh` + `es`, `s`); an irregular one
 *  (`media`) comes out unchanged, so its generated spelling is not added (the raw Logia permission is always
 *  kept). */
function entityOfCollection(collection: string): string {
  const words = collection.replace(/-/g, "_").split("_");
  const last = words.pop() ?? "";
  const singular = /[^aeiou]ies$/.test(last)
    ? `${last.slice(0, -3)}y`
    : /(?:ss|x|z|ch|sh)es$/.test(last)
      ? last.slice(0, -2)
      : /[^s]s$/.test(last)
        ? last.slice(0, -1)
        : last;
  return [...words, singular].join("_");
}

/**
 * The generated collections a Logia permission's resource stands for. A resource that is an admin path in the
 * route map names the collection(s) the map sends there (`stock` covers `stock/levels` and `stock/movements`, so
 * `commerce.stock.view` is read of both); otherwise the resource is its own collection.
 */
function collectionsOf(
  context: string,
  resource: string,
  routes: Readonly<Record<string, string>>,
): string[] {
  const found: string[] = [];
  for (const [key, path] of Object.entries(routes)) {
    if (!key.startsWith(`${context}/`)) continue;
    if (path === resource || path.startsWith(`${resource}/`))
      found.push(key.slice(context.length + 1));
  }
  return found.length > 0 ? found : [resource.replace(/\//g, "-")];
}

/**
 * The permission set a Logia caller holds, in the spelling the generated contracts gate on (`entity:action`)
 * AND in Logia's own, so a screen of the product's own can ask `can("commerce.orders.ship")` too.
 *
 * A Logia permission is `<context>.<resource>.<ability>`; a resource may be nested (`stock.levels`). The
 * abilities `viewAny` and `view` stand for `<entity>:read`, `create`, `update`, `delete` and `restore` for the
 * same name, and `forceDelete` for `<entity>:purge`. The entity comes from the collection through the route map
 * (see `resolveCollection`); a permission whose collection the map cannot place, and any other ability
 * (`ship`, `adjust`), stays in its raw spelling only.
 */
export function mapLogiaPermissions(
  raw: readonly string[],
  routes: Readonly<Record<string, string>> = ROUTES,
): string[] {
  const out = new Set<string>(raw);
  for (const permission of raw) {
    const parts = permission.split(".");
    if (parts.length < 3) continue;
    const action = ABILITY_ACTION[parts[parts.length - 1]];
    if (!action) continue;
    const context = parts[0];
    const resource = parts.slice(1, -1).join("/");
    for (const collection of collectionsOf(context, resource, routes)) {
      out.add(`${entityOfCollection(collection)}:${action}`);
    }
  }
  return [...out];
}

interface LogiaSignIn {
  data: {
    token?: string;
    two_factor?: { challenge: string; expires_at?: string | null };
    /** Set while two-factor is not yet required of this account but will be: from when. */
    two_factor_due_at?: string | null;
  };
}

/** A sign-in's answer: the token, or the challenge an account with two-factor on is given instead. */
function signInResult(res: LogiaSignIn): string | SignInChallenge {
  const pending = res.data?.two_factor;
  if (pending && typeof pending.challenge === "string") {
    return {
      kind: "two-factor",
      challenge: pending.challenge,
      ...(pending.expires_at ? { expiresAt: pending.expires_at } : {}),
    };
  }
  if (typeof res.data?.token !== "string") throw new Error("The sign-in answered no token.");
  return res.data.token;
}

/** A code from the app as `code`, a recovery code as `recovery_code`. */
function answerBody(answer: SignInAnswer): { code: string } | { recovery_code: string } {
  return "recoveryCode" in answer
    ? { recovery_code: answer.recoveryCode.trim() }
    : { code: answer.code.replace(/\s+/g, "") };
}

/**
 * Identity's own two-factor endpoints (`auth/two-factor*`). Each change is limited per account, and every one but
 * the confirmation asks for the current password again; switching off also takes a code or a recovery code, and
 * renewing the recovery codes a code from the app.
 */
function logiaTwoFactor(): TwoFactorAdapter {
  return {
    async status(http) {
      const res = await http.get("api/v1/auth/two-factor").json<{
        data: { enabled: boolean; confirmed_at: string | null; recovery_codes_left: number };
      }>();
      return {
        enabled: res.data.enabled === true,
        confirmedAt: res.data.confirmed_at ?? null,
        recoveryCodesLeft: res.data.recovery_codes_left ?? 0,
      };
    },
    async enable(http, password) {
      const res = await http
        .post("api/v1/auth/two-factor", { json: { current_password: password } })
        .json<{ data: { secret: string; otpauth_url: string; qr_svg?: string } }>();
      return {
        secret: res.data.secret,
        otpauthUrl: res.data.otpauth_url,
        ...(res.data.qr_svg ? { qrSvg: res.data.qr_svg } : {}),
      };
    },
    async confirm(http, code) {
      const res = await http
        .post("api/v1/auth/two-factor/confirm", { json: { code: code.replace(/\s+/g, "") } })
        .json<{ data: { recovery_codes: string[] } }>();
      return res.data.recovery_codes;
    },
    async disable(http, input) {
      await http.delete("api/v1/auth/two-factor", {
        json: { current_password: input.password, ...answerBody(input) },
      });
    },
    async regenerateRecoveryCodes(http, input) {
      const res = await http
        .post("api/v1/auth/two-factor/recovery-codes", {
          json: { current_password: input.password, code: input.code.replace(/\s+/g, "") },
        })
        .json<{ data: { recovery_codes: string[] } }>();
      return res.data.recovery_codes;
    },
  };
}

/** Identity's `auth/me/phone`: the number the account signs in with, in every store. */
function logiaSignInPhone(): SignInPhoneAdapter {
  type Answer = { data: { phone: string | null; can_change: boolean } };
  const read = (res: Answer) => ({
    phone: res.data.phone,
    canChange: res.data.can_change === true,
  });
  return {
    async read(http) {
      try {
        return read(await http.get("api/v1/auth/me/phone").json<Answer>());
      } catch (err) {
        if (err instanceof HTTPError && err.response.status === 404) return null;
        throw err;
      }
    },
    async change(http, { phone, password, answer }) {
      return read(
        await http
          .put("api/v1/auth/me/phone", {
            json: { phone, current_password: password, ...(answer ? answerBody(answer) : {}) },
          })
          .json<Answer>(),
      );
    },
  };
}

/**
 * Logia keeps no refresh token: Sanctum issues one long-lived bearer token, so the token
 * itself is kept across reloads and a 401 ends the session.
 *
 * `/auth/me` carries `roles`, `permissions`, `contexts` and `is_owner` when a store is resolved. A service
 * that sends no `permissions` key (an older Logia, or a host with no store) is the old behaviour exactly: one
 * synthetic role and NO permission list, which the UI reads as "not restricted here"; the server stays the
 * authority and answers 403 where it must. A list that IS sent, even an empty one (a buyer), is the answer:
 * the roles come through as given and nothing gated is open beyond the list.
 */
export const logiaSession: SessionAdapter = {
  name: "logia",
  refresh: "none",

  // An account with two-factor on is answered 200 with `{ data: { two_factor: { challenge, expires_at } } }` and no
  // token; nothing counts as a sign-in until `two-factor/challenge` takes a code for it.
  // What was typed is an email address when it holds an `@`, else a phone number (an account that may sign in by
  // phone, and any other, is answered like a wrong password).
  phoneSignIn: true,
  signInPhone: logiaSignInPhone(),

  async login(http, email, password) {
    const who = email.trim();
    const identity = who.includes("@") ? { email: who } : { phone: who };
    const res = await http
      .post("api/v1/auth/login", {
        json: { ...identity, password, device_name: `${APP_NAME} web` },
      })
      .json<LogiaSignIn>();
    const result = signInResult(res);
    const dueAt = res.data?.two_factor_due_at;
    return typeof result === "string" && dueAt
      ? { kind: "signed-in", token: result, twoFactorDueAt: dueAt }
      : result;
  },

  // Answers `{ data: { user, token } }` like a sign-in. A wrong code is 422 `two_factor_invalid`, five wrong codes
  // in a row 429 `two_factor_locked` (fifteen minutes), and a step past its five minutes or ended by wrong codes
  // 422 `two_factor_challenge_expired`.
  async completeSignIn(http, challenge, answer) {
    const res = await http
      .post("api/v1/auth/two-factor/challenge", {
        json: {
          challenge: challenge.challenge,
          ...answerBody(answer),
          device_name: `${APP_NAME} web`,
        },
      })
      .json<LogiaSignIn>();
    const result = signInResult(res);
    if (typeof result !== "string") throw new Error("The service asked for a second code again.");
    return result;
  },

  twoFactor: logiaTwoFactor(),

  async profile(http): Promise<SessionProfile> {
    const res = await http.get("api/v1/auth/me").json<{ data?: LogiaUser } & Partial<LogiaUser>>();
    const user = (res.data ?? res) as LogiaUser;
    const listed = Array.isArray(user.permissions);
    return {
      id: user.id,
      name: user.name || user.email,
      email: user.email,
      roles: Array.isArray(user.roles) ? user.roles : listed ? [] : ["member"],
      ...(listed ? { permissions: mapLogiaPermissions(user.permissions as string[]) } : {}),
      ...(Array.isArray(user.contexts) ? { contexts: user.contexts } : {}),
      ...(user.facts ? { facts: user.facts } : {}),
      ...(typeof user.is_owner === "boolean" ? { isOwner: user.is_owner } : {}),
      // A store is resolved (the roles were sent) and the account holds none in it: it is not on the team.
      ...(Array.isArray(user.roles) && user.roles.length === 0 && user.is_owner !== true
        ? { member: false as const }
        : {}),
      ...("locale" in user ? { locale: user.locale ?? null } : {}),
    };
  },

  async saveLocale(http, locale) {
    await http.patch("api/v1/auth/me", { json: { locale } });
  },

  // Asks the service to email a reset link. It answers 202 for every address, with or without an account, and
  // sends at most one link per address in two minutes, so the page holds "Resend" shut for as long.
  forgotPasswordResendSeconds: 120,

  async forgotPassword(http, email) {
    await http.post("api/v1/auth/password/forgot", { json: { email } });
  },

  // Sets a new password from the token an emailed reset link carries. The service answers 204 on success, and
  // a wrong or expired token (or an email the token was not sent to) with its own message, which the page shows.
  async resetPassword(http, body) {
    await http.post("api/v1/auth/password/reset", {
      json: {
        email: body.email,
        token: body.token,
        password: body.password,
        password_confirmation: body.passwordConfirmation,
      },
    });
  },

  async logout(http) {
    await http.post("api/v1/auth/logout", { timeout: 5_000 });
  },

  // Identity's hand-over (Logia ADR-0028): a code for one store, valid once and briefly.
  handover: {
    async create(http, target) {
      const res = await http
        .post("api/v1/auth/handover", { json: { tenant_id: target } })
        .json<{ data: { code: string } }>();
      return res.data.code;
    },
    async redeem(http, code) {
      const res = await http
        .post("api/v1/auth/handover/redeem", { json: { code, device_name: `${APP_NAME} web` } })
        .json<{ data: { token: string } }>();
      return res.data.token;
    },
  },
};
