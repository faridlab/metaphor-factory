import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * Two tabs, one refresh cookie. A refresh token is spent by its first use, and sending it again ends every session
 * that came from the same sign-in, so two tabs must take turns.
 */

/** The browser's cookie and the service behind it, shared by every tab: rotation with no grace period. */
function service() {
  const spent = new Set<string>();
  const state = {
    cookie: "r0" as string | null,
    live: new Set(["r0"]),
    refreshes: [] as (string | null)[],
    /** How long an answer takes; requests sent in that time carry the same cookie. */
    delay: 5,
    /** The same for a sign-in, when it is another. */
    loginDelay: undefined as number | undefined,
    /** A refresh reads the session when it arrives and writes the next one this much later. */
    commitAfter: 0,
    /** What a sign-out answers. Anything but 200 leaves the session and the cookie as they are. */
    logout: 200,
    logouts: 0,
  };
  let next = 0;
  const answer = (status: number, body: unknown) =>
    new Response(JSON.stringify(body), {
      status,
      headers: { "content-type": "application/json" },
    });
  const endAll = () => {
    for (const token of state.live) spent.add(token);
    state.live.clear();
  };
  const fetch = async (request: Request) => {
    // The cookie goes out with the request, as it was when the request was sent.
    const sent = state.cookie;
    const takes = request.url.endsWith("/login") ? state.loginDelay : undefined;
    await new Promise((resolve) => setTimeout(resolve, takes ?? state.delay));
    if (request.url.endsWith("/logout")) {
      state.logouts += 1;
      if (state.logout !== 200) return answer(state.logout, {});
      endAll();
      state.cookie = null;
      return answer(200, {});
    }
    if (request.url.endsWith("/login")) {
      next += 1;
      state.cookie = `signed-in-${next}`;
      state.live.add(state.cookie);
      return answer(200, { access_token: `a${next}` });
    }
    state.refreshes.push(sent);
    const live = !!sent && state.live.has(sent);
    await new Promise((resolve) => setTimeout(resolve, state.commitAfter));
    if (!sent || !live) {
      if (sent && spent.has(sent)) endAll();
      return answer(401, { code: "session_expired" });
    }
    state.live.delete(sent);
    spent.add(sent);
    next += 1;
    state.cookie = `r${next}`;
    state.live.add(state.cookie);
    return answer(200, { access_token: `a${next}` });
  };
  return { state, fetch, endAll };
}

/** The Web Locks a browser gives every tab of one origin (jsdom has none): exclusive, with `signal` and `steal`. */
function webLocks() {
  type Waiter = () => void;
  let holder: { broken: (reason: unknown) => void } | null = null;
  const queue: Waiter[] = [];
  return {
    request(
      _name: string,
      options: { signal?: AbortSignal; steal?: boolean },
      callback: () => Promise<unknown>,
    ) {
      return new Promise((resolve, reject) => {
        const grant = () => {
          const mine = { broken: reject };
          holder = mine;
          callback()
            .then(resolve, reject)
            .finally(() => {
              if (holder !== mine) return;
              holder = null;
              queue.shift()?.();
            });
        };
        if (options.steal) {
          holder?.broken(new DOMException("stolen", "AbortError"));
          grant();
        } else if (!holder) grant();
        else {
          queue.push(grant);
          options.signal?.addEventListener("abort", () => {
            const at = queue.indexOf(grant);
            if (at < 0) return;
            queue.splice(at, 1);
            reject(new DOMException("aborted", "AbortError"));
          });
        }
      });
    },
    /** A tab that was frozen while it held the lock: it keeps it until another takes it away. */
    stick() {
      void this.request("", {}, () => new Promise(() => {})).catch(() => {});
    },
  };
}

/** One tab: its own copy of the client, so its own access token in memory. */
async function tab() {
  vi.resetModules();
  const client = await import("./client");
  const { tokenStore } = await import("@/auth/tokenStore");
  const { session } = await import("@/lib/api/adapters");
  const { signOut, finishSignOut } = await import("@/auth/signOut");
  return { ...client, tokenStore, session, signOut, finishSignOut };
}

function setLocks(locks: unknown) {
  Object.defineProperty(navigator, "locks", { value: locks, configurable: true });
}

beforeEach(() => {
  localStorage.clear();
});

