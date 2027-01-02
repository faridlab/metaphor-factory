/** Reads the program's data addresses. Every answer has the same envelope, and unknown values are null. */

export interface Person {
  name: string | null;
  role: string | null;
}

export interface Answer<T> {
  /** When the program read its records, in UTC. */
  readAt: string;
  person: Person;
  data: T;
}

export interface Decision {
  run_id: number;
  tracker: string;
  issue: number;
  project: string | null;
  /** What is to be decided, as the program's short code. */
  decision: string;
  risk: "high" | "medium" | "low" | null;
  waiting_since: string | null;
  /** The decision as a sentence, when the program sends one. */
  sentence?: string | null;
  /** The command that shows the run in a terminal, when the program sends one. */
  command?: string | null;
}

export interface Decisions {
  decisions: Decision[];
}

type Envelope<T> =
  | { version: 1; read_at: string; person: Person; data: T }
  | { version: 1; error: { code: string; message: string } };

export class FactoryError extends Error {
  constructor(
    readonly code: string,
    message: string,
    readonly status: number,
  ) {
    super(message);
    this.name = "FactoryError";
  }
}

/**
 * The address of one kind of data, found from where the page itself is served: the data sits beside the page's
 * folder. So the page works at the root, under a prefix the program chooses, and behind the development proxy,
 * without knowing which.
 */
export function dataAddress(path: string, page: string = document.baseURI): string {
  return new URL(`../api/v1/${path}`, page).href;
}

export async function readFactory<T>(path: string, signal?: AbortSignal): Promise<Answer<T>> {
  let response: Response;
  try {
    response = await fetch(dataAddress(path), { signal, headers: { accept: "application/json" } });
  } catch (error) {
    if (signal?.aborted) throw error;
    throw new FactoryError("unreachable", "The Factory did not answer.", 0);
  }
  const unreadable = new FactoryError(
    "unreadable",
    `The Factory's answer could not be read (status ${response.status}).`,
    response.status,
  );
  const body = (await response.json().catch(() => null)) as Envelope<T> | null;
  if (body?.version !== 1) throw unreadable;
  if ("error" in body) {
    throw new FactoryError(body.error.code, body.error.message, response.status);
  }
  if (!response.ok || !("data" in body)) throw unreadable;
  return { readAt: body.read_at, person: body.person, data: body.data };
}
