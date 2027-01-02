import {
  IconActivity,
  IconBuildingFactory2,
  IconLayoutKanban,
  IconRoute,
} from "@tabler/icons-react";
import { type MenuDefinition, setMenu } from "@/menu";
import { setLayout } from "@/shell/layout";
import { setHomeEntry, setProductMark } from "@/shell/mark";
import { setLanguageChoice } from "@/shell/menus";

/**
 * The menu. "Needs you" is the home screen, which the shell lists above every app; the other screens of the
 * first release are listed under "Factory". Each address is one segment below `/app/`: the built page names its
 * files relative to itself, so a deeper address would look for them in the wrong folder.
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
            { key: "now", label: "Factory now", to: "/now", icon: IconActivity },
            { key: "work", label: "Work", to: "/work", icon: IconLayoutKanban },
            { key: "run", label: "One run", to: "/run", icon: IconRoute },
          ],
        },
      ],
    },
  ],
};

/** Fill the shared shell's extension points. Called once, before the first render. */
export function setUpShell(): void {
  setMenu(MENU);
  // The sidebar lists every screen whatever the address, so all four pages are always in sight.
  setLayout("rail-full");
  setHomeEntry({ label: "Needs you" });
  setProductMark({ label: "Factory" });
  setLanguageChoice(false);
}
