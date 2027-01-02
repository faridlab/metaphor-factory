import { describe, expect, it } from "vitest";
import { nextRow } from "./menuKeys";

const rows = ["Copy", "Share", "Save", "Report"];

describe("nextRow", () => {
  it("steps with the arrows, wraps at both ends, and enters from no focus", () => {
    expect(nextRow(rows, 0, "ArrowDown")).toBe(1);
    expect(nextRow(rows, 3, "ArrowDown")).toBe(0);
    expect(nextRow(rows, 0, "ArrowUp")).toBe(3);
    expect(nextRow(rows, -1, "ArrowDown")).toBe(0);
    expect(nextRow(rows, -1, "ArrowUp")).toBe(3);
  });

  it("jumps to the ends with Home and End", () => {
    expect(nextRow(rows, 2, "Home")).toBe(0);
    expect(nextRow(rows, 0, "End")).toBe(3);
  });

  it("jumps to the next row that begins with a typed letter, in any case, and goes round", () => {
    expect(nextRow(rows, 0, "s")).toBe(1);
    expect(nextRow(rows, 1, "S")).toBe(2);
    expect(nextRow(rows, 2, "s")).toBe(1);
    expect(nextRow(rows, -1, "c")).toBe(0);
  });

  it("does nothing for other keys, a letter no row begins with, or an empty menu", () => {
    expect(nextRow(rows, 0, "z")).toBeNull();
    expect(nextRow(rows, 0, "1")).toBeNull();
    expect(nextRow(rows, 0, "Tab")).toBeNull();
    expect(nextRow([], -1, "ArrowDown")).toBeNull();
  });
});
