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

export interface Said {
  code: string;
  sentence: string;
  /** Beside a money limit when some cost is not reported: which limit really stops the run. */
  binds?: string | null;
}

export interface Money {
  usd: number | null;
  calls_with_cost: number;
  calls_without_cost: number;
}

/** One way to decide. `command` is null for leaving it, or when it cannot be done now; `sentence` then says why. */
export interface Option {
  label: string;
  sentence: string;
  command: string | null;
  /** True only when the engine refuses this action now. The sentence gives the reason. */
  refused: boolean;
  recommended?: boolean;
  reason?: string | null;
}

export interface Who {
  role: string | null;
  name: string | null;
}

export interface NewWork {
  paused: boolean;
  code: string;
  sentence: string;
}

/** A run that has failed at the same step twice or more. Null means not known to be stuck. */
export interface Stuck {
  sentence: string;
  /** When the first of those failures happened. */
  since: string | null;
  tries: number | null;
  cost: Money | null;
}

/** One thing that waits for a person. The run fields are set only when it is about a run. */
export interface InboxItem {
  kind: string;
  source: { code: string; label: string };
  workspace?: string | null;
  project: string | null;
  title: string | null;
  question: string;
  who: Who | null;
  deadline: string | null;
  blocks: string | null;
  options: Option[];
  /** Why there are no options, when the list is empty. */
  options_note?: string | null;
  run_id?: number;
  tracker?: string;
  issue?: number;
  decision?: Said;
  risk?: "high" | "medium" | "low" | null;
  waiting_since?: string | null;
}

export interface Group {
  items: InboxItem[];
  total: number;
}

export interface Decisions {
  new_work: NewWork | null;
  other_work: { sentence: string } | null;
  groups: { blocking: Group; suggestions: Group };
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
