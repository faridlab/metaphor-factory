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
import { Knowledge } from "./Knowledge";
import { Intake } from "./Intake";
import { NeedsYou } from "./NeedsYou";
import { OneRun } from "./OneRun";
import { Production } from "./Production";
import { Quality } from "./Quality";
import { Releases } from "./Releases";
import { Team } from "./Team";
import { Tools } from "./Tools";
import { Work } from "./Work";
import { Workspaces } from "./Workspaces";

/** The folder the page was opened from: the program puts an unguessable prefix in front of it. */
export function servedFrom(page: string): string {
  return new URL(".", page).pathname.replace(/\/$/, "");
}

export function buildRouter(history?: RouterHistory, basepath = "/app") {
  const root = createRootRoute({ component: AppLayout });
  const page = (path: string, component: () => React.ReactNode) =>
    createRoute({ getParentRoute: () => root, path, component });
  const routes = [
    page("/", NeedsYou),
    page("/intake", Intake),
    page("/now", FactoryNow),
    page("/work", Work),
    page("/run", OneRun),
    page("/cost", Cost),
    page("/knowledge", Knowledge),
    page("/releases", Releases),
    page("/team", Team),
    page("/workspaces", Workspaces),
    page("/tools", Tools),
    page("/production", Production),
    page("/quality", Quality),
    // The rail's button for the app leads here.
    createRoute({
      getParentRoute: () => root,
      path: "/factory",
      beforeLoad: () => {
        throw redirect({ to: "/" });
      },
    }),
  ];
  return createRouter({ routeTree: root.addChildren(routes), basepath, history });
}
