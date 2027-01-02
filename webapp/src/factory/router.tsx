import {
  createRootRoute,
  createRoute,
  createRouter,
  type RouterHistory,
  redirect,
} from "@tanstack/react-router";
import { AppLayout } from "@/components/AppLayout";
import { Cost } from "./Cost";
import { FactoryNow } from "./FactoryNow";
import { NeedsYou } from "./NeedsYou";
import { OneRun } from "./OneRun";
import { Production } from "./Production";
import { Releases } from "./Releases";
import { Team } from "./Team";
import { Work } from "./Work";

/** Where the program serves the page; the development server uses the same. */
export const BASE_PATH = "/app";

export function buildRouter(history?: RouterHistory) {
  const root = createRootRoute({ component: AppLayout });
  const page = (path: string, component: () => React.ReactNode) =>
    createRoute({ getParentRoute: () => root, path, component });
  const routes = [
    page("/", NeedsYou),
    page("/now", FactoryNow),
    page("/work", Work),
    page("/run", OneRun),
    page("/cost", Cost),
    page("/releases", Releases),
    page("/team", Team),
    page("/production", Production),
    // The rail's button for the app leads here.
    createRoute({
      getParentRoute: () => root,
      path: "/factory",
      beforeLoad: () => {
        throw redirect({ to: "/" });
      },
    }),
  ];
  return createRouter({ routeTree: root.addChildren(routes), basepath: BASE_PATH, history });
}
