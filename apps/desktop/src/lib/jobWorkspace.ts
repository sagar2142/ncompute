import type { BatchItem, JobPlan, ParameterValue } from "./types";

export const MAX_FILES = 512;
export const MAX_FILE_BYTES = 8 * 1024 * 1024;
export const MAX_ITEMS = 256;
const MAX_PLAN_BYTES = 128 * 1024;
const ignored = new Set([".git", ".svn", ".hg", ".ssh", ".aws", ".codex", ".venv", "venv", "node_modules", "__pycache__"]);
export const imageFile = /\.(?:png|jpe?g|gif|webp|bmp|tiff?|heic|ico|avif)$/i;
export type DraftFile = { path: string; file: File };

export function folderFiles(files: FileList, imagesOnly: boolean): { reviewed: DraftFile[]; skipped: number } {
  const reviewed: DraftFile[] = [];
  let skipped = 0;
  for (const file of files) {
    const path = file.webkitRelativePath.split("/").slice(1).join("/") || file.name;
    if (excluded(path) || (imagesOnly && !imageFile.test(path))) skipped++;
    else reviewed.push({ path, file });
  }
  return { reviewed: reviewed.sort((a, b) => a.path.localeCompare(b.path)), skipped };
}

function excluded(path: string): boolean {
  return path.split("/").some(part => ignored.has(part.toLowerCase()) || /^\.env(?:\.|$)/i.test(part))
    || /\.(?:pem|key|pfx|p12)$/i.test(path);
}

export async function droppedFiles(items: DataTransferItemList, files: FileList, imagesOnly: boolean) {
  const roots = Array.from(items, item => item.webkitGetAsEntry?.()).filter((entry): entry is FileSystemEntry => !!entry);
  if (!roots.length) return folderFiles(files, imagesOnly);
  const reviewed: DraftFile[] = [];
  let skipped = 0;
  let traversed = 0;
  async function visit(entry: FileSystemEntry, path: string): Promise<void> {
    if (++traversed > 4096) throw new Error("This folder has too many entries. Choose a smaller folder.");
    if (path && excluded(path)) { skipped++; return; }
    if (entry.isDirectory) {
      const reader = (entry as FileSystemDirectoryEntry).createReader();
      for (;;) {
        const children = await new Promise<FileSystemEntry[]>((resolve, reject) => reader.readEntries(resolve, reject));
        if (!children.length) break;
        for (const child of children) await visit(child, path ? `${path}/${child.name}` : child.name);
      }
    } else if (entry.isFile) {
      if (imagesOnly && !imageFile.test(path)) { skipped++; return; }
      const file = await new Promise<File>((resolve, reject) => (entry as FileSystemFileEntry).file(resolve, reject));
      reviewed.push({ path, file });
    }
  }
  for (const root of roots) await visit(root, roots.length === 1 && root.isDirectory ? "" : root.name);
  return { reviewed: reviewed.sort((a, b) => a.path.localeCompare(b.path)), skipped };
}

export async function encodeFiles(list: DraftFile[]): Promise<Record<string, string>> {
  if (list.length > MAX_FILES || list.reduce((total, { file }) => total + file.size, 0) > MAX_FILE_BYTES) {
    throw new Error("Select up to 512 files totaling 8 MiB.");
  }
  const encoded: Record<string, string> = Object.create(null);
  for (const { path, file } of list) {
    if (Object.hasOwn(encoded, path)) throw new Error(`Duplicate file path ${path}.`);
    encoded[path] = base64(await file.arrayBuffer());
  }
  return encoded;
}

export function base64(buffer: ArrayBuffer) {
  const bytes = new Uint8Array(buffer);
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x4000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x4000));
  return btoa(binary);
}

