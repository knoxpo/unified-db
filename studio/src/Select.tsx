import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronDown, Search } from "lucide-react";

type Option = { value: string; label: string };

export function filterSelectOptions(
  options: Option[],
  query: string,
): Option[] {
  const text = query.trim().toLocaleLowerCase();
  return text
    ? options.filter(
        (option) =>
          option.label.toLocaleLowerCase().includes(text) ||
          option.value.toLocaleLowerCase().includes(text),
      )
    : options;
}

export function menuPosition(
  anchor: {
    top: number;
    bottom: number;
    left: number;
    right: number;
    width: number;
  },
  viewport: { width: number; height: number },
  count: number,
  align: "start" | "end",
  searchable = false,
) {
  const width = Math.min(
    Math.max(anchor.width, 180),
    Math.max(0, viewport.width - 16),
  );
  const below = viewport.height - anchor.bottom - 12;
  const above = anchor.top - 12;
  const desired = Math.min(
    (searchable ? Math.max(1, count) : count) * 34 + 10 + (searchable ? 44 : 0),
    280,
  );
  const maxHeight = Math.max(0, Math.min(desired, Math.max(below, above)));
  const top =
    below >= desired || below >= above
      ? anchor.bottom + 4
      : anchor.top - maxHeight - 4;
  return {
    width,
    maxHeight,
    left: Math.max(
      8,
      Math.min(
        align === "end" ? anchor.right - width : anchor.left,
        viewport.width - width - 8,
      ),
    ),
    top: Math.max(8, Math.min(top, viewport.height - maxHeight - 8)),
  };
}

