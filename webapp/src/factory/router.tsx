import {
  createRootRoute,
  createRoute,
  createRouter,
  type RouterHistory,
  redirect,
} from "@tanstack/react-router";
import { AppLayout } from "@/components/AppLayout";
import { FactoryNow } from "./FactoryNow";
import { NeedsYou } from "./NeedsYou";
import { NotBuilt } from "./NotBuilt";

/** Where the program serves the page; the development server uses the same. */
export const BASE_PATH = "/app";

export function buildRouter(history?: RouterHistory) {
  const root = createRootRoute({ component: AppLayout });
  const page = (path: string, component: () => React.ReactNode) =>
    createRoute({ getParentRoute: () => root, path, component });
  const routes = [
    page("/", NeedsYou),
    page("/now", FactoryNow),
    page("/work", () => <NotBuilt title="Work" />),
    page("/run", () => <NotBuilt title="One run" />),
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
