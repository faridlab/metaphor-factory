import type { ReactNode } from "react";

/**
 * Live numbers beside sidebar items: a product says which menu item counts what (orders waiting, chats
 * unanswered) by giving, per item key, a React hook that answers the number. The sidebar calls the hook while
 * the item is on screen and shows nothing when it answers zero or nothing, so a quiet list stays quiet.
 */
export type CountHook = () => number | undefined;

/** How a product words an item's number, in place of the bare figure: "4 running", or a figure with words for a
 *  screen reader. */
export type CountText = (count: number) => ReactNode;

let counts: Record<string, CountHook> = {};
let texts: Record<string, CountText> = {};

/** The count hooks, by menu item key (a resource name or a screen's key). */
export function setMenuCounts(map: Record<string, CountHook>): void {
  counts = map;
}

/** The count hook of a menu item, if the product gave one. */
export const countHookOf = (key: string): CountHook | undefined => counts[key];

/** The wording of a menu item's number, by the same key; an item without one shows the figure. */
export function setMenuCountText(map: Record<string, CountText>): void {
  texts = map;
}

/** The wording of a menu item's number, if the product gave one. */
export const countTextOf = (key: string): CountText | undefined => texts[key];

/** How a count reads: as is up to 99, then "99+". */
export const countLabel = (n: number): string => (n > 99 ? "99+" : String(n));
