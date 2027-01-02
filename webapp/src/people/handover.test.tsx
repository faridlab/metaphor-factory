import { MantineProvider } from "@mantine/core";
import { ModalsProvider } from "@mantine/modals";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { OwnershipTransfer } from "@/lib/api/adapters/types";
import { ApiError } from "@/lib/api/client";
import { fakeHandover, fakePeople, member, refusal, TEAM, transfer } from "@/test/people";
import { type PeopleConfig, resetPeople, setPeople } from "./config";
import { MembersPage } from "./MembersPage";

/**
 * Handing the workspace over from the team screen: the owner's button and dialog, the waiting notice with its
 * withdraw, and the member asked taking over. The caller is `u-1`, the owner, unless a case says otherwise.
 */
const auth = vi.hoisted(() => ({
  user: { id: "u-1", name: "Alex Morgan", email: "alex@example.test" },
  can: (_p: string): boolean => true,
  logout: vi.fn(async () => {}),
  adopt: vi.fn(async () => {}),
}));
/** What the account's two-step state reads as; `null` while unknown, as for a backend that cannot say. */
const twoStep = vi.hoisted(() => ({ enabled: null as boolean | null }));
vi.mock("@/features/auth/useTwoFactorEnabled", () => ({
  useTwoFactorEnabled: () => twoStep.enabled,
}));
vi.mock("@/auth/AuthProvider", () => ({
  AuthProvider: ({ children }: { children: React.ReactNode }) => children,
  useAuth: () => ({ ...auth, status: "authenticated", login: vi.fn(), runs: () => true }),
}));

function setup(
  open: OwnershipTransfer[] = [],
  mine: OwnershipTransfer[] = [],
  config: Partial<PeopleConfig> = {},
  missing: readonly string[] = [],
) {
  const fake = fakePeople();
  const handover = fakeHandover(open, mine);
  Object.assign(fake.adapter, handover);
  for (const call of missing) delete (fake.adapter as unknown as Record<string, unknown>)[call];
  setPeople({
    adapter: fake.adapter,
    roles: [
      { key: "owner", label: "Owner" },
      { key: "admin", label: "Manager" },
      { key: "staff", label: "Store staff" },
    ],
    ...config,
  });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const page = () => (
    <MantineProvider env="test">
      <QueryClientProvider client={client}>
        <ModalsProvider>
          <MembersPage
            tab="members"
            invite={false}
            onTabChange={vi.fn()}
            onInviteChange={vi.fn()}
          />
        </ModalsProvider>
      </QueryClientProvider>
    </MantineProvider>
  );
  const view = render(page());
  /** The two-step state answers while the dialog is already on screen. */
  const answer = (enabled: boolean) => {
    twoStep.enabled = enabled;
    view.rerender(page());
  };
  return { ...fake, handover, answer };
}

const type = (label: RegExp | string, value: string) =>
  fireEvent.change(screen.getByLabelText(label), { target: { value } });

beforeEach(() => {
  auth.user = { id: "u-1", name: "Alex Morgan", email: "alex@example.test" };
  auth.can = () => true;
  auth.adopt.mockClear();
  twoStep.enabled = null;
});

afterEach(() => {
  cleanup();
  resetPeople();
});

