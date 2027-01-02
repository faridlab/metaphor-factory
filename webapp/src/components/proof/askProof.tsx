import { Alert, Button, Group, Stack, Text } from "@mantine/core";
import { modals } from "@mantine/modals";
import { type FormEvent, useState } from "react";
import type { PeopleProof } from "@/lib/api/adapters/types";
import { toApiError } from "@/lib/api/client";
import { useT } from "@/lib/i18n";
import { emptyProof, ProofField, type ProofState, proofOf, proofReady } from "./ProofField";

/**
 * The kind of proof a refusal asks for, when it means "this act needs the person's password or code, and none was
 * sent (or it was wrong)"; null for any other refusal.
 */
export function proofModeOf(error: unknown): ProofState["mode"] | null {
  const code = toApiError(error).code;
  if (code === "current_password_invalid") return "password";
  return code === "two_factor_invalid" ? "code" : null;
}

/** Whether a refusal asks the person to prove it is them. */
export function asksForProof(error: unknown): boolean {
  return proofModeOf(error) !== null;
}

function ProofPrompt({
  body,
  wrong,
  mode,
  onSubmit,
  onCancel,
}: {
  body: string;
  /** The last try was refused: say so under the field. */
  wrong: boolean;
  /** The kind of proof the service asked for, when it said. */
  mode?: ProofState["mode"];
  onSubmit: (proof: PeopleProof) => void;
  onCancel: () => void;
}) {
  const t = useT();
  const [proof, setProof] = useState<ProofState>(() => emptyProof(mode ?? "password"));
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (proofReady(proof)) onSubmit(proofOf(proof));
  };
  return (
    <form onSubmit={submit} noValidate data-proof-prompt>
      <Stack gap={16}>
        <Text size="sm">{body}</Text>
        {wrong ? (
          <Alert color="red" role="alert">
            {proof.mode === "password"
              ? t("people.error.current_password_invalid")
              : t("people.error.two_factor_invalid")}
          </Alert>
        ) : null}
        <ProofField value={proof} onChange={setProof} only={mode} autoFocus />
        <Group justify="flex-end" gap={8}>
          <Button variant="subtle" color="gray" onClick={onCancel}>
            {t("common.cancel")}
          </Button>
          <Button type="submit" disabled={!proofReady(proof)}>
            {t("people.proof.confirm")}
          </Button>
        </Group>
      </Stack>
    </form>
  );
}

/**
 * Asks the person for their password (or an authenticator code) in a dialog and resolves with it; resolves null
 * when they close it. Needs the app's `ModalsProvider`.
 */
export function askProof(opts: {
  title: string;
  body: string;
  wrong?: boolean;
  mode?: ProofState["mode"];
}): Promise<PeopleProof | null> {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (value: PeopleProof | null) => {
      if (settled) return;
      settled = true;
      resolve(value);
    };
    const id = modals.open({
      title: opts.title,
      onClose: () => finish(null),
      children: (
        <ProofPrompt
          body={opts.body}
          wrong={opts.wrong === true}
          mode={opts.mode}
          onSubmit={(proof) => {
            finish(proof);
            modals.close(id);
          }}
          onCancel={() => modals.close(id)}
        />
      ),
    });
  });
}

/**
 * Runs a write that may need the person's proof. `send` is called first without it; when the service refuses with
 * `current_password_invalid` or `two_factor_invalid` (it asks for proof beside the values), the person is asked in a
 * dialog for the kind that refusal names and `send` is called again with what they typed, until it is accepted, refused for another reason, or they
 * close the dialog (then the first refusal is thrown). Where the service asks for no proof, `send` runs once.
 */
export async function withProof<T>(
  send: (proof?: PeopleProof) => Promise<T>,
  prompt: { title: string; body: string },
): Promise<T> {
  let proof: PeopleProof | undefined;
  let refused: unknown;
  for (;;) {
    try {
      return await send(proof);
    } catch (error) {
      const mode = proofModeOf(error);
      if (mode === null) throw error;
      const first = refused === undefined;
      refused ??= error;
      const next = await askProof({ ...prompt, wrong: !first, mode });
      if (next === null) throw refused;
      proof = next;
    }
  }
}
