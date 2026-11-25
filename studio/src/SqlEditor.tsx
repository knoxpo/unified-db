import { forwardRef, useEffect, useImperativeHandle, useRef } from "react";
import { Compartment, EditorState, Prec } from "@codemirror/state";
import {
  EditorView,
  drawSelection,
  keymap,
  lineNumbers,
  tooltips,
} from "@codemirror/view";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { tags } from "@lezer/highlight";
import {
  acceptCompletion,
  autocompletion,
  closeCompletion,
} from "@codemirror/autocomplete";
import { completionSources, unifiedSql } from "./sql-completion";
import type { Table } from "./types";

export type SqlEditorHandle = { focus: () => void };

// CodeMirror's SQL grammar tags tokens, but needs a highlighting extension to color them.
export const sqlHighlightStyle = HighlightStyle.define([
  { tag: tags.name, color: "var(--syn-name)" },
  { tag: tags.keyword, color: "var(--syn-keyword)", fontWeight: "500" },
  { tag: tags.typeName, color: "var(--syn-type)" },
  { tag: [tags.string, tags.character], color: "var(--syn-string)" },
  { tag: tags.number, color: "var(--syn-number)" },
  { tag: [tags.bool, tags.null], color: "var(--syn-keyword)" },
  { tag: tags.comment, color: "var(--syn-comment)", fontStyle: "italic" },
  { tag: tags.operator, color: "var(--text-2)" },
  {
    tag: [tags.punctuation, tags.paren, tags.brace, tags.squareBracket],
    color: "var(--text-2)",
  },
  { tag: tags.standard(tags.name), color: "var(--syn-fn)" },
  { tag: tags.special(tags.name), color: "var(--syn-fn)" },
  { tag: tags.special(tags.string), color: "var(--syn-name)" },
]);
export const sqlSyntaxHighlighting = syntaxHighlighting(sqlHighlightStyle);

export const editorTheme = EditorView.theme({
  "&.cm-editor": {
    height: "100%",
    fontSize: "14px",
    backgroundColor: "var(--surface)",
    color: "var(--ink)",
  },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller": {
    fontFamily: "var(--mono)",
    lineHeight: "24px",
    overflow: "auto",
  },
  ".cm-content": { padding: "12px 0", caretColor: "var(--green)" },
  ".cm-line": { padding: "0 16px 0 4px" },
  ".cm-gutters": {
    backgroundColor: "var(--surface)",
    border: "none",
    color: "var(--faint)",
  },
  ".cm-lineNumbers .cm-gutterElement": {
    minWidth: "42px",
    padding: "0 12px 0 8px",
  },
  ".cm-tooltip": {
    border: "1px solid var(--line)",
    borderRadius: "6px",
    backgroundColor: "var(--surface)",
    boxShadow: "0 8px 28px var(--shadow)",
    overflow: "hidden",
  },
  ".cm-tooltip-autocomplete > ul": {
    fontFamily: "var(--mono)",
    fontSize: "13px",
    maxHeight: "240px",
    maxWidth: "min(440px, calc(100vw - 16px))",
  },
  ".cm-tooltip-autocomplete > ul > li": {
    padding: "5px 9px",
    lineHeight: "20px",
  },
  ".cm-tooltip-autocomplete > ul > li[aria-selected]": {
    backgroundColor: "var(--green-soft)",
    color: "var(--green-text)",
  },
  ".cm-completionDetail": {
    color: "var(--faint)",
    fontFamily: "var(--mono)",
    fontSize: "11px",
    marginLeft: "14px",
  },
});

export const SqlEditor = forwardRef<
  SqlEditorHandle,
  {
    value: string;
    onChange: (value: string) => void;
    onRun: () => void;
    tables: Table[];
    selected?: string;
  }
>(function SqlEditor({ value, onChange, onRun, tables, selected }, ref) {
  const host = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView | null>(null);
  const callbacks = useRef({ onChange, onRun });
  callbacks.current = { onChange, onRun };
  const completions = useRef(new Compartment());
  const initial = useRef({ value, tables, selected });
  useImperativeHandle(
    ref,
    () => ({ focus: () => editor.current?.focus() }),
    [],
  );

  useEffect(() => {
    const nonce =
      document.querySelector<HTMLMetaElement>('meta[name="studio-style-nonce"]')
        ?.content ?? "";
    const view = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: initial.current.value,
        extensions: [
          EditorView.cspNonce.of(nonce),
          lineNumbers(),
          history(),
          drawSelection(),
          EditorView.lineWrapping,
          unifiedSql.extension,
          sqlSyntaxHighlighting,
          editorTheme,
          tooltips({ parent: document.body }),
          EditorView.contentAttributes.of({
            "aria-label": "SQL query",
            spellcheck: "false",
            autocapitalize: "off",
            autocorrect: "off",
          }),
          Prec.highest(
            keymap.of([
              {
                key: "Mod-Enter",
                run: (current) => {
                  closeCompletion(current);
                  callbacks.current.onRun();
                  return true;
                },
              },
              {
                key: "Ctrl-Enter",
                run: (current) => {
                  closeCompletion(current);
                  callbacks.current.onRun();
                  return true;
                },
              },
              { key: "Tab", run: acceptCompletion },
            ]),
          ),
          keymap.of([...defaultKeymap, ...historyKeymap]),
          completions.current.of(
            autocompletion({
              override: completionSources(
                initial.current.tables,
                initial.current.selected,
              ),
              activateOnTypingDelay: 120,
              maxRenderedOptions: 40,
            }),
          ),
          EditorView.updateListener.of((update) => {
            if (update.docChanged)
              callbacks.current.onChange(update.state.doc.toString());
          }),
        ],
      }),
    });
    editor.current = view;
    return () => {
      editor.current = null;
      view.destroy();
    };
  }, []);

  useEffect(() => {
    const view = editor.current;
    if (!view || view.state.doc.toString() === value) return;
    closeCompletion(view);
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: value },
      selection: { anchor: value.length },
      scrollIntoView: true,
    });
  }, [value]);
  useEffect(() => {
    const view = editor.current;
    if (!view) return;
    closeCompletion(view);
    view.dispatch({
      effects: completions.current.reconfigure(
        autocompletion({
          override: completionSources(tables, selected),
          activateOnTypingDelay: 120,
          maxRenderedOptions: 40,
        }),
      ),
    });
  }, [tables, selected]);

  return <div className="sql-editor" ref={host} />;
});
