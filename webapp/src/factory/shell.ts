import {
  IconActivity,
  IconBuildingFactory2,
  IconCoin,
  IconInbox,
  IconLayoutKanban,
  IconRocket,
  IconServer,
  IconUsers,
} from "@tabler/icons-react";
import { setSuppliedSession } from "@/auth/suppliedSession";
import { type MenuDefinition, setMenu } from "@/menu";
import { setMenuCounts } from "@/shell/counts";
import { setLayout } from "@/shell/layout";
import { setHomeEntry, setProductMark } from "@/shell/mark";
import { setInboxChoice, setLanguageChoice, setLogoutChoice } from "@/shell/menus";
import { useDecisions } from "./common";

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
            { key: "now", label: "Factory now", to: "/now", icon: IconActivity },
            { key: "work", label: "Work", to: "/work", icon: IconLayoutKanban },
          ],
        },
        {
          label: "Run it",
          items: [
            { key: "releases", label: "Releases", to: "/releases", icon: IconRocket },
            { key: "production", label: "Production", to: "/production", icon: IconServer },
          ],
        },
        {
          label: "Set up and limits",
          items: [
            { key: "team", label: "Team and rules", to: "/team", icon: IconUsers },
            { key: "cost", label: "Cost", to: "/cost", icon: IconCoin },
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
  // The sidebar lists every screen whatever the address, so the menu's pages are always in sight.
  setLayout("rail-full");
  setHomeEntry({ label: "Needs you", hidden: true });
  setMenuCounts({ "needs-you": () => useDecisions().data?.data.groups?.blocking.total });
  setProductMark({ label: "Factory" });
  setLanguageChoice(false);
}
