// First, so a strict style policy's nonce is in place before any library adds a `<style>` element.
import "@/lib/cspNonce";
import "@mantine/core/styles.css";
import "@mantine/spotlight/styles.css";
import "@/components/theme/tokens.css";
import "./brand.css";
import "./font.css";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { AuthProvider } from "@/auth/AuthProvider";
import { ThemeProvider } from "@/components/theme/ThemeProvider";
import { chooseAppearance, chosenAppearance } from "@/lib/appearance";
import { localeReady, setLocale } from "@/lib/i18n";
import { buildRouter, servedFrom } from "./router";
import { setUpShell } from "./shell";

setUpShell();
setLocale("en");
// Dark until the person picks another look in their menu.
if (!chosenAppearance()) chooseAppearance("dark");

const root = document.getElementById("root");
if (!root) throw new Error('Root element "#root" not found');
const client = new QueryClient({ defaultOptions: { queries: { retry: 1 } } });
const router = buildRouter(undefined, servedFrom(document.baseURI));

void localeReady().then(() =>
  createRoot(root).render(
    <StrictMode>
      <ThemeProvider>
        <QueryClientProvider client={client}>
          <AuthProvider>
            <RouterProvider router={router as never} />
          </AuthProvider>
        </QueryClientProvider>
      </ThemeProvider>
    </StrictMode>,
  ),
);
