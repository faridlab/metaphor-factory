#!/usr/bin/env node
// Writes src/generated/logia-routes.json: where each generated client really lives on the Logia API.
//
// The generator names a client's collection from the entity (`AttributeDefinition` becomes
// `attribute_definitions`) and ignores the schema's `collection`, which is the real admin path
// (`pre-orders`, `stock/levels`). So the map is read from what the generator wrote, not
// guessed: for every exported entity, the client's own collection (hyphenated) maps to the real path
// whenever the two differ. The adapter reads it (`resolveCollection` in src/lib/api/adapters/logia.ts).
// A context the export holds but the app does not generate (no `src/generated/<context>`) is skipped.
// `logia-paths.json` records the full table the map is tested against (src/__tests__/generated-routes.test.ts).
//
//   node scripts/build-route-map.mjs <schemaDir>      (or SCHEMA_DIR=<dir>; run it after `pnpm schema:gen`)
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const schemaDir = process.argv[2] ?? process.env.SCHEMA_DIR;
if (!schemaDir) {
  console.error("route map not written: name the exported schema folder (argument or SCHEMA_DIR)");
  process.exit(1);
}
const generatedDir = "src/generated";

/** `context/collection` -> real path, for nested resources the export names with a one-segment alias. */
const nested = existsSync(join(schemaDir, "routes.json"))
  ? JSON.parse(readFileSync(join(schemaDir, "routes.json"), "utf8"))
  : {};

const map = {};
/** `context/Entity` -> the generated client's collection and the admin path the export names. */
const paths = {};
const problems = [];
/** Exported contexts with no generated output, left out of the map. */
const skipped = [];

for (const context of readdirSync(schemaDir, { withFileTypes: true })) {
  if (!context.isDirectory()) continue;
  const models = join(schemaDir, context.name, "models");
  if (!existsSync(models)) continue;
  // The export may hold contexts the app does not generate a client for;
  // a context with no generated output has no routes to map.
  if (!existsSync(join(generatedDir, context.name))) {
    skipped.push(context.name);
    continue;
  }

  for (const file of readdirSync(models).filter((f) => f.endsWith(".model.yaml"))) {
    const yaml = readFileSync(join(models, file), "utf8");
    const entity = yaml.match(/^ {2}- name: (\w+)/m)?.[1];
    const exported = yaml.match(/^ {4}collection: ([\w-]+)/m)?.[1];
    if (!entity || !exported) {
      problems.push(`${context.name}/${file}: no entity name or collection`);
      continue;
    }

    const client = join(
      generatedDir,
      context.name,
      "infrastructure",
      "api",
      `${entity}ApiClient.ts`,
    );
    if (!existsSync(client)) {
      problems.push(`${context.name}/${entity}: no generated client at ${client}`);
      continue;
    }

    const generated = readFileSync(client, "utf8").match(/collection = '([\w-]+)'/)?.[1];
    if (!generated) {
      problems.push(`${client}: no collection`);
      continue;
    }

    const real = nested[`${context.name}/${exported}`] ?? exported;
    const key = `${context.name}/${generated.replace(/_/g, "-")}`;
    paths[`${context.name}/${entity}`] = { client: generated, path: real };
    if (generated.replace(/_/g, "-") !== real) map[key] = real;
  }
}

if (problems.length > 0) {
  console.error(`route map not written:\n - ${problems.join("\n - ")}`);
  process.exit(1);
}

const byKey = (object) =>
  Object.fromEntries(Object.entries(object).sort(([a], [b]) => a.localeCompare(b)));
const write = (name, object) =>
  writeFileSync(join(generatedDir, name), `${JSON.stringify(byKey(object), null, 2)}\n`);

write("logia-routes.json", map);
// What the map is held to: every entity's client and its real path, from the schema it was generated from.
write("logia-paths.json", paths);
if (skipped.length > 0) {
  // Left out silently, a new context would never get routes: say which ones and where to add them.
  console.warn(
    `warning: skipped (not generated): ${skipped.join(", ")}. ` +
      "Generate the context and run this again, or leave it out on purpose.",
  );
}
console.log(
  `${Object.keys(map).length} route(s) and ${Object.keys(paths).length} entity path(s) written to ${generatedDir}`,
);
