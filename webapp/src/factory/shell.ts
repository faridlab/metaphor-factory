import {
  IconActivity,
  IconBriefcase,
  IconBook,
  IconBuildingFactory2,
  IconChecklist,
  IconCoin,
  IconInbox,
  IconKey,
  IconLayoutKanban,
  IconMailbox,
  IconRocket,
  IconServer,
  IconUsers,
} from "@tabler/icons-react";
import { createElement } from "react";
import { setSuppliedSession } from "@/auth/suppliedSession";
import { type MenuDefinition, setMenu } from "@/menu";
import { countLabel, setMenuCounts, setMenuCountText } from "@/shell/counts";
import { setLayout } from "@/shell/layout";
import { setHomeEntry, setProductMark } from "@/shell/mark";
import { setInboxChoice, setLanguageChoice, setLogoutChoice } from "@/shell/menus";
import { MenuNote, useDecisions, useNow, useWork } from "./common";
import "./menu.module.css";
import { openRuns } from "./workData";

/**
 * The menu. "Needs you" is the home screen; it is listed as a screen of the app, because only a screen's row can
 * carry a count. One run has no entry: it is reached by the links to a run. Each address is one segment below
 * `/app/`: the built page names its files relative to itself, so a deeper address would look for them in the wrong
 * folder.
 */
export const MENU: MenuDefinition = {
  apps: [
    {
      id: "factory",
      name: "Factory",
      icon: IconBuildingFactory2,
      sections: [
        {
          label: "Factory",
          items: [
            { key: "needs-you", label: "Needs you", to: "/", icon: IconInbox },
            { key: "intake", label: "Intake", to: "/intake", icon: IconMailbox },
            { key: "now", label: "Factory now", to: "/now", icon: IconActivity },
            { key: "work", label: "Work", to: "/work", icon: IconLayoutKanban },
          ],
        },
        {
          label: "Ship",
          items: [
            { key: "production", label: "Production", to: "/production", icon: IconServer },
            { key: "releases", label: "Releases", to: "/releases", icon: IconRocket },
          ],
        },
        {
          label: "Improve",
          items: [
            { key: "cost", label: "Cost", to: "/cost", icon: IconCoin },
            { key: "knowledge", label: "Knowledge", to: "/knowledge", icon: IconBook },
            { key: "quality", label: "Quality", to: "/quality", icon: IconChecklist },
            { key: "cost", label: "Cost", to: "/cost", icon: IconCoin },
          ],
        },
        {
          label: "Set up",
          items: [
            { key: "workspaces", label: "Workspaces", to: "/workspaces", icon: IconBriefcase },
            { key: "team", label: "Team and rules", to: "/team", icon: IconUsers },
            { key: "team", label: "Team and rules", to: "/team", icon: IconUsers },
            { key: "tools", label: "Tools and access", to: "/tools", icon: IconKey },
          ],
        },
      ],
    },
  ],
};

/** Fill the shared shell's extension points. Called once, before the first render. */
export function setUpShell(): void {
  // The program has signed the person in before the page loads and refuses what they may not see, so the page has no
  // sign-in of its own. The person's name and role arrive later, with the data, and the session is read only once at
  // startup: the shell shows them as not known.
  setSuppliedSession({ permissions: ["*"] });
  setLogoutChoice(false);
  setInboxChoice(false);
  setMenu(MENU);
  // The sidebar lists every screen whatever the address, so the menu's pages are always in sight. `menu.module.css`
  // narrows it and leaves out the parts of the frame this page has no use for.
  setLayout("rail-full");
  setHomeEntry({ label: "Needs you", hidden: true });
  // The numbers come from what the pages themselves read; an answer without one leaves the entry bare.
  setMenuCounts({
    "needs-you": () => useDecisions().data?.data.groups?.blocking.total,
    now: () => useNow().data?.data.summary?.moving ?? undefined,
    work: () => {
      const stages = useWork(null, null).data?.data.stages;
      return stages && openRuns(stages);
    },
  });
  setMenuCountText({
    "needs-you": (n) =>
      createElement(MenuNote, { shown: countLabel(n), said: `${n} waiting`, pill: true }),
    now: (n) => createElement(MenuNote, { shown: `${n} running` }),
    work: (n) => createElement(MenuNote, { shown: countLabel(n), said: `${n} open` }),
  });
  // The menu's one group has no heading to press, so a group folded away earlier must not stay folded.
  localStorage.removeItem("bb.sidebar.groupsCollapsed");
  setProductMark({ label: "Factory" });
  setLanguageChoice(false);
}
