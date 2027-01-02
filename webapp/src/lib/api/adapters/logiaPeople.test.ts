import type { KyInstance } from "ky";
import { describe, expect, it, vi } from "vitest";
import { logiaPeople } from "./logiaPeople";

/** A ky stand-in that records the call and answers with a JSON body. */
function http(body: unknown, status = 200) {
  const calls: { method: string; path: string; options?: Record<string, unknown> }[] = [];
  const answer = (method: string) =>
    vi.fn((path: string, options?: Record<string, unknown>) => {
      calls.push({ method, path, options });
      const res = new Response(JSON.stringify(body), { status });
      return Object.assign(Promise.resolve(res), { json: async () => body });
    });
  const client = {
    get: answer("get"),
    post: answer("post"),
    patch: answer("patch"),
    delete: answer("delete"),
  } as unknown as KyInstance;
  return { client, calls };
}

const wireMember = {
  id: "m-1",
  user: { id: "u-1", name: "Dewi", email: "dewi@example.test" },
  role: "admin",
  is_owner: false,
  status: "active",
  joined_at: "2026-11-01T00:00:00Z",
  last_login_at: null,
  invited_by: { id: "u-0", name: "Alex" },
};

describe("Logia's team API", () => {
  it("reads members with the seats and the roles the caller may give", async () => {
    const { client, calls } = http({
      data: [wireMember],
      meta: {
        total: 1,
        seats: { limit: 6, used: 3, members: 2, pending: 1, remaining: 3 },
        grantable_roles: ["staff", "finance"],
        manageable_roles: ["staff", "finance", "cashier"],
      },
    });
    const page = await logiaPeople.members(client, { search: "dewi" });
    expect(calls[0].path).toBe("api/v1/admin/tenancy/members");
    expect(calls[0].options?.searchParams).toMatchObject({
      "filter[status]": "active",
      "filter[search]": "dewi",
      "page[number]": 1,
    });
    expect(page.members[0]).toMatchObject({
      id: "m-1",
      userId: "u-1",
      name: "Dewi",
      role: "admin",
      isOwner: false,
      lastLoginAt: null,
      invitedBy: { id: "u-0", name: "Alex" },
      twoFactor: null,
    });
    expect(page.seats).toEqual({ limit: 6, used: 3, members: 2, pending: 1, remaining: 3 });
    expect(page.grantableRoles).toEqual(["staff", "finance"]);
    expect(page.manageableRoles).toEqual(["staff", "finance", "cashier"]);
  });

  it("reads the two-factor mark when the backend sends it and leaves it unknown otherwise", async () => {
    const page = await logiaPeople.members(
      http({
        data: [
          { ...wireMember, id: "m-1", two_factor: true },
          { ...wireMember, id: "m-2", two_factor: false },
          { ...wireMember, id: "m-3" },
        ],
      }).client,
    );
    expect(page.members.map((m) => m.twoFactor)).toEqual([true, false, null]);
  });

  it("keeps a missing seat count missing and an unlimited plan unlimited", async () => {
    const none = await logiaPeople.members(http({ data: [wireMember] }).client);
    expect(none.seats).toBeNull();
    expect(none.grantableRoles).toEqual([]);
    expect(none.manageableRoles).toBeUndefined();
    const open = await logiaPeople.members(
      http({
        data: [],
        meta: { seats: { limit: null, used: 2, members: 2, pending: 0, remaining: null } },
      }).client,
    );
    expect(open.seats).toMatchObject({ limit: null, remaining: null });
  });

  it("changes a role, removes a member and leaves on the member routes", async () => {
    const changed = http({ data: { ...wireMember, role: "staff" } });
    expect((await logiaPeople.changeRole(changed.client, "m-1", "staff")).role).toBe("staff");
    expect(changed.calls[0]).toMatchObject({
      method: "patch",
      path: "api/v1/admin/tenancy/members/m-1",
      options: { json: { role: "staff" } },
    });
    expect(await logiaPeople.changeRole(changed.client, "m-1", "staff")).not.toHaveProperty(
      "withdrawnInvitations",
    );
    const lowered = http({ data: wireMember, meta: { withdrawn_invitations: 1 } });
    expect(
      (await logiaPeople.changeRole(lowered.client, "m-1", "staff")).withdrawnInvitations,
    ).toBe(1);
    const removed = http({ data: { withdrawn_invitations: 2 } });
    expect(await logiaPeople.remove(removed.client, "m-1")).toEqual({ withdrawnInvitations: 2 });
    const gone = http({});
    await logiaPeople.remove(gone.client, "m-1");
    await logiaPeople.leave(gone.client);
    expect(gone.calls.map((c) => `${c.method} ${c.path}`)).toEqual([
      "delete api/v1/admin/tenancy/members/m-1",
      "delete api/v1/admin/tenancy/members/me",
    ]);
  });

  it("invites with an idempotency key, resends and revokes", async () => {
    const wire = {
      id: "i-1",
      email: "sam@example.test",
      role: "staff",
      state: "pending",
      invited_by: { id: "u-1", name: "Alex" },
      sent_at: "2026-11-24T08:00:00Z",
      expires_at: "2026-12-01T08:00:00Z",
    };
    const sent = http({ data: wire }, 201);
    const made = await logiaPeople.invite(sent.client, {
      email: "sam@example.test",
      role: "staff",
    });
    expect(made).toMatchObject({ id: "i-1", state: "pending", sentAt: "2026-11-24T08:00:00Z" });
    expect(sent.calls[0].options?.json).toEqual({ email: "sam@example.test", role: "staff" });
    expect(sent.calls[0].options?.headers).toEqual({
      "Idempotency-Key": expect.stringMatching(/[0-9a-f-]{20,}/),
    });

    const again = http({ data: wire });
    await logiaPeople.resend(again.client, "i-1");
    await logiaPeople.revoke(again.client, "i-1");
    expect(again.calls.map((c) => `${c.method} ${c.path}`)).toEqual([
      "post api/v1/admin/tenancy/invitations/i-1/resend",
      "delete api/v1/admin/tenancy/invitations/i-1",
    ]);
  });

  it("reads an invitation as pending unless the service says it expired", async () => {
    const list = http({
      data: [
        {
          id: "a",
          email: "a@x.test",
          role: "staff",
          state: "expired",
          expires_at: "2026-11-01T00:00:00Z",
        },
        { id: "b", email: "b@x.test", role: "staff", expires_at: "2026-12-01T00:00:00Z" },
      ],
    });
    const rows = await logiaPeople.invitations(list.client, "expired");
    expect(list.calls[0].options?.searchParams).toMatchObject({ "filter[state]": "expired" });
    expect(rows.map((r) => r.state)).toEqual(["expired", "pending"]);
    expect(rows[1].invitedBy).toBeNull();
  });

  it("reads a link's preview without sending anything but the token in the path", async () => {
    const { client, calls } = http({
      data: {
        store: { name: "Toko Maju", slug: "maju" },
        role: "staff",
        email: "sam@example.test",
        invited_by: { name: "Alex" },
        expires_at: "2026-12-01T08:00:00Z",
        account_exists: true,
        signed_in_matches: false,
      },
    });
    const preview = await logiaPeople.preview(client, "tok123");
    expect(calls[0]).toMatchObject({ method: "get", path: "api/v1/auth/invitations/tok123" });
    expect(preview).toEqual({
      store: { name: "Toko Maju", slug: "maju" },
      role: "staff",
      email: "sam@example.test",
      inviterName: "Alex",
      expiresAt: "2026-12-01T08:00:00Z",
      accountExists: true,
      signedInMatches: false,
    });
  });

  it("sends each accept case's own body and reads 201 as the account's creation", async () => {
    const answer = {
      data: {
        user: { id: "u-9", name: "Sam", email: "sam@example.test" },
        token: "abc",
        store: { id: "s", slug: "maju" },
      },
    };
    const made = http(answer, 201);
    const created = await logiaPeople.accept(made.client, "tok", {
      name: "Sam",
      password: "rahasia-12345",
      passwordConfirmation: "rahasia-12345",
    });
    expect(made.calls[0].path).toBe("api/v1/auth/invitations/tok/accept");
    expect(made.calls[0].options?.json).toMatchObject({
      name: "Sam",
      password: "rahasia-12345",
      password_confirmation: "rahasia-12345",
    });
    expect(made.calls[0].options?.json).toEqual(
      expect.objectContaining({ device_name: expect.any(String) }),
    );
    expect(created).toMatchObject({ created: true, token: "abc" });

    const existing = http(answer, 200);
    const joined = await logiaPeople.accept(existing.client, "tok", { password: "x" });
    expect(Object.keys(existing.calls[0].options?.json as object).sort()).toEqual([
      "device_name",
      "password",
    ]);
    expect(joined.created).toBe(false);

    const signedIn = http({ data: { user: answer.data.user, store: answer.data.store } }, 200);
    const same = await logiaPeople.accept(signedIn.client, "tok", {});
    expect(signedIn.calls[0].options?.json).toEqual({});
    expect(same.token).toBeUndefined();
  });

  it("names the permissions each control is gated on, in Logia's own spelling", () => {
    expect(logiaPeople.permissions).toEqual({
      viewMembers: "tenancy.members.viewAny",
      changeMember: "tenancy.members.update",
      removeMember: "tenancy.members.delete",
      viewInvitations: "tenancy.invitations.viewAny",
      invite: "tenancy.invitations.create",
      revokeInvitation: "tenancy.invitations.delete",
      viewTransfers: "tenancy.ownership_transfers.viewAny",
      startTransfer: "tenancy.ownership_transfers.create",
      cancelTransfer: "tenancy.ownership_transfers.delete",
    });
  });

  describe("handing the workspace over", () => {
    const wireTransfer = {
      id: "t-1",
      state: "pending",
      from: { id: "u-1", name: "Alex", email: "alex@example.test" },
      to: { id: "u-2", name: null, email: "dewi@example.test" },
      expires_at: "2026-12-01T08:00:00Z",
    };

    it("starts a request with the member and only the proof that was given", async () => {
      const { client, calls } = http({ data: wireTransfer }, 201);
      const made = await logiaPeople.startTransfer(client, "m-2", { password: "pw" });
      expect(calls[0].method).toBe("post");
      expect(calls[0].path).toBe("api/v1/admin/tenancy/ownership-transfers");
      expect(calls[0].options?.json).toEqual({ member_id: "m-2", current_password: "pw" });
      expect(made).toEqual({
        id: "t-1",
        state: "pending",
        from: { id: "u-1", name: "Alex", email: "alex@example.test" },
        to: { id: "u-2", name: "dewi@example.test", email: "dewi@example.test" },
        expiresAt: "2026-12-01T08:00:00Z",
      });
    });

    it("sends a code or a recovery code in its own field, never an empty answer", async () => {
      const { client, calls } = http({ data: wireTransfer });
      await logiaPeople.acceptTransfer(client, "t-1", { code: "123456" });
      await logiaPeople.acceptTransfer(client, "t-1", { recoveryCode: "abcd-1234" });
      await logiaPeople.acceptTransfer(client, "t-1", { password: "" });
      expect(calls[0].path).toBe("api/v1/admin/tenancy/ownership-transfers/t-1/accept");
      expect(calls[0].options?.json).toEqual({ code: "123456" });
      expect(calls[1].options?.json).toEqual({ recovery_code: "abcd-1234" });
      expect(calls[2].options?.json).toEqual({});
    });

    it("sends what the product asked for beside the proof as extra", async () => {
      const { client, calls } = http({ data: wireTransfer });
      await logiaPeople.acceptTransfer(client, "t-1", { password: "pw" }, { permission: "p-1" });
      expect(calls[0].options?.json).toEqual({
        current_password: "pw",
        extra: { permission: "p-1" },
      });
    });

    it("reads the open requests, the ones for the caller and withdraws one", async () => {
      const list = http({ data: [wireTransfer] });
      expect(await logiaPeople.transfers(list.client)).toHaveLength(1);
      expect(await logiaPeople.incomingTransfers(list.client)).toHaveLength(1);
      const one = http({ data: { ...wireTransfer, state: "cancelled" } });
      expect((await logiaPeople.cancelTransfer(one.client, "t-1")).state).toBe("cancelled");
      const calls = [...list.calls, ...one.calls];
      expect(calls.map((c) => `${c.method} ${c.path}`)).toEqual([
        "get api/v1/admin/tenancy/ownership-transfers",
        "get api/v1/admin/tenancy/ownership-transfers/mine",
        "post api/v1/admin/tenancy/ownership-transfers/t-1/cancel",
      ]);
    });
  });
});
