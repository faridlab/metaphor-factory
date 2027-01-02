/**
 * Focus goes back to what opened a dialog when the dialog goes away.
 *
 * Mantine returns focus itself only for a dialog that stays mounted and is closed through its `opened` prop. A
 * dialog a screen mounts already open and unmounts to close (`{open ? <Modal opened … /> : null}`) takes the focused
 * element with it, and the browser then leaves focus on the page body: after Escape or Cancel a keyboard user starts
 * again from the top of the page, and a screen reader loses its place.
 *
 * This watches the page instead of each dialog, so every dialog, drawer and sheet is covered however it is mounted:
 * it remembers what had focus when focus first went into a dialog, and when that dialog leaves the page with focus
 * dropped on the body, it gives focus back. It never takes focus from where a person or the dialog's own code has
 * put it, and it does nothing when the opener is gone too (the page changed under the dialog).
 *
 * Plain DOM with no React, so it is tested on its own; `ThemeProvider` starts it once for the app.
 */

const DIALOG = '[role="dialog"], [role="alertdialog"]';

export function returnFocusFromDialogs(doc: Document = document): () => void {
  /** What had focus when focus first went into each dialog. */
  const openers = new WeakMap<Element, HTMLElement>();
  /** The dialog focus was last seen in, while focus has not gone anywhere else. */
  let held: Element | null = null;

  // Removing the focused element sends no blur or focus event, so the page is watched for the dialog leaving it.
  const observer = new MutationObserver(() => {
    if (!held || held.isConnected) return;
    const opener = openers.get(held);
    held = null;
    observer.disconnect();
    const active = doc.activeElement;
    if (active && active !== doc.body) return;
    if (opener?.isConnected) opener.focus({ preventScroll: true });
  });

  const onFocusIn = (event: FocusEvent) => {
    const target = event.target instanceof Element ? event.target : null;
    const dialog = target?.closest(DIALOG) ?? null;
    if (dialog === held) return;
    if (!dialog) {
      held = null;
      observer.disconnect();
      return;
    }
    const from = event.relatedTarget;
    if (!openers.has(dialog) && from instanceof HTMLElement && !dialog.contains(from)) {
      openers.set(dialog, from);
    }
    if (!held) observer.observe(doc.body, { childList: true, subtree: true });
    held = dialog;
  };

  doc.addEventListener("focusin", onFocusIn);
  return () => {
    doc.removeEventListener("focusin", onFocusIn);
    observer.disconnect();
    held = null;
  };
}
