# Risk register

One line per change that touches sign-in, permissions, money, order or payment state, data erasure or privacy, or a
contract other modules use. The weekly full run checks the open lines first and clears them.

| Date | What changed | Proven by |
|---|---|---|
| 2027-01-02 | A product can supply its own session (`setSuppliedSession`): the skeleton then shows no sign-in page, reads no profile, refreshes no token and offers no Log out. Without a supplied session the sign-in flow is unchanged. | `src/auth/suppliedSession.test.tsx`, `src/components/shell/suppliedShell.test.tsx`, `src/components/shell/UserMenu.signout.test.tsx`; the full suite in the weekly run |
