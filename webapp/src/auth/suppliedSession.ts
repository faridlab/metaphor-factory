import type { Permission, Role } from "./rbac";

/**
 * A session the product already has, for a host that signed the person in before the page loaded (a page served by a
 * program on the person's own machine, or by a host with its own sign-in). The shell and the screens are then drawn
 * from what is given here: the skeleton asks no profile, refreshes no token and shows no sign-in page, and offers no
 * Log out, since the session is not its to end.
 *
 * It is UX, not security, as every client-side grant is: whatever serves the page stays the authority.
 */
export interface SuppliedSession {
  /** What the person may do (`resource:action`, wildcards as the service writes them). `["*"]` for everything,
   *  an empty list for nothing that is gated. */
  permissions: readonly Permission[];
  /** The person's name; leave it out when it is not known, and the avatar shows a neutral mark. */
  name?: string;
  email?: string;
  /** The person's id, for what is keyed to one: their record as "My account", a current workspace
   *  (`setWorkspaces`), the clearing of another account's data on this device. */
  id?: string;
  /** Their roles, the first the one shown; leave out when not known. */
  roles?: readonly Role[];
  /** The modules the store runs; left out, nothing is filtered by module. */
  contexts?: readonly string[];
}

let supplied: SuppliedSession | null = null;

/**
 * Run the app on a session of the product's own. Call it once at startup, before the first render; a product that has
 * to ask its host who the person is awaits that answer first. `null` restores the skeleton's sign-in.
 */
export function setSuppliedSession(session: SuppliedSession | null): void {
  supplied = session;
}

/** The session the product supplied, or null where the skeleton signs people in. */
export const suppliedSession = (): SuppliedSession | null => supplied;