describe("the owner hands the workspace over", () => {
  it("offers the button to the owner only, and not to a member", async () => {
    setup();
    await screen.findByText("Dewi Lestari");
    expect(document.querySelector("[data-handover-start]")).not.toBeNull();
    cleanup();
    auth.user = { id: "u-2", name: "Dewi Lestari", email: "dewi@example.test" };
    setup();
    await screen.findByText("Dewi Lestari");
    expect(document.querySelector("[data-handover-start]")).toBeNull();
  });

  it("hides the button where the team API cannot start a handover, or the caller may not", async () => {
    setup([], [], {}, ["startTransfer"]);
    await screen.findByText("Dewi Lestari");
    expect(document.querySelector("[data-handover-start]")).toBeNull();
    cleanup();
    resetPeople();
    auth.can = (p) => p !== "team.transfers.create";
    const fake = fakePeople();
    Object.assign(fake.adapter, fakeHandover());
    (fake.adapter.permissions as unknown as Record<string, string>).startTransfer =
      "team.transfers.create";
    setPeople({ adapter: fake.adapter, roles: [] });
    render(
      <MantineProvider env="test">
        <QueryClientProvider client={new QueryClient()}>
          <ModalsProvider>
            <MembersPage
              tab="members"
              invite={false}
              onTabChange={vi.fn()}
              onInviteChange={vi.fn()}
            />
          </ModalsProvider>
        </QueryClientProvider>
      </MantineProvider>,
    );
    await screen.findByText("Dewi Lestari");
    expect(document.querySelector("[data-handover-start]")).toBeNull();
  });

  it("lists active members except the owner, the caller and the roles the product keeps out", async () => {
    setup([], [], { noHandoverRoles: ["staff"] });
    await screen.findByText("Dewi Lestari");
    fireEvent.click(document.querySelector("[data-handover-start]") as HTMLElement);
    await screen.findByText("Who takes over");
    expect(document.querySelector("[data-candidate='u-2']")).not.toBeNull();
    expect(document.querySelector("[data-candidate='u-3']")).toBeNull();
    expect(document.querySelector("[data-candidate='u-1']")).toBeNull();
  });

  it("sends the member and the password, then says who was asked", async () => {
    const { handover } = setup();
    await screen.findByText("Dewi Lestari");
    fireEvent.click(document.querySelector("[data-handover-start]") as HTMLElement);
    await screen.findByText("Who takes over");
    const submit = screen.getByRole("button", { name: "Ask them to take over" });
    expect((submit as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(document.querySelector("[data-candidate='u-2']") as HTMLElement);
    type("Your password", "secret-pass");
    fireEvent.click(submit);
    await waitFor(() => expect(handover.startTransfer).toHaveBeenCalledTimes(1));
    expect(handover.startTransfer.mock.calls[0]?.[1]).toBe("m-2");
    expect(handover.startTransfer.mock.calls[0]?.[2]).toEqual({ password: "secret-pass" });
    // The dialog closes once the request is sent.
    await waitFor(() => expect(screen.queryByText("Who takes over")).toBeNull());
  });

  it("sends an authenticator code when the person switches to it", async () => {
    const { handover } = setup();
    await screen.findByText("Dewi Lestari");
    fireEvent.click(document.querySelector("[data-handover-start]") as HTMLElement);
    await screen.findByText("Who takes over");
    fireEvent.click(document.querySelector("[data-candidate='u-2']") as HTMLElement);
    fireEvent.click(screen.getByText("Use a code from my authenticator app instead"));
    expect(document.querySelector("[data-proof='code']")).not.toBeNull();
    fireEvent.click(screen.getByText("Use a recovery code"));
    type("Recovery code", " abcd-1234 ");
    fireEvent.click(screen.getByRole("button", { name: "Ask them to take over" }));
    await waitFor(() => expect(handover.startTransfer).toHaveBeenCalledTimes(1));
    expect(handover.startTransfer.mock.calls[0]?.[2]).toEqual({ recoveryCode: "abcd-1234" });
  });

  it("words a wrong password under the field and any other refusal above the form", async () => {
    const { handover } = setup();
    await screen.findByText("Dewi Lestari");
    fireEvent.click(document.querySelector("[data-handover-start]") as HTMLElement);
    await screen.findByText("Who takes over");
    fireEvent.click(document.querySelector("[data-candidate='u-2']") as HTMLElement);
    type("Your password", "nope");
    handover.startTransfer.mockRejectedValueOnce(refusal(422, "current_password_invalid"));
    fireEvent.click(screen.getByRole("button", { name: "Ask them to take over" }));
    await screen.findByText("That password is not right.");
    expect(screen.queryByRole("alert")).toBeNull();
    handover.startTransfer.mockRejectedValueOnce(refusal(422, "ownership_transfer_open"));
    fireEvent.click(screen.getByRole("button", { name: "Ask them to take over" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("A request is already waiting");
  });
});

describe("the dialog opens on the proof the account needs", () => {
  async function open(page: ReturnType<typeof setup>) {
    await screen.findByText("Dewi Lestari");
    fireEvent.click(document.querySelector("[data-handover-start]") as HTMLElement);
    await screen.findByText("Who takes over");
    fireEvent.click(document.querySelector("[data-candidate='u-2']") as HTMLElement);
    return page;
  }
  const shown = () => document.querySelector("[data-proof]")?.getAttribute("data-proof");
  const toCode = "Use a code from my authenticator app instead";
  const toPassword = "Use my password instead";
  const submit = () =>
    fireEvent.click(screen.getByRole("button", { name: "Ask them to take over" }));
  const recovery = (value: string) => {
    fireEvent.click(screen.getByText("Use a recovery code"));
    type("Recovery code", value);
  };

  it("asks for the code, and offers no password, with two-step on", async () => {
    twoStep.enabled = true;
    const { handover } = await open(setup());
    expect(shown()).toBe("code");
    expect(screen.queryByText(toPassword)).toBeNull();
    handover.startTransfer.mockRejectedValueOnce(refusal(422, "two_factor_invalid"));
    recovery("used-up");
    submit();
    await screen.findByText("That code is not right, or was already used.");
    expect(shown()).toBe("code");
  });

  it("asks for the password, and offers no code, with two-step off", async () => {
    twoStep.enabled = false;
    await open(setup());
    expect(shown()).toBe("password");
    expect(screen.queryByText(toCode)).toBeNull();
  });

  it("starts on the password with the switch while the state is unknown", async () => {
    await open(setup());
    expect(shown()).toBe("password");
    expect(screen.getByText(toCode)).toBeTruthy();
  });

  it("moves an untouched dialog to the code when the answer arrives late", async () => {
    const page = await open(setup());
    page.answer(true);
    expect(shown()).toBe("code");
    expect(screen.queryByText(toPassword)).toBeNull();
  });

  it("keeps what was typed when the answer arrives late, and leaves the switch", async () => {
    const page = await open(setup());
    type("Your password", "secret-pass");
    page.answer(true);
    expect(shown()).toBe("password");
    expect((screen.getByLabelText("Your password") as HTMLInputElement).value).toBe("secret-pass");
    expect(screen.getByText(toCode)).toBeTruthy();
  });

  it("keeps a chosen mode when the answer arrives late", async () => {
    const page = await open(setup());
    fireEvent.click(screen.getByText(toCode));
    page.answer(false);
    expect(shown()).toBe("code");
    expect(screen.getByText(toPassword)).toBeTruthy();
  });

  it("moves to the code, with its error, when the password is refused for a code", async () => {
    const { handover } = await open(setup());
    handover.startTransfer.mockRejectedValueOnce(refusal(422, "two_factor_invalid"));
    type("Your password", "secret-pass");
    submit();
    await screen.findByText("That code is not right, or was already used.");
    expect(shown()).toBe("code");
    expect(screen.queryByText(toPassword)).toBeNull();
  });

  it("moves back to the password when a code is refused for it", async () => {
    twoStep.enabled = true;
    const { handover } = await open(setup());
    handover.startTransfer.mockRejectedValueOnce(refusal(422, "current_password_invalid"));
    recovery("abcd-1234");
    submit();
    await screen.findByText("That password is not right.");
    expect(shown()).toBe("password");
    expect(screen.queryByText(toCode)).toBeNull();
  });
});

describe("a request is waiting", () => {
  it("tells the owner who was asked, hides the start button and withdraws on confirm", async () => {
    const { handover } = setup([transfer()]);
    await waitFor(() => expect(document.querySelector("[data-handover='owner']")).not.toBeNull());
    expect(document.querySelector("[data-handover-start]")).toBeNull();
    expect(document.querySelector("[data-handover='owner']")?.textContent).toContain(
      "Waiting for Dewi Lestari to accept",
    );
    fireEvent.click(screen.getByRole("button", { name: "Withdraw request" }));
    const dialog = await screen.findByRole("dialog", { name: "Withdraw the request?" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Withdraw request" }));
    await waitFor(() =>
      expect(handover.cancelTransfer).toHaveBeenCalledWith(expect.anything(), "t-1"),
    );
  });

  it("does not offer the owner a withdraw without the call", async () => {
    setup([transfer()], [], {}, ["cancelTransfer"]);
    await waitFor(() => expect(document.querySelector("[data-handover='owner']")).not.toBeNull());
    expect(screen.queryByRole("button", { name: "Withdraw request" })).toBeNull();
  });

  it("shows the member asked the request, takes over on their proof and reads the profile again", async () => {
    auth.user = { id: "u-2", name: "Dewi Lestari", email: "dewi@example.test" };
    const { handover } = setup([], [transfer()]);
    await waitFor(() =>
      expect(document.querySelector("[data-handover='recipient']")).not.toBeNull(),
    );
    expect(document.querySelector("[data-handover='recipient']")?.textContent).toContain(
      "Alex Morgan asks you to take over",
    );
    fireEvent.click(screen.getByRole("button", { name: "Review request" }));
    await screen.findByText(/becomes a manager/);
    type("Your password", "secret-pass");
    fireEvent.click(screen.getByRole("button", { name: "Take over" }));
    await waitFor(() => expect(handover.acceptTransfer).toHaveBeenCalledTimes(1));
    expect(handover.acceptTransfer.mock.calls[0]?.[1]).toBe("t-1");
    expect(handover.acceptTransfer.mock.calls[0]?.[2]).toEqual({ password: "secret-pass" });
    await waitFor(() => expect(auth.adopt).toHaveBeenCalledTimes(1));
  });

  it("does not ask the owner's own side for the incoming list", async () => {
    const { handover } = setup();
    await screen.findByText("Dewi Lestari");
    expect(handover.incomingTransfers).not.toHaveBeenCalled();
    expect(handover.transfers).toHaveBeenCalled();
    expect(TEAM.length).toBeGreaterThan(0);
    expect(member().isOwner).toBe(true);
  });
});

describe("a product that needs more than the proof to accept", () => {
  const acceptFields = [
    { key: "permission", label: "Permission code", description: "For a second one." },
  ];

  async function openAccept() {
    auth.user = { id: "u-2", name: "Dewi Lestari", email: "dewi@example.test" };
    const { handover } = setup([], [transfer()], { acceptFields });
    await waitFor(() =>
      expect(document.querySelector("[data-handover='recipient']")).not.toBeNull(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Review request" }));
    await screen.findByRole("dialog", { name: "Take over this workspace" });
    type("Your password", "secret");
    return handover;
  }

  it("sends what was typed as extra and leaves extra out when nothing was", async () => {
    const handover = await openAccept();
    handover.acceptTransfer.mockRejectedValueOnce(refusal(422, "ownership_transfer_closed"));
    fireEvent.click(screen.getByRole("button", { name: "Take over" }));
    await screen.findByRole("alert");
    expect(handover.acceptTransfer).toHaveBeenLastCalledWith(
      expect.anything(),
      "t-1",
      { password: "secret" },
      undefined,
    );
    type("Permission code", "  code-1 ");
    fireEvent.click(screen.getByRole("button", { name: "Take over" }));
    await waitFor(() =>
      expect(handover.acceptTransfer).toHaveBeenLastCalledWith(
        expect.anything(),
        "t-1",
        { password: "secret" },
        { permission: "code-1" },
      ),
    );
  });

  it("words a refusal of the field under it", async () => {
    const handover = await openAccept();
    handover.acceptTransfer.mockRejectedValueOnce(
      new ApiError(
        422,
        "Not valid",
        { "extra.permission": "That code is not valid." },
        "x_invalid",
      ),
    );
    fireEvent.click(screen.getByRole("button", { name: "Take over" }));
    await screen.findByText("That code is not valid.");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByLabelText("Permission code").getAttribute("aria-invalid")).toBe("true");
  });

  it("asks for none of it when the owner starts", async () => {
    setup([], [], { acceptFields });
    await screen.findByText("Dewi Lestari");
    fireEvent.click(document.querySelector("[data-handover-start]") as HTMLElement);
    await screen.findByText("Who takes over");
    expect(screen.queryByLabelText("Permission code")).toBeNull();
  });
});
