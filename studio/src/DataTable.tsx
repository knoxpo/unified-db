import { useRef, useState, type ReactNode } from "react";
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  Columns3,
  Minus,
} from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import {
  Checkbox,
  CheckboxGroup,
  CheckboxIndicator,
} from "@ui-sdk/react/checkbox";
import {
  Menu,
  MenuCheckboxItem,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItemIndicator,
  MenuTrigger,
} from "@ui-sdk/react/menu";
import {
  SegmentedControl,
  SegmentedControlIndicator,
  SegmentedControlItem,
} from "@ui-sdk/react/segmented-control";
import { createParts } from "@ui-sdk/react/primitive";
import { columnResize, type ColumnBoxes } from "./column-resize";
import {
  loadTablePrefs,
  rangeSelection,
  saveTablePrefs,
  type Density,
  type TablePrefs,
} from "./data-table";
import "./data-table.css";

const Resize = createParts(columnResize, { root: "div", handle: "button" });

export type DataColumn<Row> = {
  id: string;
  label: string;
  header?: ReactNode;
  cell: (row: Row, index: number) => ReactNode;
  cellClass?: (row: Row) => string;
  sortable?: boolean;
  hideable?: boolean;
  resizable?: boolean;
};

const browserStorage = () => {
  try {
    return localStorage;
  } catch {
    return undefined;
  }
};

type DataTableProps<Row> = {
  label: string;
  columns: DataColumn<Row>[];
  rows: Row[];
  rowKey: (row: Row, index: number) => string;
  selectKey?: (row: Row, index: number) => string | null;
  selection?: string[];
  onSelectionChange?: (value: string[]) => void;
  rowLabel?: (row: Row, index: number) => string;
  sort?: string | null;
  descending?: boolean;
  onSort?: (column: string) => void;
  onRowActivate?: (row: Row) => void;
  activeKey?: string | null;
  storageKey?: string;
  toolbar?: ReactNode;
  controls?: boolean;
  rowNumbers?: boolean;
  empty?: ReactNode;
  className?: string;
};

// Keyed by storageKey so widths, hidden columns and density reload per table.
export function DataTable<Row>(props: DataTableProps<Row>) {
  return <DataTableBody key={props.storageKey ?? props.label} {...props} />;
}

