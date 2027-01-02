import { MantineProvider } from "@mantine/core";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ToastHost } from "./ToastHost";
import { useToasts } from "./toastStore";

afterEach(() => {
  cleanup();
  useToasts.setState({ toasts: [], said: null });
});

describe("the app's toasts", () => {
  it("draws a raised toast, and its action runs once and closes it", () => {
    render(
      <MantineProvider>
        <ToastHost />
      </MantineProvider>,
    );
    const run = vi.fn();
    act(() => useToasts.getState().toast("Price updated", { label: "Undo", run }));
    expect(document.querySelector("[data-toast]")?.textContent).toContain("Price updated");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    expect(run).toHaveBeenCalledTimes(1);
    expect(document.querySelector("[data-toast]")).toBeNull();
  });

  it("says each toast through one polite live region that is on the page before any toast", () => {
    render(
      <MantineProvider>
        <ToastHost />
      </MantineProvider>,
    );
    // There from the start and empty: a region that arrives with its words is not read reliably.
    const region = screen.getByRole("status");
    expect(region.getAttribute("aria-live")).toBe("polite");
    expect(region.textContent).toBe("");

    act(() => useToasts.getState().toast("Saved"));
    expect(screen.getByRole("status")).toBe(region);
    expect(region.textContent).toBe("Saved");
    // Said once: the pill on screen is not a live region of its own.
    const pill = document.querySelector("[data-toast]") as HTMLElement;
    expect(pill.closest("[aria-live], [role='status'], [role='alert']")).toBeNull();

    act(() => useToasts.getState().toast("Decision recorded"));
    expect(screen.getAllByRole("status")).toHaveLength(1);
    expect(region.textContent).toBe("Decision recorded");
  });

  it("does not say an older toast again when the newer one goes first", () => {
    render(
      <MantineProvider>
        <ToastHost />
      </MantineProvider>,
    );
    act(() => useToasts.getState().toast("Saved"));
    act(() => useToasts.getState().toast("Sent"));
    const newest = useToasts.getState().toasts.at(-1);
    act(() => useToasts.getState().dismissToast(newest?.id ?? -1));
    expect(document.querySelector("[data-toast]")?.textContent).toContain("Saved");
    expect(screen.getByRole("status").textContent).toBe("");
  });
});
