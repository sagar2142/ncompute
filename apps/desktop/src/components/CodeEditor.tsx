import { useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Icon } from "./icons";
import { cx } from "./ui";

/**
 * A plain code editor: line numbers, Tab indents, Esc then Tab leaves the editor (so the
 * keyboard is never trapped). No syntax colouring: the code is what runs, nothing hidden.
 */
export function CodeEditor({ file, language, value, onChange, aside, hint, indent = 4, minHeight = 420 }: {
  file: string;
  language: string;
  value: string;
  onChange: (v: string) => void;
  aside?: ReactNode;
  hint?: ReactNode;
  indent?: number;
  minHeight?: number;
}) {
  const area = useRef<HTMLTextAreaElement>(null);
  const gutter = useRef<HTMLDivElement>(null);
  const [tabLeaves, setTabLeaves] = useState(false);
  const help = useId();
  const lines = value.split("\n").length;
  const pad = " ".repeat(indent);

  function key(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key === "Escape") return setTabLeaves(true);
    if (e.key !== "Tab" || tabLeaves || e.ctrlKey || e.altKey || e.metaKey) return;
    e.preventDefault();
    const ta = e.currentTarget;
    const { selectionStart: start, selectionEnd: end } = ta;
    const lineStart = value.lastIndexOf("\n", start - 1) + 1;
    if (e.shiftKey || start !== end) {
      // Indent or outdent every selected line.
      const lineEnd = value.indexOf("\n", end - (end > start && value[end - 1] === "\n" ? 1 : 0));
      const stop = lineEnd === -1 ? value.length : lineEnd;
      const block = value.slice(lineStart, stop).split("\n");
      const next = block.map((l) => (e.shiftKey ? l.replace(new RegExp(`^ {1,${indent}}`), "") : pad + l)).join("\n");
      onChange(value.slice(0, lineStart) + next + value.slice(stop));
      requestAnimationFrame(() => ta.setSelectionRange(lineStart, lineStart + next.length));
      return;
    }
    onChange(value.slice(0, start) + pad + value.slice(end));
    requestAnimationFrame(() => ta.setSelectionRange(start + indent, start + indent));
  }

  return (
    <section className="panel flex min-w-0 flex-col overflow-hidden focus-within:ring-2 focus-within:ring-accent/40" aria-label={`${file} editor`}>
      <div className="flex min-h-12 items-center gap-3 border-b border-line/40 px-4 py-2">
        <span className="flex items-center gap-2 rounded-[4px] bg-surface-3 px-2 py-1 font-mono text-xs text-ink">
          <Icon.Code size={13} /> {file}
        </span>
        <span className="text-xs text-ink-3">{language}</span>
        <span className="num text-xs text-ink-3">· {lines} {lines === 1 ? "line" : "lines"}</span>
        {aside && <div className="ml-auto flex items-center gap-2">{aside}</div>}
      </div>
      <div className="relative min-h-0 flex-1 bg-surface-2" style={{ minHeight }}>
        <div className="absolute inset-0 flex">
        <div ref={gutter} aria-hidden className="num w-12 shrink-0 select-none overflow-hidden py-3 pr-3 text-right font-mono text-[12px] leading-5 text-ink-3">
          {Array.from({ length: lines }, (_, i) => <div key={i}>{i + 1}</div>)}
          <div className="h-8" />
        </div>
        <textarea
          ref={area}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          onKeyDown={key}
          onFocus={() => setTabLeaves(false)}
          onScroll={(e) => { if (gutter.current) gutter.current.scrollTop = e.currentTarget.scrollTop; }}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          wrap="off"
          aria-label={`${file} (${language})`}
          aria-describedby={help}
          className="min-w-0 flex-1 resize-none bg-transparent py-3 pl-1 pr-4 font-mono text-[12px] leading-5 text-ink outline-none [tab-size:4] focus-visible:outline-none"
        />
        </div>
      </div>
      <div className="flex items-center justify-between gap-3 px-4 py-2 text-[11px] text-ink-3">
        <span className="min-w-0">{hint}</span>
        <span id={help} className={cx("shrink-0", tabLeaves && "text-ink-2")}>{tabLeaves ? "Tab now moves to the next field" : "Tab indents · Esc, then Tab, leaves the editor"}</span>
      </div>
    </section>
  );
}
