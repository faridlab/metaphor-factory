import { MantineProvider } from "@mantine/core";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { SessionAdapter } from "@/lib/api/adapters/types";

/**
 * The emailed-code mode of forgot and reset: the forgot page asks for a code and goes on to the reset page with the
 * address; there the code, typed or carried in the address, goes to the adapter as `token` with the new password.
 * Without the mode, both pages keep the link flow.
 */
const { adapter } = vi.hoisted(() => ({ adapter: { session: {} as Partial<SessionAdapter> } }));
vi.mock("@/lib/api/adapters", () => ({
  get session() {
    return adapter.session;
  },
  wire: { credentials: "omit", request: (r: unknown) => r, response: (r: unknown) => r },
}));

const { ApiError } = await import("@/lib/api/client");
const { ForgotPasswordPage } = await import("./ForgotPasswordPage");
const { ResetPasswordPage } = await import("./ResetPasswordPage");
const { setPasswordResetMode, passwordResetMode, resetCodeDigits } = await import(
  "./forgotPassword"
);

async function show(at: string) {
  const root = createRootRoute();
  const forgot = createRoute({
    getParentRoute: () => root,
    path: "/forgot-password",
    component: ForgotPasswordPage,
  });
  const reset = createRoute({
    getParentRoute: () => root,
    path: "/reset-password",
    component: ResetPasswordPage,
    validateSearch: (search: Record<string, unknown>) => ({
      token: search.token === undefined ? undefined : String(search.token),
      email: typeof search.email === "string" ? search.email : undefined,
      sent: search.sent === 1 || search.sent === "1" ? (1 as const) : undefined,
    }),
  });
  const login = createRoute({
    getParentRoute: () => root,
    path: "/login",
    component: () => <p>login page</p>,
  });
  const router = createRouter({
    routeTree: root.addChildren([forgot, reset, login]),
    history: createMemoryHistory({ initialEntries: [at] }),
  });
  await router.load();
  render(
    <MantineProvider>
      <RouterProvider router={router} />
    </MantineProvider>,
  );
  return router;
}

async function setPasswords(password: string, confirm = password) {
  fireEvent.change(await screen.findByLabelText("New password"), { target: { value: password } });
  fireEvent.change(screen.getByLabelText("Repeat the new password"), {
    target: { value: confirm },
  });
  fireEvent.click(screen.getByRole("button", { name: "Save password" }));
}

afterEach(() => {
  cleanup();
  adapter.session = {};
  setPasswordResetMode(null);
});

describe("the mode in force", () => {
  it("is the link unless the product or the adapter says code", () => {
    expect(passwordResetMode()).toBe("link");
    expect(passwordResetMode("code")).toBe("code");
    setPasswordResetMode("link");
    expect(passwordResetMode("code")).toBe("link");
    setPasswordResetMode("code");
    expect(passwordResetMode()).toBe("code");
  });

  it("keeps only the digits of a code, never more than its length", () => {
    expect(resetCodeDigits("04 29-17")).toBe("042917");
    expect(resetCodeDigits(4291712)).toBe("429171");
    expect(resetCodeDigits(undefined)).toBe("");
  });
});

