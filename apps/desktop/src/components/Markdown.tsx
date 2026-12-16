import { Fragment, memo, useMemo, useState } from "react";
import { markdown, type Block, type Inline } from "../lib/markdown";
import { Icon } from "./icons";
import { cx } from "./ui";

/**
 * An answer, drawn from its Markdown tree (never as HTML). Links are text with their address:
 * a model can invent one, so nothing here opens a page by a click.
 */
export const Markdown = memo(function Markdown({ text }: { text: string }) {
  const blocks = useMemo(() => markdown(text), [text]);
  return <div className="flex min-w-0 flex-col gap-3 text-[13.5px] leading-[1.65] text-ink"><Blocks blocks={blocks} /></div>;
});

function Blocks({ blocks }: { blocks: Block[] }) {
  return <>{blocks.map((b, i) => <BlockView key={i} b={b} />)}</>;
}

const HEADING = ["text-[18px]", "text-[16px]", "text-[14.5px]"];

function BlockView({ b }: { b: Block }) {
  switch (b.t) {
    case "p":
      return <p className="whitespace-pre-wrap [overflow-wrap:anywhere]"><Line parts={b.children} /></p>;
    case "h":
      // The page has its own headings; an answer's are text to a screen reader too, one level down.
      return <div role="heading" aria-level={Math.min(6, b.level + 2)} className={cx("mt-1 font-semibold leading-snug first:mt-0 [overflow-wrap:anywhere]", HEADING[b.level - 1] ?? "text-[13.5px]")}><Line parts={b.children} /></div>;
    case "code":
      return <Code lang={b.lang} text={b.text} />;
    case "list": {
      const items = b.items.map((item, i) => (
        <li key={i} className="pl-1 [overflow-wrap:anywhere]">
          <Line parts={item.children} />
          {item.sub.length > 0 && <div className="mt-1.5 flex flex-col gap-1.5"><Blocks blocks={item.sub} /></div>}
        </li>
      ));
      return b.ordered ? <ol start={b.start} className="num flex list-decimal flex-col gap-1.5 pl-6">{items}</ol> : <ul className="flex list-disc flex-col gap-1.5 pl-5">{items}</ul>;
    }
    case "quote":
      return <blockquote className="flex flex-col gap-2 rounded-[6px] bg-surface-2 px-4 py-2.5 text-ink-2"><Blocks blocks={b.children} /></blockquote>;
    case "table":
      return (
        <div className="max-w-full overflow-x-auto rounded-[6px] bg-surface-2">
          <table className="w-full text-[12.5px]">
            <thead><tr>{b.head.map((c, i) => <th key={i} className="px-3 py-2 text-left font-semibold"><Line parts={c} /></th>)}</tr></thead>
            <tbody>{b.rows.map((r, i) => <tr key={i} className="border-t border-line/60 align-top">{r.map((c, j) => <td key={j} className="px-3 py-2"><Line parts={c} /></td>)}</tr>)}</tbody>
          </table>
        </div>
      );
    case "hr":
      return <div role="separator" className="h-px bg-line" />;
  }
}

function Line({ parts }: { parts: Inline[] }) {
  return (
    <>
      {parts.map((p, i) => (
        <Fragment key={i}>
          {p.t === "text" ? p.text
            : p.t === "code" ? <code className="rounded-[4px] bg-surface-3 px-1 py-px font-mono text-[0.9em]">{p.text}</code>
            : p.t === "link" ? (p.text === p.href ? p.href : <>{p.text} <span className="text-ink-2">({p.href})</span></>)
            : p.t === "strong" ? <strong className="font-semibold"><Line parts={p.children} /></strong>
            : <em><Line parts={p.children} /></em>}
        </Fragment>
      ))}
    </>
  );
}

function Code({ lang, text }: { lang: string; text: string }) {
  return (
    <div className="min-w-0 overflow-hidden rounded-[6px] bg-surface-2">
      <div className="flex h-8 items-center justify-between gap-3 pl-3 pr-1 text-[11px] text-ink-3">
        <span className="font-mono">{lang || "text"}</span>
        <CopyButton text={text} />
      </div>
      <pre className="overflow-x-auto px-3 pb-3 font-mono text-[12px] leading-[1.6] text-ink">{text}</pre>
    </div>
  );
}

/** Copies a text; says so for a moment. */
export function CopyButton({ text, label = "Copy" }: { text: string; label?: string }) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch { /* clipboard unavailable: the text is selectable */ }
  };
  return (
    <button type="button" onClick={() => void copy()} className="inline-flex h-6 items-center gap-1 rounded-[4px] px-1.5 text-[11px] text-ink-2 hover:bg-surface-3 hover:text-ink">
      {copied ? <Icon.Check size={12} /> : <Icon.Copy size={12} />} {copied ? "Copied" : label}
    </button>
  );
}
