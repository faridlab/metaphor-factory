import { APP_NAME } from "@/lib/config";
import type {
  AcceptInput,
  AcceptResult,
  InvitationPreview,
  InvitationState,
  MemberChangeEffects,
  OwnershipTransfer,
  PeopleAdapter,
  PeopleInvitation,
  PeopleMember,
  PeopleProof,
  PeopleSeats,
} from "./types";

/**
 * Logia's team API: `admin/tenancy/{members,roles,invitations}` for the people already on the workspace and
 * `auth/invitations/{token}` for the invited person, who is not signed in yet.
 *
 * Every answer is `{ data, meta? }` with snake_case fields; this file is the one place that knows that, so the
 * screens read the camelCase shapes of `types.ts`. A refusal is a Problem Details body whose `code` the client
 * keeps on the `ApiError` (`role_not_grantable`, `invitation_expired`, `limit_reached`, ...).
 */

const ADMIN = "api/v1/admin/tenancy";
const AUTH = "api/v1/auth/invitations";

interface WireMember {
  id: string;
  user: { id: string; name?: string | null; email: string };
  role?: string | null;
  is_owner?: boolean;
  status?: string;
  joined_at?: string | null;
  last_login_at?: string | null;
  invited_by?: { id: string; name?: string | null } | null;
  two_factor?: boolean | null;
}

interface WireInvitation {
  id: string;
  email: string;
  role: string;
  state?: string;
  invited_by?: { id: string; name?: string | null } | null;
  sent_at?: string | null;
  expires_at: string;
}

interface WireParty {
  id: string;
  name?: string | null;
  email: string;
}

interface WireTransfer {
  id: string;
  state: string;
  from: WireParty;
  to: WireParty;
  expires_at: string;
}

interface WirePreview {
  store?: { name?: string; slug?: string };
  role: string;
  email: string;
  invited_by?: { name?: string | null } | null;
  expires_at: string;
  account_exists?: boolean;
  signed_in_matches?: boolean;
}

const person = (p: { id: string; name?: string | null } | null | undefined) =>
  p ? { id: p.id, name: p.name ?? "" } : null;

export function memberOf(m: WireMember): PeopleMember {
  return {
    id: m.id,
    userId: m.user.id,
    name: m.user.name || m.user.email,
    email: m.user.email,
    role: m.role ?? null,
    isOwner: m.is_owner === true,
    status: m.status ?? "active",
    joinedAt: m.joined_at ?? null,
    lastLoginAt: m.last_login_at ?? null,
    invitedBy: person(m.invited_by),
    twoFactor: typeof m.two_factor === "boolean" ? m.two_factor : null,
  };
}

export function invitationOf(i: WireInvitation): PeopleInvitation {
  return {
    id: i.id,
    email: i.email,
    role: i.role,
    state: i.state === "expired" ? "expired" : "pending",
    invitedBy: person(i.invited_by),
    sentAt: i.sent_at ?? null,
    expiresAt: i.expires_at,
  };
}

const STATES = ["pending", "accepted", "cancelled", "expired"] as const;

const partyOf = (p: WireParty) => ({ id: p.id, name: p.name || p.email, email: p.email });

export function transferOf(t: WireTransfer): OwnershipTransfer {
  const state = (STATES as readonly string[]).includes(t.state)
    ? (t.state as OwnershipTransfer["state"])
    : "pending";
  return { id: t.id, state, from: partyOf(t.from), to: partyOf(t.to), expiresAt: t.expires_at };
}

/** The proof in the wire's spelling: only what was given, so an empty field is not sent as an answer. */
export function proofBody(proof: PeopleProof): Record<string, string> {
  const body: Record<string, string> = {};
  if (proof.password) body.current_password = proof.password;
  if (proof.code) body.code = proof.code;
  if (proof.recoveryCode) body.recovery_code = proof.recoveryCode;
  return body;
}

function seatsOf(raw: Record<string, unknown> | undefined): PeopleSeats | null {
  if (!raw || typeof raw.used !== "number") return null;
  const num = (v: unknown): number | null => (typeof v === "number" ? v : null);
  return {
    limit: num(raw.limit),
    used: raw.used,
    members: num(raw.members) ?? raw.used,
    pending: num(raw.pending) ?? 0,
    remaining: num(raw.remaining),
  };
}

interface WireEffects {
  withdrawn_invitations?: number;
}

function effectsOf(wire: WireEffects | undefined): MemberChangeEffects {
  return wire?.withdrawn_invitations === undefined
    ? {}
    : { withdrawnInvitations: wire.withdrawn_invitations };
}

