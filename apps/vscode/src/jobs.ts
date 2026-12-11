// The Jobs view: your groups' recent jobs, refreshed while the view is visible (every few
// seconds while one is active). Finished jobs are fetched once; only active ones again.
import * as vscode from "vscode";
import { Agent, AgentError } from "./agent";
import { describe, type Group, type JobView, TERMINAL } from "./project";
import { serviceKind } from "./services";

interface HistoryItem { id: string; state: string; created_at: string }
interface Child { id: string; kind: string; partition: number | null; state: string; lease_holder_name: string | null; fraction: number | null; error: string | null }

export type Node =
  | { kind: "group"; group: Group }
  | { kind: "job"; job: JobView; group: Group }
  | { kind: "child"; child: Child; parent: JobView; index: number }
  | { kind: "problem"; message: string };

const ACTIVE_EVERY_MS = 3000;
const IDLE_EVERY_MS = 20000;
const HISTORY = 30;

export class JobsProvider implements vscode.TreeDataProvider<Node>, vscode.Disposable {
  private readonly changed = new vscode.EventEmitter<Node | undefined>();
  readonly onDidChangeTreeData = this.changed.event;
  private groups: Group[] = [];
  private jobs = new Map<string, JobView[]>();
  private readonly cache = new Map<string, JobView>();
  private problem: string | null = null;
  private timer: NodeJS.Timeout | undefined;
  private visible = false;
  private loading: Promise<void> | null = null;
  /** Called after each refresh with every job shown (the status bar counts the active ones). */
  onRefreshed: (jobs: JobView[]) => void = () => {};

  constructor(private readonly agent: Agent) {}

  setVisible(visible: boolean) {
    this.visible = visible;
    if (visible) void this.refresh();
    else this.schedule();
  }

  /** Fetch now (a refresh already under way is shared). */
  refresh(): Promise<void> {
    this.loading ??= this.load().finally(() => {
      this.loading = null;
      this.schedule();
    });
    return this.loading;
  }

  /** A job the extension just started or changed: show it at once. */
  async remember(jobId: string) {
    this.cache.delete(jobId);
    await this.refresh();
  }

  private schedule() {
    clearTimeout(this.timer);
    const active = [...this.jobs.values()].flat().some((j) => !TERMINAL.has(j.state));
    // Hidden: still check now and then while a job runs, for the status bar.
    if (!this.visible && !active) return;
    this.timer = setTimeout(() => void this.refresh(), active ? ACTIVE_EVERY_MS : IDLE_EVERY_MS);
  }

  private async load() {
    try {
      this.groups = await this.agent.request<Group[]>("GET", "/v1/rooms");
      const next = new Map<string, JobView[]>();
      for (const g of this.groups) {
        const items = await this.agent.request<HistoryItem[]>("GET", `/v1/rooms/${g.id}/job-history?limit=${HISTORY}`);
        const views = await Promise.all(items.map((i) => this.view(i)));
        next.set(g.id, views.filter((v): v is JobView => v !== null));
      }
      this.jobs = next;
      const shown = new Set([...next.values()].flat().map((j) => j.id));
      for (const id of this.cache.keys()) if (!shown.has(id)) this.cache.delete(id);
      this.problem = this.groups.length ? null : "Join or create a group in the Ncompute app first.";
    } catch (e) {
      this.problem = e instanceof AgentError && e.status === 401 ? "Sign in to the Ncompute app first." : e instanceof Error ? e.message : String(e);
      this.jobs = new Map();
    }
    this.changed.fire(undefined);
    this.onRefreshed([...this.jobs.values()].flat());
  }

  private async view(item: HistoryItem): Promise<JobView | null> {
    const known = this.cache.get(item.id);
    if (known && TERMINAL.has(known.state) && known.state === item.state) return known;
    try {
      const v = await this.agent.request<JobView>("GET", `/v1/jobs/${item.id}`);
      this.cache.set(v.id, v);
      return v;
    } catch {
      return known ?? null;
    }
  }

  dispose() {
    clearTimeout(this.timer);
    this.changed.dispose();
  }

  allJobs(): JobView[] {
    return [...this.jobs.values()].flat();
  }

  getChildren(node?: Node): Node[] {
    if (!node) {
      if (this.problem) return [{ kind: "problem", message: this.problem }];
      const [only] = this.groups;
      if (this.groups.length === 1 && only) return this.jobNodes(only);
      return this.groups.map((group) => ({ kind: "group", group }));
    }
    if (node.kind === "group") return this.jobNodes(node.group);
    if (node.kind === "job") {
      const children = (node.job as JobView & { children?: Child[] }).children ?? [];
      return children.map((child, index) => ({ kind: "child", child, parent: node.job, index }));
    }
    return [];
  }

