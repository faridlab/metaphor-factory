import { MantineProvider } from "@mantine/core";
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { setWorkspaces } from "@/auth/workspace";
import { seedFixtureWorkspaces } from "@/fixtures/FrameFixture";
import { useBrand } from "@/lib/brand";
import { PhoneBar } from "./PhoneBar";

// The bar's own words are what is under test: the search, the bell and the mark are drawn by their own parts.
vi.mock("@tanstack/react-router", () => ({ useRouterState: () => "/" }));
vi.mock("@/components/nav/GlobalSearch", () => ({ GlobalSearch: () => null }));
vi.mock("@/components/nav/InboxMenu", () => ({ InboxMenu: () => null }));
vi.mock("./AppSidebar", () => ({ WorkspaceMark: () => null }));

const brand = useBrand.getState();

afterEach(() => {
  cleanup();
  setWorkspaces(null);
  useBrand.setState(brand);
});

const show = () =>
  render(
    <MantineProvider>
      <PhoneBar onOpen={() => {}} />
    </MantineProvider>,
  );

describe("the bar over a phone screen", () => {
  it("names the product while no workspace is open", () => {
    useBrand.setState({ name: "Acme Admin" });
    show();
    expect(screen.getByText("Acme Admin")).toBeTruthy();
  });

  it("names the open workspace, as the sidebar does", async () => {
    useBrand.setState({ name: "Acme Admin" });
    await act(() => seedFixtureWorkspaces(3));
    show();
    expect(screen.getByText("North branch")).toBeTruthy();
    expect(screen.queryByText("Acme Admin")).toBeNull();
  });
});
