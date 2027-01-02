import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/** A fresh copy of the module in a product whose starting language is `locale`, as a browser loads it on a visit. */
async function visit(locale: string) {
  vi.resetModules();
  vi.stubEnv("VITE_LOCALE", locale);
  return import("./core");
}

beforeEach(() => {
  localStorage.clear();
  // What the page's own markup says before any script has run.
  document.documentElement.lang = "en";
});

afterEach(() => {
  vi.unstubAllEnvs();
  localStorage.clear();
});

describe("the language the page says it is in", () => {
  it("is the product's starting language before anyone has chosen one", async () => {
    const i18n = await visit("id-ID");
    expect(i18n.getLocale()).toBe("id");
    expect(document.documentElement.lang).toBe("id");
  });

  it("is the person's own choice once they have made one", async () => {
    localStorage.setItem("bb.locale", "en");
    await visit("id-ID");
    expect(document.documentElement.lang).toBe("en");
  });

  it("falls back to English with the words, for a starting language the engine does not ship", async () => {
    document.documentElement.lang = "fr";
    const i18n = await visit("fr-FR");
    expect(i18n.getLocale()).toBe("en");
    expect(document.documentElement.lang).toBe("en");
  });
});
