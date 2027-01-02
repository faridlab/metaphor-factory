import { Box, Text } from "@mantine/core";
import { useId } from "@mantine/hooks";
import { OptionCard, OptionGroup } from "@/components/controls";
import { useReadOnly } from "@/components/page/ReadOnlyScope";

export interface ChoiceOption {
  value: string;
  label: string;
  /** One line on what picking it does. */
  description?: string;
}

export interface RecommendedChoiceProps {
  /** The question, shown above the options and naming the group. */
  label: string;
  options: readonly ChoiceOption[];
  /** The value of the option that carries the "Recommended" mark. */
  recommended: string;
  /** One short sentence saying why. */
  reason: string;
  /** The chosen value; null until the person picks one. */
  value: string | null;
  onChange?: (value: string) => void;
  /** Show the options, the chosen one and the recommendation, with nothing to press. */
  readOnly?: boolean;
  /** Lay the options side by side where there is room; they stack on a narrow screen. */
  row?: boolean;
}

/**
 * A choice among a few options, one of them recommended with its reason. The recommendation never chooses for the
 * person. Read-only when asked, or inside a `ReadOnlyScope`.
 */
export function RecommendedChoice({
  label,
  options,
  recommended,
  reason,
  value,
  onChange,
  readOnly = false,
  row = false,
}: RecommendedChoiceProps) {
  const labelId = useId();
  const scoped = useReadOnly();
  const locked = readOnly || scoped;
  // One option is in the tab order: the chosen one, else the first.
  const tabbable = options.some((o) => o.value === value) ? value : options[0]?.value;
  return (
    <Box>
      <Text id={labelId} fz={13} fw={500} c="var(--bb-ink)" mb={6}>
        {label}
      </Text>
      <OptionGroup labelledBy={labelId} row={row} readOnly={locked}>
        {options.map((option) => (
          <OptionCard
            key={option.value}
            title={option.label}
            desc={option.description}
            recommendation={option.value === recommended ? reason : undefined}
            selected={option.value === value}
            onSelect={() => onChange?.(option.value)}
            readOnly={locked}
            tabIndex={option.value === tabbable ? 0 : -1}
          />
        ))}
      </OptionGroup>
    </Box>
  );
}
