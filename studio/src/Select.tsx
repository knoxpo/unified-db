import { Check, ChevronDown, Search } from "lucide-react";
import {
  Select as UiSelect,
  SelectContent,
  SelectEmpty,
  SelectInput,
  SelectItem,
  SelectItemIndicator,
  SelectList,
  SelectTrigger,
  SelectValue,
} from "@ui-sdk/react/select";

type Option = { value: string; label: string };

// Search matches the stored value too (namespace and database names), not only the label.
export function selectItems(options: Option[]) {
  return options.map((option) => ({ ...option, keywords: [option.value] }));
}

export function Select({
  label,
  value,
  options,
  onChange,
  placeholder,
  disabled = false,
  align = "start",
  searchable = false,
}: {
  label: string;
  value: string;
  options: Option[];
  onChange: (value: string) => void;
  placeholder?: string;
  disabled?: boolean;
  align?: "start" | "end";
  searchable?: boolean;
}) {
  const items = selectItems(options);
  const selected = options.some((option) => option.value === value)
    ? value
    : null;
  const item = (option: Option) => (
    <SelectItem key={option.value} value={option.value} label={option.label}>
      <span>{option.label}</span>
      <SelectItemIndicator>
        <Check size={14} aria-hidden="true" />
      </SelectItemIndicator>
    </SelectItem>
  );
  return (
    <UiSelect
      items={items}
      value={selected}
      onValueChange={(next) => {
        if (typeof next === "string") onChange(next);
      }}
      placeholder={placeholder ?? "Select…"}
      disabled={disabled || !options.length}
      loop
    >
      <SelectTrigger className="select-trigger" aria-label={label}>
        <SelectValue />
        <ChevronDown size={14} aria-hidden="true" />
      </SelectTrigger>
      <SelectContent
        className="select-menu"
        align={align}
        sideOffset={4}
        collisionPadding={8}
      >
        {searchable ? (
          <>
            <div className="select-search input-group">
              <Search size={14} aria-hidden="true" />
              <SelectInput
                aria-label={`Search ${label}`}
                placeholder="Type to filter…"
                spellCheck={false}
              />
            </div>
            <SelectEmpty className="select-empty">No matches</SelectEmpty>
            <SelectList className="select-options" aria-label={label}>
              {(state) => (state.items as Option[]).map(item)}
            </SelectList>
          </>
        ) : (
          items.map(item)
        )}
      </SelectContent>
    </UiSelect>
  );
}
