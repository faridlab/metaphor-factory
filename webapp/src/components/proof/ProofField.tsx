import { PasswordInput, Stack, UnstyledButton } from "@mantine/core";
import {
  NO_SECOND_FACTOR,
  SecondFactorField,
  secondFactorReady,
} from "@/features/auth/SecondFactorField";
import type { PeopleProof, SignInAnswer } from "@/lib/api/adapters/types";
import { useT } from "@/lib/i18n";

/** How the person proves it is them: the account's password, or a code from the authenticator app. */
export type ProofState =
  | { mode: "password"; password: string }
  | { mode: "code"; answer: SignInAnswer };

export const NO_PROOF: ProofState = { mode: "password", password: "" };

/** Nothing typed yet, on the given kind of proof. */
export function emptyProof(mode: ProofState["mode"]): ProofState {
  return mode === "password" ? NO_PROOF : { mode, answer: NO_SECOND_FACTOR };
}

/** Whether the proof is filled in enough to send. */
export function proofReady(state: ProofState): boolean {
  return state.mode === "password" ? state.password.length > 0 : secondFactorReady(state.answer);
}

/** The proof in the shape the team API takes. */
export function proofOf(state: ProofState): PeopleProof {
  if (state.mode === "password") return { password: state.password };
  return "recoveryCode" in state.answer
    ? { recoveryCode: state.answer.recoveryCode.trim() }
    : { code: state.answer.code };
}

/**
 * The step before a sensitive act: the current password, or, behind a switch, a code from the authenticator app
 * (a recovery code works too). Controlled by `value`, whose `mode` says which one is showing. `error` is drawn
 * under the field. A service takes one kind from an account: a code with two-factor on, the password otherwise.
 * Name it in `only`, when known, and the switch is left out while the field already shows that kind.
 */
export function ProofField({
  value,
  onChange,
  error,
  autoFocus,
  only,
}: {
  value: ProofState;
  onChange: (next: ProofState) => void;
  error?: string | null;
  autoFocus?: boolean;
  only?: ProofState["mode"] | null;
}) {
  const t = useT();
  return (
    <Stack gap={8} data-proof={value.mode}>
      {value.mode === "password" ? (
        <PasswordInput
          label={t("people.proof.password")}
          description={t("people.proof.passwordHint")}
          value={value.password}
          onChange={(e) => onChange({ mode: "password", password: e.currentTarget.value })}
          autoComplete="current-password"
          autoFocus={autoFocus}
          error={error ?? undefined}
        />
      ) : (
        <SecondFactorField
          value={value.answer}
          onChange={(answer) => onChange({ mode: "code", answer })}
          error={error ?? undefined}
          autoFocus={autoFocus}
        />
      )}
      {only === value.mode ? null : (
        <UnstyledButton
          type="button"
          fz="sm"
          c="var(--bb-accent)"
          style={{ alignSelf: "flex-start" }}
          onClick={() => onChange(emptyProof(value.mode === "password" ? "code" : "password"))}
        >
          {value.mode === "password" ? t("people.proof.useCode") : t("people.proof.usePassword")}
        </UnstyledButton>
      )}
    </Stack>
  );
}
