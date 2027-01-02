import { describe, expect, it } from "vitest";
import { moveMore, roveMore } from "./roving";

function thread(n: number): HTMLElement {
  const el = document.createElement("div");
  el.innerHTML = Array.from({ length: n }, () => "<button data-more></button>").join("");
  return el;
}
const stops = (el: HTMLElement) =>
  Array.from(el.querySelectorAll<HTMLElement>("button")).map((b) => b.tabIndex);

describe("roveMore", () => {
  it("keeps only the newest button in the tab order, or the one given", () => {
    const el = thread(3);
    expect(roveMore(el, null)).toBe(el.querySelectorAll("button")[2]);
    expect(stops(el)).toEqual([-1, -1, 0]);
    roveMore(el, el.querySelectorAll("button")[0] as HTMLElement);
    expect(stops(el)).toEqual([0, -1, -1]);
  });

  it("falls back to the newest when the kept button has left the thread", () => {
    const el = thread(2);
    roveMore(el, document.createElement("button"));
    expect(stops(el)).toEqual([-1, 0]);
  });
});

describe("moveMore", () => {
  it("moves with the arrows, Home and End, and stops at the ends", () => {
    const el = thread(3);
    const [a, b, c] = Array.from(el.querySelectorAll<HTMLElement>("button")) as [
      HTMLElement,
      HTMLElement,
      HTMLElement,
    ];
    expect(moveMore(el, a, "ArrowDown")).toBe(b);
    expect(moveMore(el, c, "Home")).toBe(a);
    expect(moveMore(el, a, "End")).toBe(c);
    expect(moveMore(el, a, "ArrowUp")).toBeNull();
    expect(moveMore(el, c, "ArrowDown")).toBeNull();
    expect(moveMore(el, a, "x")).toBeNull();
  });
});
