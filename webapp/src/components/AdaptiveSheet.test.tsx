import { MantineProvider } from "@mantine/core";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AdaptiveSheet, SHEET_BELOW } from "./shared";

/** A screen this wide: `(max-width: Npx)` matches when the screen is no wider than N. */
function screenWidth(width: number) {
  window.matchMedia = ((query: string) => {
    const max = Number(/max-width:\s*(\d+)px/.exec(query)?.[1] ?? Number.POSITIVE_INFINITY);
    return {
      matches: width <= max,
      media: query,
      addEventListener() {},
      removeEventListener() {},
      addListener() {},
      removeListener() {},
      onchange: null,
      dispatchEvent: () => false,
    };
  }) as unknown as typeof window.matchMedia;
}

beforeEach(() => {
  if (!("ResizeObserver" in window))
    Object.defineProperty(window, "ResizeObserver", {
      configurable: true,
      value: class {
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    });
});
afterEach(cleanup);

const show = (
  opened: boolean,
  onClose = vi.fn(),
  children: Parameters<typeof AdaptiveSheet>[0]["children"] = <p>inside</p>,
) =>
  render(
    <MantineProvider env="test">
      <AdaptiveSheet
        opened={opened}
        onClose={onClose}
        title="Edit row"
        footer={<button type="button">Done</button>}
      >
        {children}
      </AdaptiveSheet>
    </MantineProvider>,
  );

describe("AdaptiveSheet", () => {
  it("opens as a dialog on a wide screen, with its title, content and footer", () => {
    screenWidth(1280);
    show(true);
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByText("Edit row")).toBeTruthy();
    expect(screen.getByText("inside")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Done" })).toBeTruthy();
    expect(document.querySelector(".mantine-Drawer-content")).toBeNull();
  });

  it("rises from the foot of a phone, with the same title, content and footer", () => {
    screenWidth(SHEET_BELOW - 1);
    show(true);
    expect(document.querySelector(".mantine-Drawer-content")).not.toBeNull();
    expect(screen.getByText("Edit row")).toBeTruthy();
    expect(screen.getByText("inside")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Done" })).toBeTruthy();
  });

  it("switches at the breakpoint: the width itself is still a dialog", () => {
    screenWidth(SHEET_BELOW);
    show(true);
    expect(document.querySelector(".mantine-Drawer-content")).toBeNull();
  });

  it("takes the dialog's width from desktopSize, medium when left out", () => {
    screenWidth(1280);
    const size = () =>
      (document.querySelector(".mantine-Modal-root") as HTMLElement).style.getPropertyValue(
        "--modal-size",
      );
    show(true);
    expect(size()).toBe("var(--modal-size-md)");
    cleanup();
    render(
      <MantineProvider env="test">
        <AdaptiveSheet opened onClose={() => {}} title="Edit row" desktopSize="xl">
          <p>inside</p>
        </AdaptiveSheet>
      </MantineProvider>,
    );
    expect(size()).toBe("var(--modal-size-xl)");
  });

  it("mounts nothing while closed", () => {
    screenWidth(1280);
    show(false);
    expect(screen.queryByText("inside")).toBeNull();
  });

  it("tells its content which view it is in", () => {
    screenWidth(375);
    show(true, vi.fn(), ({ phone }) => <p>{phone ? "phone view" : "wide view"}</p>);
    expect(screen.getByText("phone view")).toBeTruthy();
    cleanup();
    screenWidth(1280);
    show(true, vi.fn(), ({ phone }) => <p>{phone ? "phone view" : "wide view"}</p>);
    expect(screen.getByText("wide view")).toBeTruthy();
  });

  it("keeps the view it opened in while the window is resized, so what was typed is not lost", () => {
    // A screen whose width can change under an open sheet: every listener hears the new answer.
    let width = 1280;
    const heard = new Map<(event: { matches: boolean }) => void, number>();
    window.matchMedia = ((query: string) => {
      const max = Number(/max-width:\s*(\d+)px/.exec(query)?.[1] ?? Number.POSITIVE_INFINITY);
      return {
        get matches() {
          return width <= max;
        },
        media: query,
        addEventListener: (_: string, listener: (event: { matches: boolean }) => void) =>
          heard.set(listener, max),
        removeEventListener: (_: string, listener: (event: { matches: boolean }) => void) =>
          heard.delete(listener),
        onchange: null,
        dispatchEvent: () => false,
      };
    }) as unknown as typeof window.matchMedia;
    const resize = (to: number) =>
      act(() => {
        width = to;
        for (const [listener, max] of [...heard]) listener({ matches: width <= max });
      });
    const sheet = (opened: boolean) => (
      <MantineProvider env="test">
        <AdaptiveSheet opened={opened} onClose={() => {}} title="Edit row">
          <input aria-label="Name" />
        </AdaptiveSheet>
      </MantineProvider>
    );

    const view = render(sheet(true));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "typed" } });
    resize(375);
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("typed");
    expect(document.querySelector(".mantine-Drawer-content")).toBeNull();

    // The next opening suits the screen as it is then.
    view.rerender(sheet(false));
    view.rerender(sheet(true));
    expect(document.querySelector(".mantine-Drawer-content")).not.toBeNull();
  });

  it("closes through the close button", () => {
    screenWidth(1280);
    const onClose = vi.fn();
    show(true, onClose);
    fireEvent.click(document.querySelector("button.mantine-Modal-close") as Element);
    expect(onClose).toHaveBeenCalled();
  });
});
