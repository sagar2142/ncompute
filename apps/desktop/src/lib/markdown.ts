/**
 * The part of Markdown chat models write: paragraphs, headings, lists, quotes, code, tables and
 * bold/italic/code/links in a line. It gives a tree to draw, never HTML, so nothing in an
 * answer can run or load anything. Text still being written is read the same way: a code block
 * without its end yet is a code block.
 */

export type Inline =
  | { t: "text"; text: string }
  | { t: "code"; text: string }
  | { t: "strong" | "em"; children: Inline[] }
  | { t: "link"; text: string; href: string };

export type Block =
  | { t: "p"; children: Inline[] }
  | { t: "h"; level: number; children: Inline[] }
  | { t: "code"; lang: string; text: string }
  | { t: "list"; ordered: boolean; start: number; items: ListItem[] }
  | { t: "quote"; children: Block[] }
  | { t: "table"; head: Inline[][]; rows: Inline[][][] }
  | { t: "hr" };

export interface ListItem { children: Inline[]; sub: Block[] }

const FENCE = /^( {0,3})(`{3,}|~{3,})\s*([\w+#.-]*)[^`]*$/;
const ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/;
const HEADING = /^ {0,3}(#{1,6})\s+(.*?)\s*#*$/;
const RULE = /^ {0,3}([-*_])(\s*\1){2,}\s*$/;

export function inline(src: string): Inline[] {
  const out: Inline[] = [];
  let plain = "";
  const flush = () => {
    if (plain) out.push({ t: "text", text: plain });
    plain = "";
  };
  let i = 0;
  while (i < src.length) {
    const rest = src.slice(i);
    let m: RegExpExecArray | null;
    if ((m = /^\\([\\`*_{}[\]()#+\-.!|<>~])/.exec(rest))) {
      plain += m[1];
    } else if ((m = /^(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)/.exec(rest))) {
      flush();
      out.push({ t: "code", text: m[2]!.trim() || m[2]! });
    } else if ((m = /^(\*\*|__)(?=\S)([\s\S]*?\S)\1/.exec(rest)) && (m[1] === "**" || wordEdge(src, i, m[0].length))) {
      flush();
      out.push({ t: "strong", children: inline(m[2]!) });
    } else if ((m = /^(\*|_)(?=[^\s*_])((?:[^*_]|\*\*[^*]+\*\*)*?[^\s*_])\1(?!\1)/.exec(rest)) && (m[1] === "*" || wordEdge(src, i, m[0].length))) {
      flush();
      out.push({ t: "em", children: inline(m[2]!) });
    } else if ((m = /^\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/.exec(rest))) {
      flush();
      out.push({ t: "link", text: m[1]!, href: m[2]! });
    } else {
      plain += src[i];
      i++;
      continue;
    }
    i += m[0].length;
  }
  flush();
  return out;
}

/** `_` marks only at the edge of a word: snake_case_names stay as they are. */
function wordEdge(src: string, at: number, length: number): boolean {
  return !/\w/.test(src[at - 1] ?? "") && !/\w/.test(src[at + length] ?? "");
}

const cells = (line: string) => line.trim().replace(/^\||\|$/g, "").split("|").map((c) => inline(c.trim()));

export function markdown(src: string): Block[] {
  return blocks(src.replace(/\r\n?/g, "\n").split("\n"));
}

function blocks(lines: string[]): Block[] {
  const out: Block[] = [];
  let para: string[] = [];
  const flush = () => {
    if (para.length) out.push({ t: "p", children: inline(para.join("\n")) });
    para = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const fence = FENCE.exec(line);
    if (fence) {
      flush();
      const code: string[] = [];
      const end = new RegExp(`^ {0,3}${fence[2]![0]}{${fence[2]!.length},}\\s*$`);
      for (i++; i < lines.length && !end.test(lines[i]!); i++) code.push(lines[i]!.replace(new RegExp(`^ {0,${fence[1]!.length}}`), ""));
      out.push({ t: "code", lang: fence[3]!, text: code.join("\n") });
      continue;
    }
    if (!line.trim()) {
      flush();
      continue;
    }
    const heading = HEADING.exec(line);
    if (heading) {
      flush();
      out.push({ t: "h", level: heading[1]!.length, children: inline(heading[2]!) });
      continue;
    }
    if (RULE.test(line)) {
      flush();
      out.push({ t: "hr" });
      continue;
    }
    if (/^ {0,3}>/.test(line)) {
      flush();
      const quote: string[] = [];
      for (; i < lines.length && /^ {0,3}>/.test(lines[i]!); i++) quote.push(lines[i]!.replace(/^ {0,3}> ?/, ""));
      i--;
      out.push({ t: "quote", children: blocks(quote) });
      continue;
    }
    const item = ITEM.exec(line);
    if (item && (para.length === 0 || !/^\d/.test(item[2]!) || /^1[.)]/.test(item[2]!))) {
      flush();
      const [list, next] = readList(lines, i, item[1]!.length);
      out.push(list);
      i = next - 1;
      continue;
    }
    if (line.includes("|") && /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/.test(lines[i + 1] ?? "") && (lines[i + 1] ?? "").includes("|")) {
      flush();
      const head = cells(line);
      const rows: Inline[][][] = [];
      for (i += 2; i < lines.length && lines[i]!.includes("|") && lines[i]!.trim(); i++) rows.push(cells(lines[i]!));
      i--;
      out.push({ t: "table", head, rows });
      continue;
    }
    para.push(line.trim());
  }
  flush();
  return out;
}

/** A list starting at `at`, whose markers stand at `indent`; what is indented further belongs to its item. */
function readList(lines: string[], at: number, indent: number): [Block, number] {
  const first = ITEM.exec(lines[at]!)!;
  const ordered = /^\d/.test(first[2]!);
  const items: ListItem[] = [];
  let i = at;
  while (i < lines.length) {
    const m = ITEM.exec(lines[i]!);
    if (!m || m[1]!.length < indent || m[1]!.length > indent + 1 || /^\d/.test(m[2]!) !== ordered) break;
    const text = [m[3]!];
    const sub: string[] = [];
    for (i++; i < lines.length; i++) {
      const line = lines[i]!;
      if (!line.trim()) {
        // A blank line ends the list unless the next one still belongs to it.
        const next = lines[i + 1];
        if (next === undefined || !(/^\s/.test(next) && next.trim()) && !ITEM.test(next)) break;
        if (ITEM.test(next) && ITEM.exec(next)![1]!.length <= indent + 1) {
          i++;
          break;
        }
        sub.push("");
        continue;
      }
      const deeper = /^\s*/.exec(line)![0].length > indent + 1;
      if (ITEM.test(line) && !deeper) break;
      if (!deeper && (FENCE.test(line) || HEADING.test(line) || sub.length)) break;
      if (sub.length || ITEM.test(line) || FENCE.test(line)) sub.push(line);
      else text.push(line.trim());
    }
    const cut = Math.min(...sub.filter((l) => l.trim()).map((l) => /^\s*/.exec(l)![0].length));
    items.push({ children: inline(text.join("\n")), sub: sub.length ? blocks(sub.map((l) => l.slice(cut))) : [] });
    if (i < lines.length && !lines[i]!.trim()) break;
  }
  return [{ t: "list", ordered, start: ordered ? Number.parseInt(first[2]!, 10) : 1, items }, i];
}
