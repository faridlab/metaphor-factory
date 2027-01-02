import { Button, Modal } from "@mantine/core";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import { returnFocusFromDialogs } from "./dialogFocus";

afterEach(cleanup);

/** Let the page's own watchers (a mutation observer's callback) run. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));

/** A dialog put on the page by hand, with one button in it. */
function dialogOnPage(): { dialog: HTMLElement; inside: HTMLButtonElement } {
  const dialog = document.createElement("section");
  dialog.setAttribute("role", "dialog");
  const inside = document.createElement("button");
  dialog.append(inside);
  document.body.append(dialog);
  return { dialog, inside };
}

function buttonOnPage(): HTMLButtonElement {
  const button = document.createElement("button");
  document.body.append(button);
  return button;
}

describe("focus after a dialog goes away", () => {
  it("returns to what opened it", async () => {
    const stop = returnFocusFromDialogs();
    const opener = buttonOnPage();
    opener.focus();
    const { dialog, inside } = dialogOnPage();
    inside.focus();
    dialog.remove();
    await settle();
    expect(document.activeElement).toBe(opener);
    stop();
    opener.remove();
  });

  it("returns to the dialog underneath when one dialog was opened from another", async () => {
    const stop = returnFocusFromDialogs();
    const opener = buttonOnPage();
    opener.focus();
    const first = dialogOnPage();
    first.inside.focus();
    const second = dialogOnPage();
    second.inside.focus();
    second.dialog.remove();
    await settle();
    expect(document.activeElement).toBe(first.inside);
    first.dialog.remove();
    await settle();
    expect(document.activeElement).toBe(opener);
    stop();
    opener.remove();
  });

  it("leaves focus where the person put it, and does nothing when the opener is gone too", async () => {
    const stop = returnFocusFromDialogs();
    const opener = buttonOnPage();
    const other = buttonOnPage();
    opener.focus();
    const moved = dialogOnPage();
    moved.inside.focus();
    other.focus();
    moved.dialog.remove();
    await settle();
    expect(document.activeElement).toBe(other);

    opener.focus();
    const orphan = dialogOnPage();
    orphan.inside.focus();
    opener.remove();
    orphan.dialog.remove();
    await settle();
    expect(document.activeElement).toBe(document.body);
    stop();
    other.remove();
  });

  it("stops when it is told to", async () => {
    const stop = returnFocusFromDialogs();
    stop();
    const opener = buttonOnPage();
    opener.focus();
    const { dialog, inside } = dialogOnPage();
    inside.focus();
    dialog.remove();
    await settle();
    expect(document.activeElement).toBe(document.body);
    opener.remove();
  });
});

/** A screen that mounts its dialog already open and unmounts it to close, as most screens do. */
function Screen() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button onClick={() => setOpen(true)}>Decide</Button>
      {open ? (
        <Modal
          opened
          onClose={() => setOpen(false)}
          title="Decide this"
          transitionProps={{ duration: 0 }}
        >
          <Button onClick={() => setOpen(false)}>Cancel</Button>
        </Modal>
      ) : null}
    </>
  );
}

describe.each([
  ["Escape", (dialog: HTMLElement) => fireEvent.keyDown(dialog, { key: "Escape" })],
  ["Cancel", () => fireEvent.click(screen.getByRole("button", { name: "Cancel" }))],
] as const)("a dialog the app draws, closed with %s", (_way, close) => {
  it("hands focus back to the button that opened it", async () => {
    render(
      <ThemeProvider>
        <Screen />
      </ThemeProvider>,
    );
    const opener = screen.getByRole("button", { name: "Decide" });
    opener.focus();
    fireEvent.click(opener);
    const dialog = await screen.findByRole("dialog", { name: "Decide this" });
    // The dialog takes focus as it opens, as Mantine's focus trap does in a browser.
    act(() => screen.getByRole("button", { name: "Cancel" }).focus());
    expect(dialog.contains(document.activeElement)).toBe(true);
    act(() => void close(dialog));
    await settle();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(opener);
  });
});
