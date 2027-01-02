import { MantineProvider } from "@mantine/core";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { type ReactNode, useState } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { ReadOnlyScope } from "@/components/page/ReadOnlyScope";
import { setLocale } from "@/lib/i18n";
import { ticket } from "@/test/fixtures";
import { RecommendedChoice, type RecommendedChoiceProps } from "./RecommendedChoice";

afterEach(() => {
  cleanup();
  setLocale("en");
});

const states = ticket.lifecycle?.states ?? [];
const options = states.slice(0, 3).map((state) => ({ value: state, label: state }));

const mount = (ui: ReactNode) => render(<MantineProvider env="test">{ui}</MantineProvider>);

function Choose(props: Partial<RecommendedChoiceProps>) {
  const [value, setValue] = useState<string | null>(null);
  return (
    <RecommendedChoice
      label="Next state"
      options={options}
      recommended="submitted"
      reason="Everything is filled in."
      value={value}
      onChange={setValue}
      {...props}
    />
  );
}

const radio = (name: RegExp) => screen.getByRole("radio", { name });
const checked = (name: RegExp) => radio(name).getAttribute("aria-checked");

describe("a choice with a recommended option", () => {
  it("marks the recommended option alone, says why, and chooses nothing by itself", () => {
    mount(<Choose />);
    expect(screen.getByRole("radiogroup", { name: "Next state" })).toBeTruthy();
    const marked = radio(/submitted.*Recommended.*Why: Everything is filled in\./);
    expect(screen.getAllByText("Recommended")).toHaveLength(1);
    expect(marked.getAttribute("aria-checked")).toBe("false");
    expect(screen.queryByRole("radio", { checked: true })).toBeNull();
  });

  it("lets the person pick any option, by press and by arrow keys", () => {
    mount(<Choose />);
    // With nothing chosen the first option is the one in the tab order.
    expect(radio(/draft/).tabIndex).toBe(0);
    expect(radio(/approved/).tabIndex).toBe(-1);
    fireEvent.click(radio(/approved/));
    expect(checked(/approved/)).toBe("true");
    expect(radio(/approved/).tabIndex).toBe(0);
    fireEvent.keyDown(radio(/approved/), { key: "ArrowDown" });
    expect(checked(/draft/)).toBe("true");
    expect(document.activeElement).toBe(radio(/draft/));
    fireEvent.keyDown(radio(/draft/), { key: "ArrowUp" });
    expect(checked(/approved/)).toBe("true");
  });

  it.each([
    ["asked", <Choose key="a" value="draft" readOnly />],
    [
      "in a read-only scope",
      <ReadOnlyScope key="s" readOnly message={null}>
        <Choose value="draft" />
      </ReadOnlyScope>,
    ],
  ])("offers no control when read-only is %s", (_, ui) => {
    mount(ui);
    expect(screen.queryByRole("radio")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
    const items = screen.getAllByRole("listitem");
    expect(items).toHaveLength(3);
    expect(items[0]?.getAttribute("aria-current")).toBe("true");
    expect(items[0]?.textContent).toContain("Chosen");
    expect(items[1]?.textContent).toContain("Recommended");
    expect(items[1]?.textContent).toContain("Why: Everything is filled in.");
  });

  it("words the mark in the interface's language", () => {
    setLocale("id");
    mount(<Choose />);
    expect(screen.getByText("Disarankan")).toBeTruthy();
    expect(screen.getByText(/Alasan:/)).toBeTruthy();
  });
});
