import type { ReactNode } from "react";
import { create } from "zustand";
import type { Person } from "./api";

/*
 * Stands in for `@/auth/AuthProvider` in the Factory's page (the alias is in `vite.factory.config.ts`). The
 * program decides who may load the page, so there is no sign-in here: the shared shell only needs to know who
 * is looking, which every answer of the program says.
 */

export const usePerson = create<Person>(() => ({ name: null, role: null }));

export function AuthProvider({ children }: { children: ReactNode }) {
  return children;
}

export function useAuth() {
  const { name, role } = usePerson();
  return {
    user: {
      id: "viewer",
      name: name ?? "Not known",
      email: "",
      role: role ?? "",
      roles: role ? [role] : [],
      locale: undefined,
      member: undefined,
    },
    status: "authenticated" as const,
    twoFactorRequired: false,
    twoFactorDueAt: null,
    // The page only reads, and the program refuses what a person may not see.
    can: () => true,
    runs: () => true,
    logout: async () => {},
  };
}
