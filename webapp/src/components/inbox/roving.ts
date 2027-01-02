// The thread as one tab stop: of the "⋯" buttons beside the messages only one stays in the tab order,
// the one last focused or else the newest; the arrows, Home and End move between them. The messages themselves are not
// controls, so the buttons are what the keyboard walks. Pure DOM, tested without a framework.

const MORE = "[data-more]";

function buttons(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(MORE));
}

/** Puts `active` (or the newest button) in the tab order and every other "⋯" out of it; returns the one kept. */
export function roveMore(root: HTMLElement, active: HTMLElement | null): HTMLElement | null {
  const all = buttons(root);
  const keep = active && all.includes(active) ? active : (all.at(-1) ?? null);
  for (const button of all) button.tabIndex = button === keep ? 0 : -1;
  return keep;
}

/** The "⋯" an arrow, Home or End moves to from `from`, or null when the key does not move between messages. */
export function moveMore(root: HTMLElement, from: HTMLElement, key: string): HTMLElement | null {
  const all = buttons(root);
  const at = all.indexOf(from);
  if (at < 0) return null;
  if (key === "Home") return all[0] ?? null;
  if (key === "End") return all.at(-1) ?? null;
  if (key === "ArrowUp") return all[at - 1] ?? null;
  if (key === "ArrowDown") return all[at + 1] ?? null;
  return null;
}
