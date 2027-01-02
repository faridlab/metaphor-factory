import { createMemoryHistory } from "@tanstack/react-router";
import { expect, it } from "vitest";
import { buildRouter, servedFrom } from "./router";

it("finds its folder from any page, with or without a prefix", () => {
  const at = (path: string) => servedFrom(`http://127.0.0.1:7420${path}`);
  expect(at("/console-0a1b/app/")).toBe("/console-0a1b/app");
  expect(at("/console-0a1b/app/run?id=4#top")).toBe("/console-0a1b/app");
  expect(at("/app/now")).toBe("/app");
});

it.each(["", "now", "work", "run?id=4"])("opens /%s below the prefix", async (page) => {
  const base = "/console-0a1b/app";
  const history = createMemoryHistory({ initialEntries: [`${base}/${page}`] });
  const router = buildRouter(history, base);
  await router.load();
  expect(router.state.matches.at(-1)?.routeId).toBe(`/${page.split("?")[0]}`);
  expect(router.buildLocation({ to: "/work" } as never).publicHref).toBe(`${base}/work`);
});