afterEach(() => {
  setLocks(undefined);
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe.each([
  ["with Web Locks", true],
  ["without Web Locks", false],
])("the refresh across tabs, %s", (_name, hasLocks) => {
  async function twoTabs() {
    const server = service();
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    setLocks(hasLocks ? webLocks() : undefined);
    return { server, one: await tab(), two: await tab() };
  }

  it("never sends a spent token, and each tab gets its own access token", async () => {
    const { server, one, two } = await twoTabs();
    const results = await Promise.all([one.tryRefresh(), two.tryRefresh()]);
    expect(results).toEqual(["ok", "ok"]);
    expect(new Set(server.state.refreshes).size).toBe(2);
    expect(server.state.live.size).toBe(1);
    expect([one.tokenStore.getAccess(), two.tokenStore.getAccess()].sort()).toEqual(["a1", "a2"]);
  });

  it("does not send the token again from a waiting tab after it was refused", async () => {
    const { server, one, two } = await twoTabs();
    server.endAll();
    const results = await Promise.all([one.tryRefresh(), two.tryRefresh()]);
    expect(results).toEqual(["invalid", "invalid"]);
    expect(server.state.refreshes).toEqual(["r0"]);
  });

  it("asks again after a later sign-in, whatever was refused before", async () => {
    const { server, one, two } = await twoTabs();
    server.endAll();
    expect(await one.tryRefresh()).toBe("invalid");
    await new Promise((resolve) => setTimeout(resolve, 5));
    server.state.cookie = "s0";
    server.state.live.add("s0");
    expect(await two.tryRefresh()).toBe("ok");
  });

  it("signs out after a refresh that is under way, so no session is left behind", async () => {
    const { server, one, two } = await twoTabs();
    server.state.commitAfter = 30;
    const refreshed = one.tryRefresh();
    // The service has read the session and not yet written its successor.
    await new Promise((resolve) => setTimeout(resolve, 15));
    await two.session.logout(two.api);
    await refreshed;
    expect(server.state.cookie).toBeNull();
    expect(server.state.live.size).toBe(0);
  });
});

describe("a tab that holds the lock and no longer runs", () => {
  it("is waited for only so long with Web Locks", async () => {
    vi.useFakeTimers();
    const server = service();
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    const locks = webLocks();
    setLocks(locks);
    locks.stick();
    const [one, two] = [await tab(), await tab()];
    const results = Promise.all([one.tryRefresh(), two.tryRefresh()]);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(server.state.refreshes).toEqual([]);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(await results).toEqual(["ok", "ok"]);
    expect(new Set(server.state.refreshes).size).toBe(2);
  });

  it("is waited for only so long without them", async () => {
    vi.useFakeTimers();
    const server = service();
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    setLocks(undefined);
    localStorage.setItem(
      "backbone.refresh.lease",
      JSON.stringify({ owner: "gone", until: Date.now() + 12_000 }),
    );
    const one = await tab();
    const result = one.tryRefresh();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(server.state.refreshes).toEqual([]);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(await result).toBe("ok");
  });
});

describe("a sign-out", () => {
  function oneTab(locks: ReturnType<typeof webLocks> | undefined) {
    const server = service();
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    setLocks(locks);
    return { server, opened: tab() };
  }

  it("is sent after a short wait when the turn does not come", async () => {
    vi.useFakeTimers();
    const locks = webLocks();
    const { server, opened } = oneTab(locks);
    locks.stick();
    const one = await opened;
    const sent = one.session.logout(one.api);
    await vi.advanceTimersByTimeAsync(3_000);
    expect(server.state.cookie).toBeNull();
    await sent;
  });

  it("is sent after a short wait without Web Locks too", async () => {
    vi.useFakeTimers();
    const { server, opened } = oneTab(undefined);
    localStorage.setItem(
      "backbone.refresh.lease",
      JSON.stringify({ owner: "gone", until: Date.now() + 12_000 }),
    );
    const one = await opened;
    const sent = one.session.logout(one.api);
    await vi.advanceTimersByTimeAsync(3_000);
    expect(server.state.cookie).toBeNull();
    await sent;
  });

  it("is not undone by a refresh of this tab that answers after it", async () => {
    const { server, opened } = oneTab(webLocks());
    server.state.commitAfter = 30;
    const one = await opened;
    const refreshed = one.tryRefresh();
    await new Promise((resolve) => setTimeout(resolve, 15));
    one.tokenStore.clear();
    expect(await refreshed).toBe("invalid");
    expect(one.tokenStore.getAccess()).toBeNull();
  });
});

describe("a sign-out the service did not take", () => {
  async function failed() {
    const server = service();
    server.state.logout = 500;
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    setLocks(webLocks());
    const one = await tab();
    await one.signOut(one.api);
    expect(server.state.cookie).toBe("r0");
    return { server, one };
  }

  it("never signs the person back in: not after a reload, and not in another tab", async () => {
    const { server } = await failed();
    const reloaded = await tab();
    expect(await reloaded.tryRefresh()).toBe("invalid");
    expect(server.state.refreshes).toEqual([]);
  });

  it("is sent again when the app is opened, until the service takes it", async () => {
    const { server } = await failed();
    server.state.logout = 200;
    const reloaded = await tab();
    await reloaded.finishSignOut(reloaded.api);
    expect(server.state.cookie).toBeNull();
    expect(server.state.live.size).toBe(0);
    const sent = server.state.logouts;
    await reloaded.finishSignOut(reloaded.api);
    expect(server.state.logouts).toBe(sent);
  });

  it("is sent again after 5 s, 30 s and then every 5 minutes", async () => {
    vi.useFakeTimers();
    const server = service();
    server.state.logout = 503;
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    setLocks(webLocks());
    const one = await tab();
    void one.signOut(one.api);
    const triesAfter = async (ms: number) => {
      await vi.advanceTimersByTimeAsync(ms);
      return server.state.logouts;
    };
    expect(await triesAfter(1_000)).toBe(1);
    expect(await triesAfter(5_000)).toBe(2);
    expect(await triesAfter(31_000)).toBe(3);
    expect(await triesAfter(290_000)).toBe(3);
    server.state.logout = 200;
    expect(await triesAfter(20_000)).toBe(4);
    expect(await triesAfter(900_000)).toBe(4);
    expect(server.state.cookie).toBeNull();
  });

  it("is sent, and kept for this tab, where storage refuses to be written", async () => {
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    const { server, one } = await failed();
    expect(server.state.logouts).toBe(1);
    expect(await one.tryRefresh()).toBe("invalid");
    server.state.logout = 200;
    await one.finishSignOut(one.api);
    expect(server.state.cookie).toBeNull();
  });

  it("is over in this tab too when another tab's sign-in ended the waiting", async () => {
    const { server, one } = await failed();
    const two = await tab();
    await two.session.login(two.api, "a@b.id", "secret", false);
    server.state.logout = 200;
    await one.finishSignOut(one.api);
    expect(server.state.logouts).toBe(1);
    expect(server.state.cookie).toMatch(/^signed-in-/);
  });

  it("waits for its turn when it is sent again: nobody is watching it", async () => {
    vi.useFakeTimers();
    const server = service();
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    const locks = webLocks();
    setLocks(locks);
    locks.stick();
    localStorage.setItem("backbone.refresh.signOut", "true");
    const one = await tab();
    const sent = one.finishSignOut(one.api);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(server.state.logouts).toBe(0);
    await vi.advanceTimersByTimeAsync(10_000);
    await sent;
    expect(server.state.logouts).toBe(1);
  });

  it("is tried rarely once the service has refused it several times, and the note stays", async () => {
    vi.useFakeTimers();
    const server = service();
    server.state.logout = 403;
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    setLocks(webLocks());
    const one = await tab();
    void one.signOut(one.api);
    await vi.advanceTimersByTimeAsync(40_000);
    expect(server.state.logouts).toBe(3);
    await vi.advanceTimersByTimeAsync(3_000_000);
    expect(server.state.logouts).toBe(3);
    await vi.advanceTimersByTimeAsync(700_000);
    expect(server.state.logouts).toBe(4);
    expect(await one.tryRefresh()).toBe("invalid");
  });

  it("does not end the sign-in made after it, even one that was waiting its turn", async () => {
    const { server, one } = await failed();
    server.state.logout = 200;
    const signedIn = one.session.login(one.api, "a@b.id", "secret", false);
    await Promise.all([signedIn, one.finishSignOut(one.api)]);
    expect(server.state.cookie).toMatch(/^signed-in-/);
    expect(await one.tryRefresh()).toBe("ok");
  });
});

describe("a sign-in", () => {
  it.each([
    ["with Web Locks", true],
    ["without Web Locks", false],
  ])(
    "waits for a slow sign-out, whose answer takes the cookie away, %s",
    async (_name, hasLocks) => {
      vi.useFakeTimers();
      const server = service();
      server.state.delay = 4_800;
      vi.stubGlobal("fetch", vi.fn(server.fetch));
      setLocks(hasLocks ? webLocks() : undefined);
      const [one, two] = [await tab(), await tab()];
      const signedOut = one.signOut(one.api);
      await vi.advanceTimersByTimeAsync(100);
      server.state.loginDelay = 5;
      const signedIn = two.session.login(two.api, "a@b.id", "secret", false);
      await vi.advanceTimersByTimeAsync(12_000);
      await Promise.all([signedOut, signedIn]);
      expect(server.state.cookie).toMatch(/^signed-in-/);
    },
  );

  it.each([
    ["with Web Locks", true],
    ["without Web Locks", false],
  ])("is not overwritten by a refresh under way, %s", async (_name, hasLocks) => {
    const server = service();
    server.state.commitAfter = 100;
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    setLocks(hasLocks ? webLocks() : undefined);
    const [one, two] = [await tab(), await tab()];
    const refreshed = one.tryRefresh();
    await new Promise((resolve) => setTimeout(resolve, 60));
    await two.session.login(two.api, "a@b.id", "secret", false);
    await refreshed;
    expect(server.state.cookie).toMatch(/^signed-in-/);
  });
});

describe("what a clock moved back leaves behind", () => {
  const later = () => Date.now() + 3_600_000;

  it("does not refuse a refresh for a refusal dated in the future", async () => {
    const server = service();
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    setLocks(webLocks());
    localStorage.setItem("backbone.refresh.refused", JSON.stringify({ at: later() }));
    const one = await tab();
    expect(await one.tryRefresh()).toBe("ok");
    expect(localStorage.getItem("backbone.refresh.refused")).toBeNull();
  });

  it.each([
    ["a holder dated in the future", true, "backbone.refresh.held"],
    ["a lease that runs further ahead than a lease can", false, "backbone.refresh.lease"],
  ])("does not wait for good on %s", async (_name, hasLocks, key) => {
    vi.useFakeTimers();
    const server = service();
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    const locks = webLocks();
    setLocks(hasLocks ? locks : undefined);
    if (hasLocks) locks.stick();
    localStorage.setItem(
      key,
      JSON.stringify(hasLocks ? later() : { owner: "gone", until: later() }),
    );
    const one = await tab();
    const result = one.tryRefresh();
    await vi.advanceTimersByTimeAsync(16_000);
    expect(server.state.refreshes).toHaveLength(1);
    expect(await result).toBe("ok");
  });
});

describe("a tab that took the lock and lost it in turn", () => {
  it("keeps the answer of its own refresh", async () => {
    vi.useFakeTimers();
    const server = service();
    server.state.delay = 5_000;
    vi.stubGlobal("fetch", vi.fn(server.fetch));
    const locks = webLocks();
    setLocks(locks);
    locks.stick();
    const one = await tab();
    const result = one.tryRefresh();
    await vi.advanceTimersByTimeAsync(16_000);
    void locks.request("", { steal: true }, () => new Promise(() => {})).catch(() => {});
    await vi.advanceTimersByTimeAsync(6_000);
    expect(await result).toBe("ok");
  });
});

describe("a call that failed in its turn", () => {
  it.each([
    ["a sign-in", 2_500],
    ["a refresh", undefined],
  ])("is not sent again however long it took: %s", async (_name, wait) => {
    vi.useFakeTimers();
    setLocks(webLocks());
    vi.resetModules();
    const { withRefreshLock } = await import("./refreshLock");
    const call = vi.fn(
      () => new Promise((_, reject) => setTimeout(() => reject(new Error("refused")), 20_000)),
    );
    const failed = expect(withRefreshLock(call, wait)).rejects.toThrow("refused");
    await vi.advanceTimersByTimeAsync(45_000);
    await failed;
    expect(call).toHaveBeenCalledTimes(1);
  });
});