/** Keep menus in browser coordinates, including when the workbench scrolls or zooms. */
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
  const id = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const search = useRef({ text: "", time: 0 });
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const [query, setQuery] = useState("");
  const visible = searchable ? filterSelectOptions(options, query) : options;
  const [position, setPosition] = useState<ReturnType<
    typeof menuPosition
  > | null>(null);

  function show(
    index = options.findIndex((option) => option.value === value),
    text = "",
  ) {
    if (disabled || !options.length) return;
    setQuery(text);
    setActive(text ? 0 : Math.max(0, index));
    setOpen(true);
  }
  function choose(index: number) {
    const option = visible[index];
    if (!option) return;
    setOpen(false);
    onChange(option.value);
    if (searchable) trigger.current?.focus();
  }
  useLayoutEffect(() => {
    if (!open || !trigger.current) return;
    setPosition(
      menuPosition(
        trigger.current.getBoundingClientRect(),
        { width: innerWidth, height: innerHeight },
        visible.length,
        align,
        searchable,
      ),
    );
  }, [open, visible.length, align, searchable]);
  useEffect(() => {
    if (open && position && searchable) searchInput.current?.focus();
  }, [open, position, searchable]);
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (
        !trigger.current?.contains(event.target as Node) &&
        !menu.current?.contains(event.target as Node)
      )
        setOpen(false);
    };
    const close = () => setOpen(false);
    const scroll = (event: Event) => {
      if (!menu.current?.contains(event.target as Node)) close();
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("scroll", scroll, true);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("scroll", scroll, true);
      window.removeEventListener("resize", close);
    };
  }, [open]);
  useEffect(() => {
    if (disabled) setOpen(false);
  }, [disabled]);
  useEffect(() => {
    if (open)
      document
        .getElementById(`${id}-${active}`)
        ?.scrollIntoView({ block: "nearest" });
  }, [open, active, position]);
  useEffect(
    () =>
      setActive((index) => Math.min(index, Math.max(0, visible.length - 1))),
    [visible.length],
  );

  return (
    <>
      <button
        ref={trigger}
        type="button"
        className="select-trigger"
        role="combobox"
        aria-label={label}
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        aria-haspopup="listbox"
        aria-activedescendant={
          open && !searchable && visible.length ? `${id}-${active}` : undefined
        }
        disabled={disabled || !options.length}
        onBlur={(event) => {
          if (!menu.current?.contains(event.relatedTarget as Node))
            setOpen(false);
        }}
        onClick={() => (open ? setOpen(false) : show())}
        onKeyDown={(event) => {
          if (event.key === "Tab" || event.key === "Escape") {
            setOpen(false);
            if (event.key === "Escape" && open) {
              event.preventDefault();
              event.stopPropagation();
            }
          } else if (
            ["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)
          ) {
            event.preventDefault();
            if (event.key === "Home") show(0);
            else if (event.key === "End") show(options.length - 1);
            else if (!open) show();
            else
              setActive(
                (index) =>
                  (index +
                    (event.key === "ArrowDown" ? 1 : -1) +
                    options.length) %
                  options.length,
              );
          } else if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            if (open) choose(active);
            else show();
          } else if (
            event.key.length === 1 &&
            !event.ctrlKey &&
            !event.metaKey &&
            !event.altKey
          ) {
            event.preventDefault();
            if (searchable) {
              show(undefined, event.key);
              return;
            }
            const now = Date.now();
            search.current = {
              text:
                (now - search.current.time < 700 ? search.current.text : "") +
                event.key.toLowerCase(),
              time: now,
            };
            const index = options.findIndex((option) =>
              option.label.toLowerCase().startsWith(search.current.text),
            );
            if (index >= 0) show(index);
          }
        }}
      >
        <span>
          {options.find((option) => option.value === value)?.label ??
            placeholder ??
            "Select…"}
        </span>
        <ChevronDown size={14} aria-hidden="true" />
      </button>
      {open &&
        position &&
        createPortal(
          <div
            ref={menu}
            id={searchable ? undefined : id}
            role={searchable ? undefined : "listbox"}
            aria-label={searchable ? undefined : label}
            className="select-menu"
            style={position}
            onBlur={(event) => {
              const next = event.relatedTarget as Node;
              if (
                !trigger.current?.contains(next) &&
                !menu.current?.contains(next)
              )
                setOpen(false);
            }}
          >
            {searchable && (
              <>
                <div className="select-search input-group">
                  <Search size={14} aria-hidden="true" />
                  <input
                    ref={searchInput}
                    role="combobox"
                    aria-label={`Search ${label}`}
                    aria-expanded="true"
                    aria-controls={id}
                    aria-autocomplete="list"
                    aria-activedescendant={
                      visible.length ? `${id}-${active}` : undefined
                    }
                    value={query}
                    placeholder="Type to filter…"
                    autoComplete="off"
                    spellCheck={false}
                    onChange={(event) => {
                      setQuery(event.target.value);
                      setActive(0);
                    }}
                    onKeyDown={(event) => {
                      if (event.key === "Escape") {
                        event.preventDefault();
                        event.stopPropagation();
                        setOpen(false);
                        trigger.current?.focus();
                      } else if (event.key === "Tab") {
                        setOpen(false);
                        trigger.current?.focus();
                      } else if (
                        event.key === "ArrowDown" ||
                        event.key === "ArrowUp"
                      ) {
                        event.preventDefault();
                        event.stopPropagation();
                        if (visible.length)
                          setActive(
                            (index) =>
                              (index +
                                (event.key === "ArrowDown" ? 1 : -1) +
                                visible.length) %
                              visible.length,
                          );
                      } else if (event.key === "Enter") {
                        event.preventDefault();
                        event.stopPropagation();
                        choose(active);
                      }
                    }}
                  />
                </div>
                <div
                  className="select-options"
                  id={id}
                  role="listbox"
                  aria-label={label}
                >
                  {visible.map((option, index) => (
                    <div
                      key={option.value}
                      id={`${id}-${index}`}
                      role="option"
                      aria-selected={option.value === value}
                      data-active={index === active}
                      onPointerMove={() => setActive(index)}
                      onPointerDown={(event) => event.preventDefault()}
                      onClick={() => choose(index)}
                    >
                      <span>{option.label}</span>
                      {option.value === value && (
                        <Check size={14} aria-hidden="true" />
                      )}
                    </div>
                  ))}
                </div>
                {!visible.length && (
                  <div className="select-empty" role="status">
                    No matches
                  </div>
                )}
              </>
            )}
            {!searchable &&
              visible.map((option, index) => (
                <div
                  key={option.value}
                  id={`${id}-${index}`}
                  role="option"
                  aria-selected={option.value === value}
                  data-active={index === active}
                  onPointerMove={() => setActive(index)}
                  onPointerDown={(event) => event.preventDefault()}
                  onClick={() => choose(index)}
                >
                  <span>{option.label}</span>
                  {option.value === value && (
                    <Check size={14} aria-hidden="true" />
                  )}
                </div>
              ))}
          </div>,
          document.body,
        )}
    </>
  );
}
