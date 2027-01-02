import { useMediaQuery } from "@mantine/hooks";
import { type ComponentProps, type ReactNode, useState } from "react";
import { BottomSheet } from "./BottomSheet";
import { Sheet } from "./Sheet";

/** Below this width a sheet rises from the foot of the screen instead of opening in the middle of it. */
export const SHEET_BELOW = 640;

/**
 * One panel for a small task (editing a row, choosing a record) that suits the screen: a bottom sheet on a phone,
 * a dialog in the middle of a wide screen. `footer` stays in reach at its foot either way. Closed, the content is
 * not mounted, so each opening starts fresh. The view is chosen when the sheet opens and kept until it closes: the
 * two panels are different parts, so changing one for the other under an open task (a window resized, a phone
 * turned) would mount its content anew and drop what was typed. `children` may be a function of the view, for what
 * differs by size (the first field takes focus only where it will not raise the keyboard).
 */
export function AdaptiveSheet({
  opened,
  onClose,
  title,
  footer,
  desktopSize = "md",
  children,
}: {
  opened: boolean;
  onClose: () => void;
  title: ReactNode;
  footer?: ReactNode;
  /** How wide the dialog is on a wide screen; the phone sheet always takes the full width. */
  desktopSize?: ComponentProps<typeof Sheet>["size"];
  children: ReactNode | ((view: { phone: boolean }) => ReactNode);
}) {
  // Read at once, not after the first paint: a sheet that is mounted open must know its screen from the start.
  const narrow =
    useMediaQuery(`(max-width: ${SHEET_BELOW - 1}px)`, false, {
      getInitialValueInEffect: false,
    }) ?? false;
  const [held, setHeld] = useState({ opened, phone: narrow });
  if (held.opened !== opened) setHeld({ opened, phone: narrow });
  const phone = opened && held.opened ? held.phone : narrow;
  const body = typeof children === "function" ? children({ phone }) : children;
  return phone ? (
    <BottomSheet opened={opened} onClose={onClose} title={title} footer={footer}>
      {body}
    </BottomSheet>
  ) : (
    <Sheet
      opened={opened}
      onClose={onClose}
      title={title}
      size={desktopSize}
      centered
      footer={footer}
    >
      {body}
    </Sheet>
  );
}
