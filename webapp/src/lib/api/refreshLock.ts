/**
 * One refresh at a time across every tab of this origin.
 *
 * The refresh token is one cookie that every tab sends, and its first use spends it. Two requests carrying the same
 * one make the second a replay, which a service answers by ending every session of that sign-in. So a tab sends its
 * refresh only in its turn: the answer's new cookie is in place before the next tab sends, and each tab gets an
 * access token of its own by spending a cookie nobody has spent. A sign-out takes a turn too, so that a refresh
 * under way cannot write a new session behind it.
 *
 * The turn is a Web Lock. Where there is none (an older browser, or a page that is not a secure context) it is a
 * lease in localStorage, which is a best effort: the browser gives no way to take one atomically.
 *
 * A sign-out the service has not taken leaves its cookie in the browser, and the page cannot delete it. It is noted
 * here for every tab, so that no refresh signs the person back in with it.
 *
 * Nothing here holds a token.
 */

const NAME = "backbone.refresh";
const HELD_KEY = `${NAME}.held`;
const LEASE_KEY = `${NAME}.lease`;
const REFUSED_KEY = `${NAME}.refused`;
const SIGN_OUT_KEY = `${NAME}.signOut`;

/** How long one holder is waited for. Longer than a request may take (ky's 10 s), so a live holder is not overtaken. */
const WAIT_MS = 15_000;
/** How long a lease stands without its owner: a tab that was closed or frozen lets go of it by this. */
const LEASE_MS = 12_000;
/** The pause before a tab reads its lease back, for another that wrote at the same moment. */
const SETTLE_MS = 40;
const POLL_MS = 50;

function read<T>(key: string): T | undefined {
  try {
    const raw = localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : undefined;
  } catch {
    return undefined;
  }
}

function write(key: string, value: unknown): void {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    /* no storage: the turns are then as good as they can be */
  }
}