function DataTableBody<Row>({
  label,
  columns,
  rows,
  rowKey,
  selectKey,
  selection,
  onSelectionChange,
  rowLabel = (_row, index) => `row ${index + 1}`,
  sort,
  descending,
  onSort,
  onRowActivate,
  activeKey,
  storageKey,
  toolbar,
  controls = true,
  rowNumbers = false,
  empty,
  className = "",
}: DataTableProps<Row>) {
  const [prefs, setPrefs] = useState<TablePrefs>(() =>
    loadTablePrefs(storageKey ? browserStorage() : undefined, storageKey ?? ""),
  );
  const anchor = useRef<string | null>(null);
  const shift = useRef(false);
  const update = (next: TablePrefs) => {
    setPrefs(next);
    if (storageKey) saveTablePrefs(browserStorage(), storageKey, next);
  };
  // Column ids can be any text, so CSS variables use the column's position instead.
  const slot = (id: string) => `c${columns.findIndex((c) => c.id === id)}`;
  const visible = columns.filter((column) => !prefs.hidden.includes(column.id));
  const labels = Object.fromEntries(
    columns.map((column) => [slot(column.id), `${column.label} column`]),
  );
  const defaultBoxes: ColumnBoxes = Object.fromEntries(
    Object.entries(prefs.widths)
      .filter(([id]) => columns.some((column) => column.id === id))
      .map(([id, width]) => [slot(id), { x: 0, y: 0, width, height: 1 }]),
  );
  const selectable = !!onSelectionChange && !!selectKey;
  const keys = selectable
    ? rows
        .map((row, index) => selectKey(row, index))
        .filter((key): key is string => key !== null)
    : [];
  const selected = (selection ?? []).filter((key) => keys.includes(key));
  const width = (id: string) =>
    ({ "--w": `var(--col-${slot(id)})` }) as React.CSSProperties;

  const table = (
    <table className="data-table" aria-label={label}>
      <thead>
        <tr>
          {selectable && (
            <th className="dt-select">
              <Checkbox
                parent
                aria-label="Select all rows on this page"
                disabled={!keys.length}
              >
                <CheckboxIndicator>
                  <Check aria-hidden="true" data-show="checked" />
                  <Minus aria-hidden="true" data-show="mixed" />
                </CheckboxIndicator>
              </Checkbox>
            </th>
          )}
          {rowNumbers && <th className="dt-number">#</th>}
          {visible.map((column) => {
            const sorted = sort === column.id;
            return (
              <th
                key={column.id}
                style={width(column.id)}
                aria-sort={
                  sorted ? (descending ? "descending" : "ascending") : undefined
                }
              >
                {onSort && column.sortable !== false ? (
                  <Button className="dt-sort" onClick={() => onSort(column.id)}>
                    {column.header ?? <span>{column.label}</span>}
                    {sorted ? (
                      descending ? (
                        <ArrowDown size={13} aria-hidden="true" />
                      ) : (
                        <ArrowUp size={13} aria-hidden="true" />
                      )
                    ) : (
                      <ChevronDown
                        size={12}
                        className="sort-hint"
                        aria-hidden="true"
                      />
                    )}
                  </Button>
                ) : (
                  <span className="dt-heading">
                    {column.header ?? column.label}
                  </span>
                )}
                {column.resizable !== false && (
                  <Resize.Handle
                    value={slot(column.id)}
                    className="dt-resize"
                    aria-label={`Resize ${column.label} column`}
                  />
                )}
              </th>
            );
          })}
        </tr>
      </thead>
      <tbody>
        {rows.map((row, index) => {
          const key = rowKey(row, index);
          const choose = selectable ? selectKey(row, index) : null;
          return (
            <tr
              key={key}
              data-active={activeKey === key ? "" : undefined}
              data-selected={
                choose !== null && selected.includes(choose) ? "" : undefined
              }
            >
              {selectable && (
                <td className="dt-select">
                  <Checkbox
                    value={choose ?? `unselectable-${key}`}
                    disabled={choose === null}
                    aria-label={`Select ${rowLabel(row, index)}`}
                    onPointerDown={(event) => (shift.current = event.shiftKey)}
                    onKeyDown={(event) => (shift.current = event.shiftKey)}
                  >
                    <CheckboxIndicator>
                      <Check aria-hidden="true" />
                    </CheckboxIndicator>
                  </Checkbox>
                </td>
              )}
              {rowNumbers && (
                <td className="dt-number">
                  {onRowActivate ? (
                    <Button
                      aria-label={`Inspect ${rowLabel(row, index)}`}
                      onClick={() => onRowActivate(row)}
                    >
                      {index + 1}
                    </Button>
                  ) : (
                    index + 1
                  )}
                </td>
              )}
              {visible.map((column) => (
                <td
                  key={column.id}
                  style={width(column.id)}
                  className={column.cellClass?.(row)}
                >
                  {onRowActivate ? (
                    <Button
                      className="cell-content"
                      onClick={() => onRowActivate(row)}
                    >
                      {column.cell(row, index)}
                    </Button>
                  ) : (
                    <div className="cell-content">
                      {column.cell(row, index)}
                    </div>
                  )}
                </td>
              ))}
            </tr>
          );
        })}
      </tbody>
    </table>
  );

  return (
    <div
      className={`dt ${className}`}
      data-density={prefs.density}
      onKeyDown={(event) => {
        if (
          event.key === "Escape" &&
          selected.length &&
          !(event.target as HTMLElement).closest("[data-slot$='content']")
        )
          onSelectionChange?.([]);
      }}
    >
      {(toolbar || (controls && rows.length > 0)) && (
        <div className="dt-toolbar">
          <div className="dt-toolbar-start">{toolbar}</div>
          {controls && rows.length > 0 && (
            <div className="dt-toolbar-end">
              <SegmentedControl
                aria-label="Row density"
                className="dt-density"
                value={prefs.density}
                onValueChange={(value) => {
                  if (value === "comfortable" || value === "compact")
                    update({ ...prefs, density: value as Density });
                }}
              >
                <SegmentedControlIndicator />
                <SegmentedControlItem value="comfortable">
                  Comfortable
                </SegmentedControlItem>
                <SegmentedControlItem value="compact">
                  Compact
                </SegmentedControlItem>
              </SegmentedControl>
              <Menu
                onCheckedChange={(checked, details) => {
                  const id = String(details.value);
                  const hidden = checked
                    ? prefs.hidden.filter((column) => column !== id)
                    : [...prefs.hidden, id];
                  if (hidden.length < columns.length)
                    update({ ...prefs, hidden });
                }}
              >
                <MenuTrigger className="button dt-columns">
                  <Columns3 size={14} aria-hidden="true" />
                  Columns
                </MenuTrigger>
                <MenuContent
                  className="select-menu menu-popup"
                  align="end"
                  sideOffset={4}
                >
                  <MenuGroup>
                    <MenuGroupLabel>Show columns</MenuGroupLabel>
                    {columns
                      .filter((column) => column.hideable !== false)
                      .map((column) => (
                        <MenuCheckboxItem
                          key={column.id}
                          value={column.id}
                          checked={!prefs.hidden.includes(column.id)}
                        >
                          <MenuItemIndicator keepMounted>
                            <Check size={14} aria-hidden="true" />
                          </MenuItemIndicator>
                          {column.label}
                        </MenuCheckboxItem>
                      ))}
                  </MenuGroup>
                </MenuContent>
              </Menu>
            </div>
          )}
        </div>
      )}
      {rows.length ? (
        <Resize.Root
          className="dt-scroll"
          defaultBoxes={defaultBoxes}
          labels={labels}
          onBoxesChange={(boxes: ColumnBoxes) =>
            update({
              ...prefs,
              widths: Object.fromEntries(
                columns
                  .filter((column) => boxes[slot(column.id)])
                  .map((column) => [column.id, boxes[slot(column.id)].width]),
              ),
            })
          }
        >
          {selectable ? (
            <CheckboxGroup
              aria-label={`Select ${label}`}
              value={selected}
              allValues={keys}
              onValueChange={(next: string[]) => {
                const result = rangeSelection(
                  keys,
                  selected,
                  next,
                  anchor.current,
                  shift.current,
                );
                shift.current = false;
                anchor.current = result.anchor;
                onSelectionChange?.(result.value);
              }}
            >
              {table}
            </CheckboxGroup>
          ) : (
            table
          )}
        </Resize.Root>
      ) : (
        empty
      )}
    </div>
  );
}
