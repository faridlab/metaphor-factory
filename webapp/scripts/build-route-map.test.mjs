import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";

const script = path.resolve(import.meta.dirname, "build-route-map.mjs");
const dirs = [];
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

/** A working folder holding an exported schema and the generated output of `generated` contexts only. */
function workspace(exported, generated) {
  const root = mkdtempSync(path.join(tmpdir(), "route-map-"));
  dirs.push(root);
  mkdirSync(path.join(root, "schema"));
  for (const [context, entities] of Object.entries(exported)) {
    const models = path.join(root, "schema", context, "models");
    mkdirSync(models, { recursive: true });
    for (const [entity, collection] of Object.entries(entities)) {
      writeFileSync(
        path.join(models, `${entity.toLowerCase()}.model.yaml`),
        `models:\n  - name: ${entity}\n    collection: ${collection}\n`,
      );
    }
  }
  for (const [context, entities] of Object.entries(generated)) {
    const api = path.join(root, "src", "generated", context, "infrastructure", "api");
    mkdirSync(api, { recursive: true });
    for (const [entity, collection] of Object.entries(entities)) {
      writeFileSync(
        path.join(api, `${entity}ApiClient.ts`),
        `export const collection = '${collection}';\n`,
      );
    }
  }
  mkdirSync(path.join(root, "src", "generated"), { recursive: true });
  return root;
}

const run = (root) => spawnSync("node", [script, "schema"], { cwd: root, encoding: "utf8" });
const read = (root, name) =>
  JSON.parse(readFileSync(path.join(root, "src", "generated", name), "utf8"));

describe("build-route-map", () => {
  it("maps a generated client to the path the export names", () => {
    const root = workspace(
      { commerce: { AttributeDefinition: "attributes" } },
      { commerce: { AttributeDefinition: "attribute_definitions" } },
    );
    const result = run(root);
    expect(result.status).toBe(0);
    expect(read(root, "logia-routes.json")).toEqual({
      "commerce/attribute-definitions": "attributes",
    });
  });

  it("skips an exported context that has no generated output, such as courier", () => {
    const root = workspace(
      {
        commerce: { AttributeDefinition: "attributes" },
        courier: { Assignment: "assignments", Driver: "drivers" },
      },
      { commerce: { AttributeDefinition: "attribute_definitions" } },
    );
    const result = run(root);
    expect(result.status).toBe(0);
    expect(result.stderr).toContain("warning: skipped (not generated): courier");
    expect(result.stderr).toContain("Generate the context");
    const paths = read(root, "logia-paths.json");
    expect(Object.keys(paths)).toEqual(["commerce/AttributeDefinition"]);
  });

  it("says nothing when every exported context is generated", () => {
    const root = workspace(
      { commerce: { AttributeDefinition: "attributes" } },
      { commerce: { AttributeDefinition: "attribute_definitions" } },
    );
    expect(run(root).stderr).toBe("");
  });

  it("still refuses a generated context that lacks a client for one of its entities", () => {
    const root = workspace(
      { commerce: { AttributeDefinition: "attributes", Brand: "brands" } },
      { commerce: { AttributeDefinition: "attribute_definitions" } },
    );
    const result = run(root);
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("commerce/Brand: no generated client");
  });
});