  private jobNodes(group: Group): Node[] {
    return (this.jobs.get(group.id) ?? []).map((job) => ({ kind: "job", job, group }));
  }

  getTreeItem(node: Node): vscode.TreeItem {
    if (node.kind === "problem") {
      const item = new vscode.TreeItem(node.message);
      item.iconPath = new vscode.ThemeIcon("info");
      return item;
    }
    if (node.kind === "group") {
      const item = new vscode.TreeItem(node.group.name, vscode.TreeItemCollapsibleState.Expanded);
      item.iconPath = new vscode.ThemeIcon("organization");
      item.contextValue = "group";
      return item;
    }
    if (node.kind === "child") return childItem(node.child, node.parent);
    return jobItem(node.job);
  }
}

function stateIcon(state: string, serving: boolean, stopping: boolean): vscode.ThemeIcon {
  if (stopping) return new vscode.ThemeIcon("loading~spin");
  if (serving) return new vscode.ThemeIcon("radio-tower", new vscode.ThemeColor("charts.green"));
  switch (state) {
    case "RUNNING":
    case "CHECKPOINTING":
    case "MIGRATING":
      return new vscode.ThemeIcon("sync~spin");
    case "SUCCEEDED":
      return new vscode.ThemeIcon("pass", new vscode.ThemeColor("testing.iconPassed"));
    case "FAILED":
      return new vscode.ThemeIcon("error", new vscode.ThemeColor("testing.iconFailed"));
    case "CANCELLED":
      return new vscode.ThemeIcon("circle-slash");
    default:
      return new vscode.ThemeIcon("clock");
  }
}

function age(stamp?: string): string {
  if (!stamp) return "";
  const s = Math.max(0, (Date.now() - Date.parse(stamp)) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return `${Math.floor(s / 86400)} d ago`;
}

/** Words the view's menus match on (package.json, view/item/context). */
export function contextOf(job: JobView): string {
  const done = TERMINAL.has(job.state);
  const service = !!job.spec.service;
  const words = ["job", done ? "done" : "active", service ? "service" : "batch"];
  if (service && job.state === "RUNNING" && !job.stopping) words.push("serving");
  if (job.state === "SUCCEEDED") words.push("succeeded");
  return words.join(" ");
}

function jobItem(job: JobView): vscode.TreeItem {
  const children = (job as JobView & { children?: Child[] }).children ?? [];
  const item = new vscode.TreeItem(job.name, children.length ? vscode.TreeItemCollapsibleState.Collapsed : vscode.TreeItemCollapsibleState.None);
  item.id = job.id;
  const kind = serviceKind(job);
  const serving = !!kind && job.state === "RUNNING" && !job.stopping;
  const what = serving ? (job.lease_holder_name ? `Serving on ${job.lease_holder_name}` : "Serving") : describe(job);
  item.description = `${what} · ${age(job.created_at)}`;
  item.iconPath = stateIcon(job.state, serving, !!job.stopping);
  item.contextValue = contextOf(job);
  const tip = new vscode.MarkdownString(undefined, true);
  tip.appendMarkdown(`**${escape(job.name)}**\n\n`);
  tip.appendMarkdown(`${escape(describe(job))}\n\n`);
  if (kind) tip.appendMarkdown(`${kind === "notebook" ? "Notebook" : kind === "model" ? "Shared AI model" : "Service"} on port ${job.spec.service?.port}\n\n`);
  tip.appendMarkdown(`ID \`${job.id}\`  \nBy ${escape((job as JobView & { submitter_email?: string }).submitter_email ?? "")}`);
  item.tooltip = tip;
  item.command = { command: "ncompute.showLog", title: "Show Log", arguments: [{ kind: "job", job }] };
  return item;
}

function childItem(child: Child, parent: JobView): vscode.TreeItem {
  const label = child.kind === "reduce" ? "Combine" : child.partition != null ? `Part ${child.partition + 1}` : child.kind;
  const item = new vscode.TreeItem(label);
  item.id = child.id;
  const where = child.lease_holder_name ? ` on ${child.lease_holder_name}` : "";
  const pct = child.fraction != null && child.state === "RUNNING" ? ` (${Math.round(child.fraction * 100)}%)` : "";
  item.description = `${child.state.charAt(0)}${child.state.slice(1).toLowerCase()}${where}${pct}${child.error ? `: ${child.error}` : ""}`;
  item.iconPath = stateIcon(child.state, false, false);
  item.contextValue = TERMINAL.has(child.state) ? "child done" : "child active";
  item.command = { command: "ncompute.showLog", title: "Show Log", arguments: [{ kind: "job", job: { id: child.id, name: `${parent.name} · ${label}`, state: child.state, spec: {} } }] };
  return item;
}

function escape(s: string): string {
  return s.replace(/[\\`*_{}[\]()#+\-.!|<>]/g, "\\$&");
}
