import { useId } from "@mantine/hooks";
import { useReadOnly } from "@/components/page/ReadOnlyScope";
import { useT } from "@/lib/i18n";
import s from "./suggestedValues.module.css";

/**
 * A few values offered under a text input. Pressing one hands it to `onPick`, which the screen writes into its
 * field; the field itself is untouched, so the person can still type anything. Nothing is drawn for an empty list,
 * or inside a `ReadOnlyScope`.
 */
export function SuggestedValues({
  values,
  onPick,
  label,
  disabled = false,
}: {
  values: readonly string[];
  onPick: (value: string) => void;
  /** The words before the values, which also name the group. "Suggested" when absent. */
  label?: string;
  disabled?: boolean;
}) {
  const t = useT();
  const labelId = useId();
  const readOnly = useReadOnly();
  if (readOnly || values.length === 0) return null;
  return (
    // biome-ignore lint/a11y/useSemanticElements: a named row of buttons, not a set of form fields; a fieldset brings a box and a legend
    <div role="group" aria-labelledby={labelId} className={s.row}>
      <span id={labelId} className={s.label}>
        {label ?? t("shared.suggested.label")}
      </span>
      {values.map((value) => (
        <button
          key={value}
          type="button"
          className={s.value}
          disabled={disabled}
          onClick={() => onPick(value)}
        >
          {value}
        </button>
      ))}
    </div>
  );
}