export function csvItems(text: string): BatchItem[] {
  if (new TextEncoder().encode(text).length > MAX_PLAN_BYTES) throw new Error("Choose a CSV of up to 128 KiB.");
  const input = text.replace(/^\uFEFF/, "");
  const records: string[][] = [];
  let fields: string[] = [];
  let field = "";
  let state: "start" | "plain" | "quoted" | "closed" = "start";
  const endField = () => { fields.push(field); field = ""; state = "start"; };
  const endRecord = () => {
    const blankLine = fields.length === 0 && state === "start";
    endField();
    if (!blankLine) records.push(fields);
    fields = [];
    if (records.length > MAX_ITEMS + 1) throw new Error("A batch supports up to 256 rows.");
  };
  for (let i = 0; i < input.length; i++) {
    const c = input[i];
    if (state === "quoted") {
      if (c === '"' && input[i + 1] === '"') { field += '"'; i++; }
      else if (c === '"') state = "closed";
      else field += c;
    } else if (c === ",") endField();
    else if (c === "\n" || c === "\r") {
      if (c === "\r" && input[i + 1] === "\n") i++;
      endRecord();
    } else if (c === '"' && state === "start") state = "quoted";
    else if (c === '"' || state === "closed") throw new Error("Check the CSV quoting near row " + (records.length + 1) + ".");
    else { field += c; state = "plain"; }
  }
  if (state === "quoted") throw new Error("A quoted CSV field never closes.");
  if (field || fields.length || state === "closed") endRecord();
  const [header, ...rows] = records;
  const headings = header?.map(column => column.trim()) ?? [];
  if (!headings.length || headings.some(column => !column) || new Set(headings).size !== headings.length) {
    throw new Error("Give every CSV column a unique name in the first row.");
  }
  if (!rows.length) throw new Error("Add at least one data row to the CSV.");
  return rows.map((row, i) => {
    if (row.length !== headings.length) throw new Error(`CSV row ${i + 2} has ${row.length} fields. Expected ${headings.length}.`);
    return { kind: "row", values: Object.fromEntries(headings.map((key, column) => [key, row[column]!])) };
  });
}

export type ParameterDraft = { name: string; values: string };

export function sweepPlan(rows: ParameterDraft[]): { plan: JobPlan; count: number } {
  const parameters = new Map<string, ParameterValue[]>();
  let count = 1;
  for (const row of rows) {
    const name = row.name.trim();
    if (!/^[A-Za-z_][A-Za-z0-9_]{0,47}$/.test(name) || parameters.has(name)) {
      throw new Error("Use unique parameter names with letters, digits, or underscores.");
    }
    let values: unknown;
    try { values = JSON.parse(row.values); }
    catch { throw new Error(`Enter a JSON list of values for ${name}, such as [1, 2, 3].`); }
    if (!Array.isArray(values) || !values.length || values.some(v => v !== null && !["string", "number", "boolean"].includes(typeof v)
      || (typeof v === "number" && !Number.isFinite(v)))) {
      throw new Error(`Use numbers, text, true, false, or null for ${name}.`);
    }
    parameters.set(name, values);
    count *= values.length;
    if (count > MAX_ITEMS) throw new Error("Reduce the number of values to at most 256 trials.");
  }
  if (!parameters.size || parameters.size > 16) throw new Error("Use 1–16 sweep parameters.");
  return { plan: { kind: "sweep", parameters: Object.fromEntries(parameters) }, count };
}

export function planLabel(plan: JobPlan, index: number): string {
  if (plan.kind === "batch") {
    const item = plan.items[index];
    if (item?.kind === "file") return item.path;
    // The row's first values identify it, also in a rerun of some rows.
    const values = item ? Object.entries(item.values).slice(0, 2).map(([name, value]) => `${name} = ${value}`).join(", ") : "";
    return values || `Row ${index + 1}`;
  }
  const names = Object.keys(plan.parameters).sort();
  const labels: string[] = [];
  if (plan.trials) index = plan.trials[index] ?? index;
  for (const name of names.reverse()) {
    const values = plan.parameters[name]!;
    labels.unshift(`${name} = ${JSON.stringify(values[index % values.length])}`);
    index = Math.floor(index / values.length);
  }
  return labels.join(", ");
}

export function saveJobFile(path: string, data: string) {
  const bytes = Uint8Array.from(atob(data), c => c.charCodeAt(0));
  saveBlob(path, new Blob([bytes], { type: "application/octet-stream" }));
}

export function saveJobText(path: string, text: string) {
  saveBlob(path, new Blob([text], { type: "text/plain;charset=utf-8" }));
}

function saveBlob(path: string, blob: Blob) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = path.split("/").at(-1) || "job-output";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 30000);
}