export const logiaPeople: Required<PeopleAdapter> = {
  name: "logia",
  permissions: {
    viewMembers: "tenancy.members.viewAny",
    changeMember: "tenancy.members.update",
    removeMember: "tenancy.members.delete",
    viewInvitations: "tenancy.invitations.viewAny",
    invite: "tenancy.invitations.create",
    revokeInvitation: "tenancy.invitations.delete",
    viewTransfers: "tenancy.ownership_transfers.viewAny",
    startTransfer: "tenancy.ownership_transfers.create",
    cancelTransfer: "tenancy.ownership_transfers.delete",
  },

  async members(http, query = {}) {
    const searchParams: Record<string, string | number> = {
      "filter[status]": query.status ?? "active",
      "page[number]": query.page ?? 1,
      "page[size]": 100,
    };
    if (query.search) searchParams["filter[search]"] = query.search;
    const res = await http.get(`${ADMIN}/members`, { searchParams }).json<{
      data: WireMember[];
      meta?: Record<string, unknown> & {
        seats?: Record<string, unknown>;
        grantable_roles?: string[];
        manageable_roles?: string[];
      };
    }>();
    return {
      members: res.data.map(memberOf),
      seats: seatsOf(res.meta?.seats),
      grantableRoles: Array.isArray(res.meta?.grantable_roles) ? res.meta.grantable_roles : [],
      ...(Array.isArray(res.meta?.manageable_roles)
        ? { manageableRoles: res.meta.manageable_roles }
        : {}),
      total: typeof res.meta?.total === "number" ? res.meta.total : res.data.length,
    };
  },

  async roles(http) {
    const res = await http
      .get(`${ADMIN}/roles`)
      .json<{ data: { key: string; grantable?: boolean }[] }>();
    return res.data.map((r) => ({ key: r.key, grantable: r.grantable === true }));
  },

  async changeRole(http, memberId, role) {
    const res = await http
      .patch(`${ADMIN}/members/${encodeURIComponent(memberId)}`, { json: { role } })
      .json<{ data: WireMember; meta?: WireEffects }>();
    return { ...memberOf(res.data), ...effectsOf(res.meta) };
  },

  async remove(http, memberId) {
    const res = await http.delete(`${ADMIN}/members/${encodeURIComponent(memberId)}`);
    // A service from before invitations went with their sender answers 204 without a body.
    if (res.status === 204) return {};
    return effectsOf(((await res.json()) as { data?: WireEffects }).data);
  },

  async leave(http) {
    await http.delete(`${ADMIN}/members/me`);
  },

  async invitations(http, state?: InvitationState) {
    const searchParams: Record<string, string | number> = { "page[size]": 100 };
    if (state) searchParams["filter[state]"] = state;
    const res = await http
      .get(`${ADMIN}/invitations`, { searchParams })
      .json<{ data: WireInvitation[] }>();
    return res.data.map(invitationOf);
  },

  async invite(http, { email, role }) {
    const res = await http
      .post(`${ADMIN}/invitations`, {
        json: { email, role },
        // A double tap must not send two mails: one key per intent.
        headers: { "Idempotency-Key": crypto.randomUUID() },
      })
      .json<{ data: WireInvitation }>();
    return invitationOf(res.data);
  },

  async resend(http, invitationId) {
    const res = await http
      .post(`${ADMIN}/invitations/${encodeURIComponent(invitationId)}/resend`)
      .json<{ data: WireInvitation }>();
    return invitationOf(res.data);
  },

  async revoke(http, invitationId) {
    await http.delete(`${ADMIN}/invitations/${encodeURIComponent(invitationId)}`);
  },

  async transfers(http) {
    const res = await http
      .get(`${ADMIN}/ownership-transfers`, {
        searchParams: { "page[size]": 20 },
      })
      .json<{ data: WireTransfer[] }>();
    return res.data.map(transferOf);
  },

  async incomingTransfers(http) {
    const res = await http
      .get(`${ADMIN}/ownership-transfers/mine`)
      .json<{ data: WireTransfer[] }>();
    return res.data.map(transferOf);
  },

  async startTransfer(http, memberId, proof) {
    const res = await http
      .post(`${ADMIN}/ownership-transfers`, {
        json: { member_id: memberId, ...proofBody(proof) },
      })
      .json<{ data: WireTransfer }>();
    return transferOf(res.data);
  },

  async acceptTransfer(http, transferId, proof, extra) {
    const res = await http
      .post(`${ADMIN}/ownership-transfers/${encodeURIComponent(transferId)}/accept`, {
        json: { ...proofBody(proof), ...(extra ? { extra } : {}) },
      })
      .json<{ data: WireTransfer }>();
    return transferOf(res.data);
  },

  async cancelTransfer(http, transferId) {
    const res = await http
      .post(`${ADMIN}/ownership-transfers/${encodeURIComponent(transferId)}/cancel`)
      .json<{ data: WireTransfer }>();
    return transferOf(res.data);
  },

  async preview(http, token): Promise<InvitationPreview> {
    const res = await http
      .get(`${AUTH}/${encodeURIComponent(token)}`)
      .json<{ data: WirePreview }>();
    const d = res.data;
    return {
      store: { name: d.store?.name ?? "", ...(d.store?.slug ? { slug: d.store.slug } : {}) },
      role: d.role,
      email: d.email,
      inviterName: d.invited_by?.name ?? null,
      expiresAt: d.expires_at,
      accountExists: d.account_exists === true,
      signedInMatches: d.signed_in_matches === true,
    };
  },

  async accept(http, token, input: AcceptInput): Promise<AcceptResult> {
    const json: Record<string, string> = {};
    if (input.name !== undefined) json.name = input.name;
    if (input.password !== undefined) {
      json.password = input.password;
      json.device_name = input.deviceName ?? `${APP_NAME} web`;
    }
    if (input.passwordConfirmation !== undefined) {
      json.password_confirmation = input.passwordConfirmation;
    }
    // The service answers 201 when the acceptance made the account and 200 otherwise, so the status is read.
    const res = await http.post(`${AUTH}/${encodeURIComponent(token)}/accept`, { json });
    const d = (
      (await res.json()) as {
        data: {
          user: { id: string; name?: string | null; email: string };
          token?: string;
          store?: { id: string; slug: string; name?: string };
        };
      }
    ).data;
    return {
      user: { id: d.user.id, name: d.user.name ?? d.user.email, email: d.user.email },
      ...(d.token ? { token: d.token } : {}),
      ...(d.store ? { store: d.store } : {}),
      created: res.status === 201,
    };
  },
};
