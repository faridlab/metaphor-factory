import { MantineProvider } from "@mantine/core";
import { type ReactNode, useEffect } from "react";
import { CSP_NONCE } from "@/lib/cspNonce";
import { returnFocusFromDialogs } from "@/lib/dialogFocus";
import { useResolvedScheme } from "@/lib/useResolvedScheme";
import { cssVariablesResolver, theme } from "./theme";

/**
 * Mantine with the product theme, in the look the person chose (`@/lib/appearance`): light, dark, or the
 * device's own. Mount once, at the root.
 *
 * The scheme is forced rather than left to Mantine's own "auto", because the choice is kept and followed in one
 * place (`@/lib/appearance`) that also writes it onto `<html>` before the first render.
 *
 * Every dialog is drawn under this provider, so it also keeps their focus: when one goes away, focus returns to
 * what opened it (`@/lib/dialogFocus`).
 */
export function ThemeProvider({ children }: { children: ReactNode }) {
  const scheme = useResolvedScheme();
  const nonce = CSP_NONCE;
  useEffect(() => returnFocusFromDialogs(), []);
  return (
    <MantineProvider
      theme={theme}
      cssVariablesResolver={cssVariablesResolver}
      forceColorScheme={scheme}
      getStyleNonce={nonce ? () => nonce : undefined}
    >
      {children}
    </MantineProvider>
  );
}
