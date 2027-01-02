import { appendFileSync, readFileSync } from "node:fs";
import path from "node:path";
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin, searchForWorkspaceRoot } from "vite";

const page = path.resolve(import.meta.dirname, "page");
const source = path.resolve(import.meta.dirname, "src/factory");
const inter = path.resolve(import.meta.dirname, "node_modules/@fontsource-variable/inter");

// The program picks its console port when it starts; for development, start it on this one.
const FACTORY_CONSOLE_PORT = 7420;

/**
 * The font comes in through the stylesheet, which the list of licences does not read: its licence is added to
 * that list here, so that the program serves the notice of everything it holds.
 */
const fontLicence = (): Plugin => ({
  name: "factory-font-licence",
  apply: "build",
  closeBundle() {
    const { version } = JSON.parse(readFileSync(path.join(inter, "package.json"), "utf8"));
    const text = readFileSync(path.join(inter, "LICENSE"), "utf8").trim();
    appendFileSync(
      path.join(page, "licenses.md"),
      `\n## @fontsource-variable/inter - ${version} (OFL-1.1)\n\nThe file app.woff2: Inter, Latin letters.\n\n${text}\n`,
    );
  },
});

/** The board's answer narrowed by the query, as the program narrows it. */
function narrowed(body: string, query: URLSearchParams): string {
  const project = query.get("project");
  const only = query.get("only");
  if (!project && !only) return body;
  const answer = JSON.parse(body);
  answer.data.filter = { project, only };
  for (const stage of answer.data.stages) {
    stage.items = stage.items.filter(
      (run: { project: string | null; decision: unknown; held: unknown }) =>
        (!project || run.project === project) &&
        (only !== "waiting_on_you" || run.decision) &&
        (only !== "held" || run.held),
    );
    stage.total = stage.items.length;
  }
  return JSON.stringify(answer);
}

/**
 * Answers a data address from its file in `src/factory/fixtures/`, in the development server only. Delete a
 * file once the program serves its address, and the request goes to the program through the proxy.
 */
const fixtureData = (): Plugin => ({
  name: "factory-fixture-data",
  apply: "serve",
  configureServer(server) {
    server.middlewares.use((request, response, next) => {
      // One run is at `runs/<id>` and answers from `run.json`, whatever the number.
      const found = /^\/api\/v1\/(?:(decisions|now|work|spend)|(run)s\/\d+)(\?.*)?$/.exec(
      const found = /^\/api\/v1\/(?:(decisions|now|work|releases)|(run)s\/\d+)(\?.*)?$/.exec(
      const found = /^\/api\/v1\/(?:(decisions|now|team|work)|(run)s\/\d+)(\?.*)?$/.exec(
        request.url ?? "",
      );
      const name = found?.[1] ?? found?.[2];
      if (!name) return next();
      try {
        let body = readFileSync(path.join(source, "fixtures", `${name}.json`), "utf8");
        if (name === "work") body = narrowed(body, new URLSearchParams(found?.[3]));
        response.setHeader("content-type", "application/json");
        response.end(body);
      } catch {
        next();
      }
    });
  },
});

// The page inside the program: a few files with fixed names (one is its font), built into `page/` and committed,
// so building the program needs no Node. No service worker: the page is only worth something while the program
// behind it answers. The file names are relative, so the program may serve them under `/app/`.
export default defineConfig(({ command }) => ({
  root: source,
  base: command === "serve" ? "/app/" : "./",
  css: { postcss: import.meta.dirname },
  resolve: {
    alias: { "@": path.resolve(import.meta.dirname, "src") },
    dedupe: ["react", "react-dom"],
  },
  // The built page is committed, so a developer's `.env` files must not change it.
  envDir: false,
  define: {
    "import.meta.env.VITE_APP_NAME": JSON.stringify("Factory"),
    // The shell's sign-in code names the build in its offline cache, which this page does not keep.
    __BUILD_ID__: JSON.stringify("factory-page"),
  },
  // The placeholder a program with a strict style policy replaces with a fresh value on every answer.
  html: { cspNonce: "__CSP_NONCE__" },
  plugins: [react(), fixtureData(), fontLicence()],
  build: {
    outDir: page,
    emptyOutDir: true,
    modulePreload: false,
    cssCodeSplit: false,
    chunkSizeWarningLimit: 2048,
    license: { fileName: "licenses.md" },
    rolldownOptions: {
      output: {
        codeSplitting: false,
        entryFileNames: "app.js",
        assetFileNames: "app[extname]",
      },
    },
  },
  server: {
    fs: { allow: [searchForWorkspaceRoot(import.meta.dirname)] },
    proxy: { "/api": `http://127.0.0.1:${FACTORY_CONSOLE_PORT}` },
  },
}));