describe("forgot and reset by an emailed code", () => {
  it("asks for a code, then opens the reset page with the address and the wait", async () => {
    const forgotPassword = vi.fn().mockResolvedValue(undefined);
    adapter.session = { forgotPassword, resetPassword: vi.fn(), passwordReset: "code" };
    const router = await show("/forgot-password");
    fireEvent.change(await screen.findByLabelText("Email"), {
      target: { value: "ana@example.test" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Send code" }));

    expect(
      await screen.findByText(
        "If ana@example.test is registered, we sent a 6-digit code there. Enter it with your new password.",
      ),
    ).toBeTruthy();
    expect(forgotPassword).toHaveBeenCalledWith(expect.anything(), "ana@example.test");
    expect(router.state.location.pathname).toBe("/reset-password");
    expect((screen.getByLabelText("Email") as HTMLInputElement).value).toBe("ana@example.test");
    const resend = screen.getByRole("button", { name: /Send a new code \(\d:\d\d\)/ });
    expect((resend as HTMLButtonElement).disabled).toBe(true);
  });

  it("sends the code as the token with the address and both passwords, then leads to sign-in", async () => {
    const resetPassword = vi.fn().mockResolvedValue(undefined);
    adapter.session = { resetPassword, forgotPassword: vi.fn() };
    setPasswordResetMode("code");
    await show("/reset-password?email=ana%40example.test&token=042917");
    await setPasswords("Baru12345");

    expect(await screen.findByRole("heading", { level: 1, name: "Password saved" })).toBeTruthy();
    expect(resetPassword).toHaveBeenCalledWith(expect.anything(), {
      token: "042917",
      email: "ana@example.test",
      password: "Baru12345",
      passwordConfirmation: "Baru12345",
    });
  });

  it("asks for the whole code before sending", async () => {
    const resetPassword = vi.fn();
    adapter.session = { resetPassword, passwordReset: "code" };
    await show("/reset-password?email=ana%40example.test&token=0429");
    await setPasswords("Baru12345");
    expect(await screen.findByText("The code has 6 digits")).toBeTruthy();
    expect(resetPassword).not.toHaveBeenCalled();
  });

  it("keeps what was typed and says the service's words when it refuses the code", async () => {
    adapter.session = {
      passwordReset: "code",
      resetPassword: vi.fn().mockRejectedValue(new Error("Invalid or expired reset code")),
    };
    await show("/reset-password?email=ana%40example.test&token=042917");
    await setPasswords("Baru12345");
    await waitFor(() => expect(screen.getByText("Password not saved")).toBeTruthy());
    expect(screen.getByText("Invalid or expired reset code")).toBeTruthy();
    expect((screen.getByLabelText("New password") as HTMLInputElement).value).toBe("Baru12345");
  });

  it("sends a new code from the reset page once the wait is over", async () => {
    const forgotPassword = vi.fn().mockResolvedValue(undefined);
    adapter.session = { passwordReset: "code", forgotPassword, resetPassword: vi.fn() };
    await show("/reset-password?email=ana%40example.test");
    fireEvent.click(await screen.findByRole("button", { name: "Send a new code" }));
    await waitFor(() =>
      expect(forgotPassword).toHaveBeenCalledWith(expect.anything(), "ana@example.test"),
    );
    expect(await screen.findByRole("button", { name: /Send a new code \(/ })).toBeTruthy();
  });

  it("says to wait, on the forgot page, when the service refuses one more code for the address", async () => {
    const forgotPassword = vi.fn().mockRejectedValue(new ApiError(429, "Too many requests"));
    adapter.session = { forgotPassword, resetPassword: vi.fn(), passwordReset: "code" };
    const router = await show("/forgot-password");
    fireEvent.change(await screen.findByLabelText("Email"), {
      target: { value: "ana@example.test" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Send code" }));

    const said = await screen.findByRole("alert");
    // Only the wait: a code lives a quarter of an hour and the refusal can last an hour, so no code is promised.
    expect(said.textContent).toBe(
      "Too many requests for a code. Wait up to an hour, then try again.",
    );
    expect(router.state.location.pathname).toBe("/forgot-password");
  });

  it("says what to do when no code comes, and promises nothing about older codes", async () => {
    adapter.session = { passwordReset: "code", forgotPassword: vi.fn(), resetPassword: vi.fn() };
    await show("/reset-password?email=ana%40example.test&sent=1");
    expect(
      await screen.findByText(
        "No code yet? Check your spam or promotions folder, then ask for a new code.",
      ),
    ).toBeTruthy();
    expect(screen.queryByText(/cancels/)).toBeNull();
    // The service wants more of a password than its length, and the page says so before the person types one.
    expect(screen.getByText("At least 8 characters, with a letter and a digit.")).toBeTruthy();
  });

  it("says to wait, not that the password was not saved, when a new code is refused for asking too often", async () => {
    const forgotPassword = vi.fn().mockRejectedValue(new ApiError(429, "Too many requests"));
    adapter.session = { passwordReset: "code", forgotPassword, resetPassword: vi.fn() };
    await show("/reset-password?email=ana%40example.test");
    fireEvent.click(await screen.findByRole("button", { name: "Send a new code" }));

    const said = await screen.findByRole("alert");
    expect(said.textContent).toContain("Wait up to an hour, then try again.");
    expect(screen.queryByText("Password not saved")).toBeNull();
  });

  it("names a new code that could not be sent as a failed send, in the service's words", async () => {
    const forgotPassword = vi.fn().mockRejectedValue(new Error("The mail service is down"));
    adapter.session = { passwordReset: "code", forgotPassword, resetPassword: vi.fn() };
    await show("/reset-password?email=ana%40example.test");
    fireEvent.click(await screen.findByRole("button", { name: "Send a new code" }));

    expect(await screen.findByText("Send failed")).toBeTruthy();
    expect(screen.getByText("The mail service is down")).toBeTruthy();
    expect(screen.queryByText("Password not saved")).toBeNull();
  });

  it("says a refusal for asking too often once: the page's own words, without the shell's general notice", async () => {
    const { api, TOO_MANY_REQUESTS_EVENT } = await import("@/lib/api/client");
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () => new Response(JSON.stringify({ error: "Too many attempts." }), { status: 429 }),
      ),
    );
    const told = vi.fn();
    window.addEventListener(TOO_MANY_REQUESTS_EVENT, told);
    // The call as an adapter makes it, through the shared transport that announces every 429.
    const forgotPassword = async () => void (await api.post("auth/forgot-password", { json: {} }));
    adapter.session = { passwordReset: "code", forgotPassword, resetPassword: vi.fn() };
    try {
      await show("/forgot-password");
      fireEvent.change(await screen.findByLabelText("Email"), {
        target: { value: "ana@example.test" },
      });
      fireEvent.click(screen.getByRole("button", { name: "Send code" }));
      expect((await screen.findByRole("alert")).textContent).toContain("Wait up to an hour");
      cleanup();

      await show("/reset-password?email=ana%40example.test");
      fireEvent.click(await screen.findByRole("button", { name: "Send a new code" }));
      expect((await screen.findByRole("alert")).textContent).toContain("Wait up to an hour");
      expect(told).not.toHaveBeenCalled();

      // Any other call still tells the shell.
      await api.get("anything").catch(() => undefined);
      expect(told).toHaveBeenCalledTimes(1);
    } finally {
      window.removeEventListener(TOO_MANY_REQUESTS_EVENT, told);
      vi.unstubAllGlobals();
    }
  });

  it("keeps the link flow when no mode is chosen", async () => {
    adapter.session = { resetPassword: vi.fn(), forgotPassword: vi.fn() };
    await show("/reset-password?email=ana%40example.test");
    expect(
      await screen.findByRole("heading", { level: 1, name: "This link cannot be used" }),
    ).toBeTruthy();
  });
});
