import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { callerHolds, setCallerGrants } from "@/auth/callerGrants";
import { logoutChoiceOn, setLogoutChoice } from "@/shell/menus";
import { AuthProvider, useAuth } from "./AuthProvider";
import { type SuppliedSession, setSuppliedSession } from "./suppliedSession";

afterEach(() => {
  cleanup();
  setSuppliedSession(null);
  setCallerGrants(null);
  vi.restoreAllMocks();
});

let auth: ReturnType<typeof useAuth>;
function Probe() {
  auth = useAuth();
  return <output>{`${auth.status}:${auth.user?.name ?? "-"}`}</output>;
}

function start(session: SuppliedSession) {
  setSuppliedSession(session);
  const fetched = vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("no request expected"));
  render(
    <AuthProvider>
      <Probe />
    </AuthProvider>,
  );
  return fetched;
}

describe("a session the product supplies", () => {
  it("is signed in from the first render, with no call to a service", () => {
    const fetched = start({ permissions: ["run:read"], name: "Alex Morgan", roles: ["operator"] });
    expect(screen.getByRole("status").textContent).toBe("authenticated:Alex Morgan");
    expect(auth.user?.role).toBe("operator");
    expect(fetched).not.toHaveBeenCalled();
  });

  it("may do what it says, and nothing else, even with no role known", () => {
    start({ permissions: ["run:*"] });
    expect(auth.can("run:create")).toBe(true);
    expect(auth.can("user:read")).toBe(false);
    expect(callerHolds("run:read")).toBe(true);
    expect(auth.user).toMatchObject({ name: "", email: "", role: "", roles: [] });
  });

  it("filters by the modules it names, and by none when it names none", () => {
    start({ permissions: [], contexts: ["Runs"] });
    expect(auth.runs("runs")).toBe(true);
    expect(auth.runs("billing")).toBe(false);
  });

  it("is not ended by the page: neither Log out nor a refused call signs it out", async () => {
    const fetched = start({ permissions: ["*"], name: "Alex Morgan" });
    await act(async () => {
      window.dispatchEvent(new Event("auth:logout"));
      await auth.logout();
      await auth.adopt();
    });
    expect(screen.getByRole("status").textContent).toBe("authenticated:Alex Morgan");
    expect(fetched).not.toHaveBeenCalled();
  });

  it("offers no Log out, whatever the product's own switch says", () => {
    setSuppliedSession({ permissions: ["*"] });
    setLogoutChoice(true);
    expect(logoutChoiceOn()).toBe(false);
    setSuppliedSession(null);
    expect(logoutChoiceOn()).toBe(true);
  });
});
