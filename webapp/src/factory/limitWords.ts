/** The words for a limit: what it allows, what it counts, how close it is and what it leaves out. */
import { dollars, durationText, NOT_KNOWN, runNumbers } from "./common";
import type { Limit } from "./spend.types";

export const amount = (metric: Limit["metric"], value: number): string => {
  switch (metric) {
    case "cost_usd":
      return dollars(value);
    case "wall_seconds":
      return `${durationText(value)} of provider time`;
    case "attempts":
      return `${value.toLocaleString("en-US")} calls`;
    case "sessions":
      return `${value} calls at the same time`;
    case "tokens":
      return `${value.toLocaleString("en-US")} tokens`;
  }
};

const EACH = { run: "per run", issue: "per issue", project: "per project", day: "per day" };

export function limitName(limit: Limit): string {
  const for_ = limit.provider ? `, ${limit.provider} only` : "";
  return `${amount(limit.metric, limit.limit)} ${EACH[limit.scope]}${for_}`;
}

const OVER = {
  run: "all calls of one run, retries and reviews included",
  issue: "all runs of one tracker issue",
  project: "all runs of one project",
  day: "all projects, from midnight to midnight on the runner",
};

const COUNTED = {
  cost_usd: "Costs the providers report",
  wall_seconds: "Time the calls take, each parallel call on its own",
  attempts: "Calls started",
  sessions: "Calls running at once",
  tokens: "Input and output tokens the providers report",
};

export const counts = (limit: Limit) => `${COUNTED[limit.metric]}, over ${OVER[limit.scope]}.`;

export function closeness(limit: Limit): string {
  const whose = limit.run ? `${runNumbers(limit.run)}: ` : "";
  if (limit.used === null) {
    return limit.scope === "day" ? `Used: ${NOT_KNOWN}.` : `How close any one is: ${NOT_KNOWN}.`;
  }
  const money = limit.metric === "cost_usd";
  const least = limit.complete ? "" : "at least ";
  const used = money ? dollars(limit.used) : amount(limit.metric, limit.used);
  const known = money && !limit.complete ? " known" : "";
  const lead = limit.run || limit.complete ? least : "At least ";
  const first = `${whose}${lead}${used}${known} used of ${amount(limit.metric, limit.limit)}`;
  if (limit.reached) return `${first}. Reached.`;
  const left = Math.max(0, limit.limit - limit.used);
  const most = limit.complete ? "" : "at most ";
  return `${first}; ${most}${money ? dollars(left) : amount(limit.metric, left)} left.`;
}

/** What still stops work whose price no provider reports. A money limit never does. */
export function stillBinds(limits: Limit[]): string {
  const others = limits
    .filter((limit) => limit.metric !== "cost_usd")
    .map((limit) => {
      const used =
        limit.scope === "day" && limit.used !== null && limit.metric !== "wall_seconds"
          ? ` (${limit.used.toLocaleString("en-US")} used)`
          : "";
      const only = limit.metric === "tokens" ? ", for calls that report tokens" : "";
      return `${limitName(limit)}${used}${only}`;
    });
  const always = "each call's timeout and the number of tries the run's policy allows";
  return others.length
    ? `What still stops that work: ${others.join("; ")}; and ${always}.`
    : `No other limit is set. What still stops that work: only ${always}.`;
}
