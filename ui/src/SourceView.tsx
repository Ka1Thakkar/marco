import { javascript } from "@codemirror/lang-javascript";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { EditorState } from "@codemirror/state";
import {
  Decoration,
  EditorView,
  GutterMarker,
  gutter,
  lineNumbers,
} from "@codemirror/view";
import { tags } from "@lezer/highlight";
import { useLayoutEffect, useRef } from "react";

export interface SourceProps {
  text: string;
  line: number;
  marks: number[];
  file: string;
  side: string;
  onJump?: (line: number) => void;
  ops: { t: string; a?: number; b?: number; s: string }[] | null;
}
const colors = HighlightStyle.define([
  { tag: tags.keyword, color: "var(--tk)" },
  { tag: tags.string, color: "var(--ts)" },
  { tag: tags.number, color: "var(--tn)" },
  { tag: tags.comment, color: "var(--tc)", fontStyle: "italic" },
  { tag: tags.function(tags.variableName), color: "var(--tf)" },
  { tag: tags.typeName, color: "var(--tt)" },
  { tag: tags.propertyName, color: "var(--tp)" },
  { tag: tags.punctuation, color: "var(--to)" },
]);
class Marker extends GutterMarker {
  constructor(
    private number: number,
    private label: string,
    private write = false,
  ) {
    super();
  }
  toDOM() {
    const el = document.createElement("span");
    el.textContent = this.label;
    if (this.write) {
      el.dataset.jump = String(this.number);
      el.className = "write-marker";
      el.title = "Show the write on this line";
    }
    return el;
  }
}
function extensions(props: SourceProps) {
  const decorations = [];
  const doc = EditorState.create({ doc: props.text }).doc;
  for (let n = 1; n <= props.text.split("\n").length; n++) {
    const classes = [
      n === props.line ? "source-hit" : "",
      props.ops?.[n - 1]?.t === "+"
        ? "source-add"
        : props.ops?.[n - 1]?.t === "-"
          ? "source-rem"
          : "",
    ]
      .filter(Boolean)
      .join(" ");
    if (classes)
      decorations.push(
        Decoration.line({ class: classes }).range(doc.line(n).from),
      );
  }
  return [
    EditorState.readOnly.of(true),
    EditorView.editable.of(false),
    javascript({ typescript: true, jsx: true }),
    syntaxHighlighting(colors),
    props.ops
      ? gutter({
          class: "diff-numbers",
          lineMarker(view, line) {
            const op = props.ops![view.state.doc.lineAt(line.from).number - 1];
            return new Marker(0, `${op.a ?? ""}\t${op.b ?? ""} ${op.t}`);
          },
        })
      : lineNumbers(),
    gutter({
      class: "write-gutter",
      lineMarker(view, line) {
        const n = view.state.doc.lineAt(line.from).number;
        return props.marks.includes(n) ? new Marker(n, "•", true) : null;
      },
    }),
    EditorView.decorations.of(Decoration.set(decorations)),
    EditorView.theme({
      "&": {
        fontSize: "12px",
        backgroundColor: "var(--canvas)",
        color: "var(--ink)",
      },
      ".cm-content": { fontFamily: "var(--mono)", padding: "8px 0 30px" },
      ".cm-gutters": {
        backgroundColor: "var(--canvas)",
        color: "var(--faint)",
        border: "none",
      },
      ".cm-scroller": {
        fontFamily: "var(--mono)",
        lineHeight: "20px",
        overflow: "auto",
      },
      ".cm-line": { paddingLeft: "10px" },
    }),
  ];
}
export function SourceView(props: SourceProps) {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView>(null);
  const selected = useRef<number>(null);
  useLayoutEffect(() => {
    const scroll = view.current?.scrollDOM;
    const top = scroll?.scrollTop ?? 0,
      left = scroll?.scrollLeft ?? 0;
    const state = EditorState.create({
      doc: props.text,
      extensions: extensions(props),
    });
    if (!view.current)
      view.current = new EditorView({ state, parent: host.current! });
    else view.current.setState(state);
    view.current.scrollDOM.scrollTop = top;
    view.current.scrollDOM.scrollLeft = left;
    if (
      props.line &&
      props.line !== selected.current &&
      props.line <= state.doc.lines
    ) {
      view.current.dispatch({
        effects: EditorView.scrollIntoView(state.doc.line(props.line).from, {
          y: "center",
        }),
      });
    }
    selected.current = props.line;
  }, [
    props.text,
    props.line,
    props.file,
    props.side,
    JSON.stringify(props.marks),
    JSON.stringify(props.ops),
  ]);
  useLayoutEffect(
    () => () => {
      view.current?.destroy();
      view.current = null;
    },
    [],
  );
  return (
    <div
      className="source-editor"
      ref={host}
      onClick={(e) => {
        const marker = (e.target as HTMLElement).closest<HTMLElement>(
          ".write-marker",
        );
        if (marker?.dataset.jump) props.onJump?.(Number(marker.dataset.jump));
      }}
    />
  );
}