function forget(key: string): void {
  try {
    localStorage.removeItem(key);
  } catch {
    /* no storage: nothing was kept there */
  }
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** Whether a time written earlier is within `span` of now. One from the future (the clock moved back) is not. */
const within = (at: number, span: number) => at <= Date.now() && Date.now() - at < span;

async function withWebLock<T>(
  locks: LockManager,
  call: () => Promise<T>,
  sendAfter: number | undefined,
): Promise<T> {
  let running: Promise<T> | undefined;
  const run = () => {
    write(HELD_KEY, Date.now());
    running = call();
    return running;
  };
  const request = async (options: LockOptions): Promise<T> => {
    try {
      return await locks.request(NAME, options, run);
    } catch (err) {
      // The lock was taken from us while the call ran: its answer is still ours.
      if (running) return running;
      throw err;
    }
  };
  for (;;) {
    const wait = new AbortController();
    const timer = setTimeout(() => wait.abort(), sendAfter ?? WAIT_MS);
    try {
      return await request({ signal: wait.signal });
    } catch (err) {
      // The call had its turn and failed: that is its answer, and it is never sent twice.
      if (running || !wait.signal.aborted) throw err;
      // A call that may not be held up goes without the turn.
      if (sendAfter !== undefined) return call();
      // Waited the whole limit. Keep waiting when the lock has changed hands meanwhile; otherwise its holder no
      // longer runs (a frozen tab), and it is taken. Saying so first keeps a second waiter from taking it again.
      if (within(read<number>(HELD_KEY) ?? 0, WAIT_MS)) continue;
      write(HELD_KEY, Date.now());
      return request({ steal: true });
    } finally {
      clearTimeout(timer);
    }
  }
}

async function withLease<T>(call: () => Promise<T>, sendAfter: number | undefined): Promise<T> {
  const owner = Math.random().toString(36).slice(2);
  const held = () => read<{ owner: string; until: number }>(LEASE_KEY);
  // A lease never runs further ahead than LEASE_MS: one that does was written before the clock moved back.
  const stands = (until: number) => until > Date.now() && until <= Date.now() + LEASE_MS;
  const giveUpAt = performance.now() + (sendAfter ?? WAIT_MS);
  // Past the limit the call goes ahead: a lease that is still renewed by others must not stop this tab for good.
  while (performance.now() < giveUpAt) {
    const lease = held();
    if (!lease || !stands(lease.until)) {
      write(LEASE_KEY, { owner, until: Date.now() + LEASE_MS });
      await sleep(SETTLE_MS);
      const now = held();
      // No lease reads back where storage is unavailable: there is nothing to wait for then.
      if (!now || now.owner === owner) break;
    }
    await sleep(POLL_MS);
  }
  try {
    return await call();
  } finally {
    if (held()?.owner === owner) forget(LEASE_KEY);
  }
}

/** How long a sign-out may take. Its answer takes the cookie away, whenever it comes. */
export const SIGN_OUT_LIMIT_MS = 5_000;

/** A sign-in outlasts a sign-out under way, whose late answer would take the new cookie away. */
export const SIGN_IN_WAIT_MS = SIGN_OUT_LIMIT_MS + 1_000;

/** The wait of a sign-out that a person is watching before it goes without the turn. */
export const SHORT_WAIT_MS = 2_500;

/** Run `call` in this tab's turn. With `sendAfter`, it goes anyway once that long has passed without the turn. */
export function withRefreshLock<T>(call: () => Promise<T>, sendAfter?: number): Promise<T> {
  const locks = typeof navigator === "undefined" ? undefined : navigator.locks;
  return locks ? withWebLock(locks, call, sendAfter) : withLease(call, sendAfter);
}

/** Say that the service refused the shared cookie, for the tabs waiting their turn. `code` is the refusal's name. */
export function noteRefreshRefused(code: string | undefined): void {
  write(REFUSED_KEY, { at: Date.now(), code });
}

/** The refusal another tab was given since `since`, when this one started waiting: its cookie is the same. */
export function refreshRefusedSince(since: number): { code?: string } | undefined {
  const refused = read<{ at: number; code?: string }>(REFUSED_KEY);
  return refused && refused.at >= since && refused.at <= Date.now()
    ? { code: refused.code }
    : undefined;
}

/** The service took the cookie: whatever it refused before says nothing now. */
export function clearRefreshRefused(): void {
  forget(REFUSED_KEY);
}

/** Told on `window` when no sign-out is waiting any more. */
const SIGN_OUT_OVER = "auth:signOutOver";

/** The mark when storage did not take it. Only then: another tab's clear must be seen here too. */
let unwrittenSignOut = false;

/** The person asked to sign out: until the service has taken it, the shared cookie is no longer theirs to use. */
export function noteSignOut(): void {
  write(SIGN_OUT_KEY, true);
  unwrittenSignOut = read<boolean>(SIGN_OUT_KEY) !== true;
}

/** Whether a sign-out is still to be taken by the service. */
export function signOutPending(): boolean {
  return unwrittenSignOut || read<boolean>(SIGN_OUT_KEY) === true;
}

/** The service took the sign-out, or a new sign-in has replaced the cookie. */
export function clearSignOut(): void {
  unwrittenSignOut = false;
  forget(SIGN_OUT_KEY);
  window.dispatchEvent(new Event(SIGN_OUT_OVER));
}

/** Follow the sign-out of this browser: one asked for in another tab, and the end of the waiting in any. */
export function onSignOut(asked: () => void, over: () => void): () => void {
  const stored = (event: StorageEvent) => {
    if (event.key !== SIGN_OUT_KEY) return;
    if (event.newValue) asked();
    else over();
  };
  window.addEventListener("storage", stored);
  window.addEventListener(SIGN_OUT_OVER, over);
  return () => {
    window.removeEventListener("storage", stored);
    window.removeEventListener(SIGN_OUT_OVER, over);
  };
}
