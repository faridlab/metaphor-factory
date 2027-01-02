// How the keys move through a menu's rows: the arrows step and wrap, Home and End jump to the ends, and a typed letter
// jumps to the next row whose words begin with it. Pure: the menu hands in its rows' words and the row now focused.

/** The row to focus after `key`, or null when the key does nothing in a menu. `focused` is -1 while no row has focus. */
export function nextRow(labels: readonly string[], focused: number, key: string): number | null {
  const count = labels.length;
  if (count === 0) return null;
  if (key === "Home") return 0;
  if (key === "End") return count - 1;
  if (key === "ArrowDown") return (focused + 1) % count;
  if (key === "ArrowUp") return focused < 0 ? count - 1 : (focused + count - 1) % count;
  if (!/^\p{L}$/u.test(key)) return null;
  const letter = key.toLocaleLowerCase();
  for (let step = 1; step <= count; step += 1) {
    const at = (focused + step) % count;
    if (labels[at]?.trimStart().toLocaleLowerCase().startsWith(letter)) return at;
  }
  return null;
}
