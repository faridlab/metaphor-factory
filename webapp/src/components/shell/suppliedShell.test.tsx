import { MantineProvider } from "@mantine/core";
import { IconPackage, IconStar } from "@tabler/icons-react";
import { QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { cleanup, configure, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { AuthProvider } from "@/auth/AuthProvider";
import { setCallerGrants } from "@/auth/callerGrants";
import { type SuppliedSession, setSuppliedSession } from "@/auth/suppliedSession";
import { queryClient } from "@/lib/query/queryClient";
import { type MenuDefinition, resetMenu, setMenu } from "@/menu";
import { parsePath } from "@/shell/context";
import { setHomeEntry } from "@/shell/mark";
import { setInboxChoice, setLogoutChoice } from "@/shell/menus";
import { frameOf } from "../AppLayout";
import { theme } from "../theme/theme";

configure({ asyncUtilTimeout: 4000 });

/** A small console whose screens do not live under their app's own path. */
const MENU: MenuDefinition = {
  apps: [
    {
      id: "console",
      name: "Console",
      icon: IconPackage,
      sections: [
        {
          label: "Console",
          items: [
            { key: "now", label: "Now", to: "/now" },
            { key: "work", label: "Work", to: "/work" },
          ],
        },
      ],
    },
    {
      id: "records",
      name: "Records",
      sections: [{ label: "Records", items: [{ key: "log", label: "Log", to: "/work/history" }] }],
    },
  ],
};

async function show(
  path: string,
  preset: "rail" | "sidebar-header" = "rail",
  session: SuppliedSession = { permissions: ["*"] },
) {
  setSuppliedSession(session);
  const Frame = frameOf(preset);
  const router = createRouter({
    routeTree: createRootRoute({ component: () => <Frame /> }),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  await router.load();
  render(
    <QueryClientProvider client={queryClient}>
      <MantineProvider theme={theme} env="test">
        <AuthProvider>
          <RouterProvider router={router} />
        </AuthProvider>
      </MantineProvider>
    </QueryClientProvider>,
  );
}

const rail = () => screen.getByRole("navigation", { name: "Apps" });
const current = (name: string) =>
  within(rail()).getByRole("link", { name }).getAttribute("aria-current");

beforeEach(() => {
  localStorage.clear();
  setMenu(MENU);
});

afterEach(() => {
  cleanup();
  resetMenu();
  setSuppliedSession(null);
  setCallerGrants(null);
  setHomeEntry({});
  setInboxChoice(true);
  setLogoutChoice(true);
});

describe("the open app, where screens do not start with its path", () => {
  it("is marked on the rail and lists its screens in the sidebar", async () => {
    await show("/now");
    expect(current("Console")).toBe("page");
    expect(current("Records")).toBeNull();
    const side = screen.getByRole("complementary", { name: "Console" });
    expect(within(side).getByRole("link", { name: "Now" }).getAttribute("aria-current")).toBe(
      "page",
    );
  });

  it("is the app of the longest screen the path is under", () => {
    expect(parsePath("/work/42").appId).toBe("console");
    expect(parsePath("/work/history/42").appId).toBe("records");
    expect(parsePath("/workshop").appId).toBe("");
    expect(parsePath("/").appId).toBe("");
  });

  it("still reads an app's id first where the path starts with one", () => {
    expect(parsePath("/records/log")).toMatchObject({ appId: "records", resourceId: "log" });
    expect(parsePath("/now")).toMatchObject({ appId: "console", resourceId: null, page: "now" });
  });
});

describe("the home row", () => {
  const side = () => screen.getByRole("complementary", { name: "Console" });

  it("takes the product's label and icon", async () => {
    setHomeEntry({ label: "Start", icon: IconStar });
    await show("/now");
    const row = within(side()).getByRole("link", { name: "Start" });
    expect(row.querySelector("svg.tabler-icon-star")).toBeTruthy();
  });

  it("is left out where the product says so, the product's tile still leading home", async () => {
    setHomeEntry({ hidden: true });
    await show("/now");
    expect(within(side()).queryByRole("link", { name: "Home" })).toBeNull();
    expect(within(rail()).getByRole("link", { name: "Home" })).toBeTruthy();
  });

  it("is left out of the labelled sidebar too", async () => {
    setHomeEntry({ hidden: true });
    await show("/now", "sidebar-header");
    const nav = screen.getByRole("navigation", { name: "Navigation" });
    // The product's mark at the head is the one way home left.
    expect(within(nav).getAllByRole("link", { name: "Home" })).toHaveLength(1);
  });
});

describe("the person and the inbox", () => {
  it("draws the bell and a person by initials as before", async () => {
    await show("/now", "rail", { permissions: ["*"], name: "Alex Morgan" });
    expect(screen.getAllByRole("button", { name: /^Inbox/ }).length).toBeGreaterThan(0);
    expect(within(rail()).getByRole("button", { name: "Alex Morgan" }).textContent).toBe("AM");
  });

  it("draws no bell anywhere where the product has no inbox", async () => {
    setInboxChoice(false);
    await show("/now");
    expect(screen.queryByRole("button", { name: /^Inbox/ })).toBeNull();
  });

  it("shows a neutral mark for a name that is not known, and no Log out", async () => {
    await show("/now");
    const person = within(rail()).getByRole("button", { name: "Account" });
    expect(person.textContent).toBe("");
    expect(person.querySelector("svg")).toBeTruthy();
    fireEvent.click(person);
    expect(await screen.findByRole("menu")).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: "Log out" })).toBeNull();
  });
});
