import {
  createRootRoute,
  createRoute,
  createRouter,
  type RouterHistory,
  redirect,
} from "@tanstack/react-router";
import { AppLayout } from "@/components/AppLayout";
import { NeedsYou } from "./NeedsYou";
import { NotBuilt } from "./NotBuilt";
import { OneRun } from "./OneRun";

/** Where the program serves the page; the development server uses the same. */
export const BASE_PATH = "/app";

export function buildRouter(history?: RouterHistory) {
  const root = createRootRoute({ component: AppLayout });
  const page = (path: string, component: () => React.ReactNode) =>
    createRoute({ getParentRoute: () => root, path, component });
  const routes = [
    page("/", NeedsYou),
    page("/now", () => <NotBuilt title="Factory now" />),
    page("/work", () => <NotBuilt title="Work" />),
    page("/run", OneRun),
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
