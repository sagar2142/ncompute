// Packages a job imports (ADR-0029): typed as a list in the job editor, or taken from the
// project folder's requirements.txt / package.json.
import type { PackageKind, Packages } from "./types";

/** The manifest the folder brings for this kind of job, if any. */
export const MANIFEST: Record<PackageKind, string> = { python: "requirements.txt", node: "package.json" };

/** "pandas, numpy==2.1.3" or one per line → the names (commas and blanks separate them). */
export function packageNames(text: string): string[] {
  return text.split(/[\s,]+/).map(name => name.trim()).filter(Boolean);
}

/** A first check before submitting (the group host checks fully). Returns a message, or null. */
export function packageProblem(kind: PackageKind, names: string[]): string | null {
  const registry = kind === "python" ? "PyPI" : "the npm registry";
  for (const name of names) {
    if (name.startsWith("-") || name.includes("://") || /^[./~]/.test(name)) return `${name}: only package names and versions from ${registry}.`;
  }
  return names.length > 200 ? "At most 200 packages." : null;
}

/** The job setting for typed names: Python requirements, or a package.json for Node.js. */
export function packagesFromNames(kind: PackageKind, names: string[]): Packages | null {
  if (!names.length) return null;
  if (kind === "python") return { kind, manifest: `${names.join("\n")}\n` };
  const dependencies: Record<string, string> = {};
  for (const name of names) {
    const at = name.indexOf("@", 1); // a scoped name starts with @
    dependencies[at < 0 ? name : name.slice(0, at)] = at < 0 ? "latest" : name.slice(at + 1) || "latest";
  }
  return { kind, manifest: `${JSON.stringify({ private: true, dependencies }, null, 2)}\n` };
}

/** Names to show in the editor for a job's packages (a rerun). */
export function namesFromPackages(p: Packages | null | undefined): string {
  if (!p) return "";
  if (p.kind === "python") {
    return p.manifest.split("\n").map(line => line.replace(/(^|\s)#.*$/, "").trim()).filter(Boolean).join("\n");
  }
  try {
    const deps = (JSON.parse(p.manifest) as { dependencies?: Record<string, string> }).dependencies ?? {};
    return Object.entries(deps).map(([name, version]) => (version === "latest" ? name : `${name}@${version}`)).join("\n");
  } catch { return ""; }
}
