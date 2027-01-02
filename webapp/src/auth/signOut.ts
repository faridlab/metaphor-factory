import { notifications } from "@mantine/notifications";
import { onlineManager } from "@tanstack/react-query";
import type { KyInstance } from "ky";
import { tokenStore } from "@/auth/tokenStore";
import { session } from "@/lib/api/adapters";
import { toApiError } from "@/lib/api/client";
import { clearSignOut, noteSignOut, onSignOut, signOutPending } from "@/lib/api/refreshLock";
import { t } from "@/lib/i18n/core";

/**
 * Ending the sign-in on the service. The refresh cookie is httpOnly, so only the service can take it away: while it has
 * not answered, the session lives on. The sign-out is then kept for every tab and the next opening of the app
 * (`refreshLock.ts`), no refresh uses the cookie meanwhile, and it is sent again until the service takes it.
 */

/** The waits before it is sent again; the last one repeats. */
const RETRY_MS = [5_000, 30_000, 300_000];
/** After this many refusals (a 4xx: the service will likely not change its mind) it is sent rarely, and said so. */
const REFUSALS = 3;
const REFUSED_RETRY_MS = 3_600_000;
const NOTICE = "sign-out-pending";

let retry: ReturnType<typeof setTimeout> | undefined;
let failures = 0;
let refusals = 0;

/** Nothing is waiting any more: the notice goes, and the next sign-out starts afresh. */
function settle(): void {
  clearTimeout(retry);
  failures = 0;
  refusals = 0;
  notifications.hide(NOTICE);
}

/** 408 and 429 say nothing about the sign-out itself. */
const isRefusal = (status: number) =>
  status >= 400 && status < 500 && status !== 408 && status !== 429;

async function send(http: KyInstance, again: boolean): Promise<void> {
  clearTimeout(retry);
  try {
    await session.logout(http, { wanted: signOutPending, again });
    clearSignOut();
    settle();
  } catch (err) {
    // A sign-in has ended the waiting meanwhile.
    if (!signOutPending()) return;
    failures += 1;
    if (isRefusal(toApiError(err).status)) refusals += 1;
    const notice = { id: NOTICE, color: "yellow", autoClose: false as const };
    // It stays until the service has taken it: on a shared computer the person should know.
    if (failures === 1) notifications.show({ ...notice, message: t("auth.signOut.pending") });
    const refused = refusals >= REFUSALS;
    if (refused) notifications.update({ ...notice, message: t("auth.signOut.refused") });
    const wait = refused ? REFUSED_RETRY_MS : RETRY_MS[Math.min(failures, RETRY_MS.length) - 1];
    clearTimeout(retry);
    retry = setTimeout(() => void finishSignOut(http), wait);
  }
}

/** The person signs out. Never rejects: the local session ends regardless. */
export async function signOut(http: KyInstance): Promise<void> {
  if (session.refresh !== "cookie") {
    // The token was this page's own and is gone with it: there is nothing left that could sign the person back in.
    await session.logout(http).catch(() => undefined);
    return;
  }
  settle();
  noteSignOut();
  await send(http, false);
}

/** Sends a sign-out the service has not taken yet again; nothing when there is none. */
export async function finishSignOut(http: KyInstance): Promise<void> {
  if (signOutPending()) await send(http, true);
}

/**
 * Keeps this tab in step with the sign-out of the browser, whose tabs share one session: what the service has not taken
 * is sent again when the app opens and when the connection is back, a sign-out in another tab ends the session here,
 * and the notice goes once nothing is waiting. Returns how to stop.
 */
export function followSignOut(http: KyInstance): () => void {
  void finishSignOut(http);
  const stopOnline = onlineManager.subscribe((online) => {
    if (online) void finishSignOut(http);
  });
  const unfollow = onSignOut(() => {
    tokenStore.clear();
    window.dispatchEvent(new Event("auth:logout"));
  }, settle);
  return () => {
    stopOnline();
    unfollow();
  };
}
