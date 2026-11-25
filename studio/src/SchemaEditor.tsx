import { forwardRef, useEffect, useImperativeHandle, useRef } from "react";
import { Compartment, EditorState } from "@codemirror/state";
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
import { acceptCompletion, autocompletion } from "@codemirror/autocomplete";
import { editorTheme } from "./SqlEditor";
import { schemaCompletions, schemaLanguage } from "./schema-language";

/** 1-based line and column, as schema errors report them. */
export type SchemaEditorHandle = {
  reveal: (line: number, column?: number) => void;
};

const highlight = syntaxHighlighting(
  HighlightStyle.define([
    { tag: tags.keyword, color: "var(--syn-keyword)", fontWeight: "500" },
    { tag: tags.typeName, color: "var(--syn-type)" },
    { tag: tags.meta, color: "var(--syn-fn)" },
    { tag: tags.string, color: "var(--syn-string)" },
    { tag: tags.number, color: "var(--syn-number)" },
    { tag: tags.comment, color: "var(--syn-comment)", fontStyle: "italic" },
    { tag: tags.variableName, color: "var(--syn-name)" },
    { tag: tags.punctuation, color: "var(--text-2)" },
  ]),
);

export const SchemaEditor = forwardRef<
  SchemaEditorHandle,
  { value: string; onChange: (value: string) => void; readOnly: boolean }
>(function SchemaEditor({ value, onChange, readOnly }, ref) {
  const host = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView | null>(null);
  const changed = useRef(onChange);
  changed.current = onChange;
  const locked = useRef(new Compartment());
  const initial = useRef(value);
  useImperativeHandle(
    ref,
    () => ({
      reveal(line, column = 1) {
        const view = editor.current;
        if (!view) return;
        const target = view.state.doc.line(
          Math.min(Math.max(1, line), view.state.doc.lines),
        );
        const anchor = Math.min(target.to, target.from + column - 1);
        view.dispatch({
          selection: { anchor },
          effects: EditorView.scrollIntoView(anchor, {
            y: "start",
            yMargin: 12,
          }),
        });
      },
    }),
    [],
  );
  useEffect(() => {
    const nonce =
      document.querySelector<HTMLMetaElement>('meta[name="studio-style-nonce"]')
        ?.content ?? "";
    const view = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: initial.current,
        extensions: [
          EditorView.cspNonce.of(nonce),
          lineNumbers(),
          history(),
          drawSelection(),
          schemaLanguage,
          highlight,
          editorTheme,
          tooltips({ parent: document.body }),
          EditorView.contentAttributes.of({
            "aria-label": "Database schema",
            spellcheck: "false",
            autocapitalize: "off",
            autocorrect: "off",
          }),
          keymap.of([
            { key: "Tab", run: acceptCompletion },
            ...defaultKeymap,
            ...historyKeymap,
          ]),
          autocompletion({
            override: [
              (context) =>
                schemaCompletions(
                  context.state.doc.toString(),
                  context.pos,
                  context.explicit,
                ),
            ],
            activateOnTypingDelay: 120,
          }),
          locked.current.of(EditorState.readOnly.of(false)),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) changed.current(update.state.doc.toString());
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
    if (view && view.state.doc.toString() !== value)
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: value },
      });
  }, [value]);
  useEffect(() => {
    editor.current?.dispatch({
      effects: locked.current.reconfigure(EditorState.readOnly.of(readOnly)),
    });
  }, [readOnly]);
  return <div className="schema-editor" ref={host} />;
});
