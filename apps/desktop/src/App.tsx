import { useCallback, useEffect, useState, type ReactNode } from "react";
import { Icon } from "./components/icons";
import { Avatar, Button, cx, Dot, Menu, MenuItem, Modal, Notice, StatusBadge, Toggle } from "./components/ui";
import { api } from "./lib/api";
import { AgentProvider, useAgent, usePoll } from "./lib/store";
import { SidebarUpdate, UpdateDot, UpdateMemo, WhatsNew } from "./components/UpdateNotice";
import { useTrayFeedback } from "./components/Tray";
import { UpdateProvider, useUpdates, type UpdateInfo } from "./lib/updates";
import { About, UpdateDialog } from "./pages/About";
import { Account } from "./pages/Account";
import { HostGroupScreen, ReconnectScreen, useAccountName } from "./pages/Auth";
import { Dashboard } from "./pages/Dashboard";
import { Devices } from "./pages/Devices";
import { Engine } from "./pages/Engine";
import { Hardware } from "./pages/Hardware";
import { Home } from "./pages/Home";
import { Migration } from "./pages/Migration";
import { Onboarding, type Step } from "./pages/Onboarding";
import { Performance } from "./pages/Performance";
import { Rooms } from "./pages/Rooms";
import { Security } from "./pages/Security";
import { Sharing } from "./pages/Sharing";
import { Workloads } from "./pages/Workloads";

type PageId = "home" | "hardware" | "sharing" | "engine" | "rooms" | "devices" | "capacity" | "workloads" | "migration" | "performance" | "account" | "security" | "about";

const NAV: { id: PageId; label: string; icon: (size: number) => ReactNode; group: string }[] = [
  { id: "home", label: "Home", icon: (s) => <Icon.Home size={s} />, group: "" },
  { id: "hardware", label: "Hardware", icon: (s) => <Icon.Chip size={s} />, group: "This computer" },
  { id: "sharing", label: "Resource sharing", icon: (s) => <Icon.Sliders size={s} />, group: "This computer" },
  { id: "engine", label: "Engine", icon: (s) => <Icon.Engine size={s} />, group: "This computer" },
  { id: "rooms", label: "Groups", icon: (s) => <Icon.Group size={s} />, group: "Group" },
  { id: "devices", label: "Computers", icon: (s) => <Icon.Devices size={s} />, group: "Group" },
  { id: "capacity", label: "Capacity", icon: (s) => <Icon.Chart size={s} />, group: "Group" },
  { id: "workloads", label: "Jobs", icon: (s) => <Icon.Jobs size={s} />, group: "Work" },
  { id: "migration", label: "Migration", icon: (s) => <Icon.Move size={s} />, group: "Work" },
  { id: "performance", label: "Performance", icon: (s) => <Icon.Bolt size={s} />, group: "Insights" },
  { id: "account", label: "Account", icon: (s) => <Icon.User size={s} />, group: "Settings" },
  { id: "security", label: "Security", icon: (s) => <Icon.Shield size={s} />, group: "Settings" },
  { id: "about", label: "About & updates", icon: (s) => <Icon.Info size={s} />, group: "Settings" },
];
const LEGACY: Record<string, PageId> = { dashboard: "capacity" };

function Logo({ compact }: { compact?: boolean }) {
  return (
    <div className="flex items-center gap-2.5">
      <svg width="28" height="28" viewBox="0 0 32 32" aria-hidden className="shrink-0">
        <rect width="32" height="32" rx="7" fill="var(--accent)" />
        <path d="M9 23V9l14 14V9" stroke="#fff" strokeWidth="3" fill="none" strokeLinecap="round" strokeLinejoin="round" />
      </svg>
      {!compact && (
        <div className="leading-tight">
          <div className="text-[14px] font-semibold tracking-[-0.01em] text-side-ink">Ncompute</div>
          <div className="text-[11px] text-side-muted">Shared compute</div>
        </div>
      )}
    </div>
  );
}

type Theme = "system" | "light" | "dark";
function useTheme(): [Theme, (t: Theme) => void] {
  const [theme, setTheme] = useState<Theme>(() => {
    try {
      return (localStorage.getItem("nc-theme") as Theme) || "system";
    } catch {
      return "system";
    }
  });
  useEffect(() => {
    const root = document.documentElement;
    if (theme === "system") root.removeAttribute("data-theme");
    else root.setAttribute("data-theme", theme);
    try {
      localStorage.setItem("nc-theme", theme);
    } catch {
      /* storage unavailable: theme still applies for this session */
    }
  }, [theme]);
  return [theme, setTheme];
}

function useMedia(query: string): boolean {
  const [m, setM] = useState(() => window.matchMedia(query).matches);
  useEffect(() => {
    const q = window.matchMedia(query);
    const f = () => setM(q.matches);
    q.addEventListener("change", f);
    return () => q.removeEventListener("change", f);
  }, [query]);
  return m;
}

function initialPage(): PageId {
  const pick = (v: string | null): PageId | null => {
    if (!v) return null;
    const head = v.split("/")[0]!;
    const p = (LEGACY[head] ?? head) as PageId;
    return NAV.some((n) => n.id === p) ? p : null;
  };
  try {
    return pick(window.location.hash.slice(1)) ?? pick(localStorage.getItem("nc-page")) ?? "home";
  } catch {
    return "home";
  }
}

function Shell() {
  const [page, setPage] = useState<PageId>(initialPage);
  // Bumped on every navigation so a page opened again (e.g. another computer) remounts.
  const [visit, setVisit] = useState(0);
  const [theme, setTheme] = useTheme();
  const { status, latest, offline } = useAgent();
  // First run (never connected to a group): the guided setup, kept until its last step.
  const [firstRun, setFirstRun] = useState<boolean | null>(null);
  const [hosting, setHosting] = useState(false);
  const narrow = useMedia("(max-width: 1120px)");
  const [pinnedOpen, setPinnedOpen] = useState(false);
  const collapsed = narrow && !pinnedOpen;
  const updates = useUpdates();
  const [updating, setUpdating] = useState<UpdateInfo | null>(null);
  const openUpdate = () => setUpdating(updates.available);
  // Development only: `?onboarding=<step>` previews the first-run flow.
  const preview = import.meta.env.DEV ? (new URLSearchParams(window.location.search).get("onboarding") as Step | null) : null;

  useEffect(() => {
    if (status && firstRun === null) setFirstRun(!status.control_plane.signed_in_as && !status.control_plane.url);
  }, [status, firstRun]);

  /** `page` or `page/detail` (e.g. `devices/<id>` opens that computer). */
  const go = useCallback((p: string) => {
    const [head, detail] = p.split("/");
    const id = (LEGACY[head!] ?? head) as PageId;
    window.history.replaceState(null, "", detail ? `#${id}/${detail}` : `#${id}`);
    setPage(id);
    setVisit((v) => v + 1);
    if (narrow) setPinnedOpen(false);
    try {
      localStorage.setItem("nc-page", id);
    } catch {
      /* ignore */
    }
  }, [narrow]);
  const openGroups = useCallback(() => go("rooms"), [go]);
  const trayFeedback = useTrayFeedback(openGroups);

  if (!status) return <><Starting reason={offline} />{trayFeedback}</>;
  const cp = status.control_plane;
  if (preview || firstRun)
    return (
      <><Onboarding
        initial={preview ?? "welcome"}
        onDone={() => {
          setFirstRun(false);
          go("home");
        }}
      />{trayFeedback}</>
    );
  if (hosting) return (
    <><HostGroupScreen
      onBack={() => setHosting(false)}
      onDone={() => {
        setHosting(false);
        go("home");
      }}
    />{trayFeedback}</>
  );
  if (!cp.signed_in_as) return <><ReconnectScreen onDone={() => go("home")} onHost={() => setHosting(true)} />{trayFeedback}</>;

  let groupShown: string | null = null;
  return (
    <div className="grid h-full grid-cols-[auto_minmax(0,1fr)] overflow-hidden">
      <aside className={cx("flex h-full min-h-0 flex-col bg-side text-side-ink transition-[width] duration-200", collapsed ? "w-[64px]" : "w-[236px]")}>
        <div className={cx("flex h-14 shrink-0 items-center", collapsed ? "justify-center" : "justify-between px-4")}>
          <Logo compact={collapsed} />
          {narrow && !collapsed && (
            <button onClick={() => setPinnedOpen(false)} className="rounded-[4px] p-1 text-side-muted hover:bg-side-2 hover:text-side-ink" aria-label="Collapse sidebar">
              <Icon.Sidebar size={15} />
            </button>
          )}
        </div>
        <nav className={cx("min-h-0 flex-1 overflow-y-auto overflow-x-hidden pb-3", collapsed ? "px-2" : "px-3")}>
          {NAV.map((n) => {
            const header = n.group !== groupShown ? n.group : null;
            groupShown = n.group;
            const active = page === n.id;
            return (
              <div key={n.id}>
                {header && (collapsed ? <div className="mx-2 my-2 border-t border-white/10" /> : <div className="px-2.5 pb-1 pt-4 text-[10px] font-semibold uppercase tracking-[0.08em] text-side-muted">{header}</div>)}
                <button
                  onClick={() => go(n.id)}
                  aria-current={active ? "page" : undefined}
                  title={collapsed ? n.label : undefined}
                  className={cx(
                    "group relative flex w-full items-center rounded-[6px] text-left text-[13px] transition-colors",
                    collapsed ? "h-10 justify-center" : "gap-2.5 px-2.5 py-[7px]",
                    active ? "bg-side-2 font-medium text-side-ink" : "text-side-muted hover:bg-side-2/60 hover:text-side-ink",
                  )}
                >
                  {active && <span className="absolute inset-y-1.5 left-0 w-[3px] rounded-[1px] bg-[var(--ok)]" aria-hidden />}
                  <span className={active ? "text-[var(--ok)]" : "text-side-muted group-hover:text-side-ink"}>{n.icon(collapsed ? 18 : 16)}</span>
                  {!collapsed && n.label}
                  {n.id === "about" && <UpdateDot className={collapsed ? "absolute right-2 top-2" : "ml-auto"} />}
                </button>
              </div>
            );
          })}
        </nav>
        <SidebarUpdate collapsed={collapsed} onOpen={openUpdate} />
        <div className={cx("flex shrink-0 flex-col gap-2 border-t border-white/10 py-3 text-[11px]", collapsed ? "items-center px-2" : "px-4")}>
          {collapsed ? (
            <>
              <span title={offline ? "Agent offline" : `Agent v${status.agent_version}`}>
                <Dot tone={offline ? "critical" : "ok"} />
              </span>
              <span title={cp.connected ? "Group host connected" : "Group host reconnecting"}>
                <Dot tone={cp.connected ? "ok" : "na"} />
              </span>
              <button onClick={() => setPinnedOpen(true)} className="mt-1 rounded-[4px] p-1.5 text-side-muted hover:bg-side-2 hover:text-side-ink" aria-label="Expand sidebar" title="Expand sidebar">
                <Icon.Sidebar size={15} />
              </button>
            </>
          ) : (
            <>
              <div className="flex items-center justify-between">
                <span className="flex items-center gap-2 text-side-muted">
                  <Dot tone={offline ? "critical" : "ok"} /> Agent
                </span>
                <span className="text-side-ink">{offline ? "offline" : `v${status.agent_version}`}</span>
              </div>
              <div className="flex items-center justify-between">
                <span className="flex items-center gap-2 text-side-muted">
                  <Dot tone={cp.connected ? "ok" : "na"} /> Group host
                </span>
                <span className="text-side-ink">{cp.connected ? "connected" : "reconnecting"}</span>
              </div>
              <div className="mt-1 flex gap-0.5 rounded-[6px] bg-side-2/70 p-0.5" role="radiogroup" aria-label="Theme">
                {(
                  [
                    ["system", <Icon.Monitor size={13} />],
                    ["light", <Icon.Sun size={13} />],
                    ["dark", <Icon.Moon size={13} />],
                  ] as [Theme, ReactNode][]
                ).map(([t, icon]) => (
                  <button
                    key={t}
                    role="radio"
                    aria-checked={theme === t}
                    aria-label={t}
                    title={t[0]!.toUpperCase() + t.slice(1)}
                    onClick={() => setTheme(t)}
                    className={cx("flex flex-1 items-center justify-center rounded-[4px] py-1", theme === t ? "bg-side text-side-ink shadow" : "text-side-muted hover:text-side-ink")}
                  >
                    {icon}
                  </button>
                ))}
              </div>
            </>
          )}
        </div>
      </aside>

      <div className="flex min-h-0 min-w-0 flex-col overflow-hidden">
        <TopBar health={latest?.health.overall ?? null} go={go} page={NAV.find((n) => n.id === page)!} />
        <main className="min-h-0 flex-1 overflow-y-auto overflow-x-hidden [scrollbar-gutter:stable]">
          {page === "home" && <Home go={go} />}
          {page === "capacity" && <Dashboard go={go} />}
          {page === "hardware" && <Hardware />}
          {page === "devices" && <Devices key={visit} go={go} />}
          {page === "rooms" && <Rooms go={go} />}
          {page === "sharing" && <Sharing />}
          {page === "engine" && <Engine />}
          {page === "performance" && <Performance />}
          {page === "account" && <Account />}
          {page === "security" && <Security />}
          {page === "about" && <About onUpdate={openUpdate} />}
          {page === "workloads" && <Workloads go={go} />}
          {page === "migration" && <Migration go={go} />}
        </main>
      </div>
      <UpdateMemo onOpen={openUpdate} />
      <WhatsNew />
      {trayFeedback}
      {updating && <UpdateDialog info={updating} onClose={() => setUpdating(null)} />}
    </div>
  );
}

/** Always visible: where you are, health, the sharing switch, the emergency stop, the account. */
function TopBar({ health, go, page }: { health: Parameters<typeof StatusBadge>[0]["state"]; go: (p: string) => void; page: (typeof NAV)[number] }) {
  const { status, refreshStatus } = useAgent();
  const { name, email } = useAccountName();
  const policy = usePoll(() => api.sharing(), 4000);
  const [stopping, setStopping] = useState(false);
  const [stopPending, setStopPending] = useState(false);
  const [stopError, setStopError] = useState<string | null>(null);
  const [sharingError, setSharingError] = useState<string | null>(null);
  const [signingOut, setSigningOut] = useState(false);
  const [result, setResult] = useState<string | null>(null);
  const on = !!policy.data?.enabled;
  const toggle = async (v: boolean) => {
    if (!policy.data) return;
    try {
      await api.saveSharing({ ...policy.data, enabled: v });
    } catch (error) {
      setSharingError(error instanceof Error ? error.message : String(error));
    }
    await policy.refresh();
  };
  return (
    <header className="z-20 flex h-14 shrink-0 items-center justify-between gap-4 border-b border-line bg-bg px-6">
      <div className="flex min-w-0 items-center gap-2 text-[13px]">
        {page.group && <span className="hidden truncate text-ink-3 sm:inline">{page.group}</span>}
        {page.group && <Icon.ChevronRight size={12} />}
        <span className="truncate font-medium text-ink">{page.label}</span>
      </div>
      <div className="flex shrink-0 items-center gap-3">
        <span className="hidden text-xs text-ink-2 lg:inline">{status?.device_name}</span>
        {health && <StatusBadge state={health} size="md" />}
        <div className="flex h-8 items-center gap-2.5 rounded-[6px] border border-line-strong bg-surface px-2.5">
          <span className={cx("text-xs font-medium", on ? "text-ink" : "text-ink-2")}>{on ? "Sharing" : "Paused"}</span>
          <Toggle checked={on} onChange={toggle} label="Share this computer" disabled={!policy.data} />
        </div>
        <Button variant="stop" aria-label="Stop everything" onClick={() => { setStopError(null); setStopping(true); }} title="Stop every job here and turn sharing off">
          <Icon.Stop size={13} /> <span className="hidden md:inline">Stop everything</span>
        </Button>
        <Menu
          trigger={(open) => (
            <button className={cx("flex h-8 items-center gap-2 rounded-[6px] border px-1.5 text-left", open ? "border-line-strong bg-surface-2" : "border-transparent hover:bg-surface-2")} aria-label="Account menu">
              <Avatar name={name} size={24} />
              <span className="hidden max-w-[140px] truncate text-xs font-medium text-ink xl:inline">{name}</span>
              <Icon.ChevronDown size={12} />
            </button>
          )}
        >
          {(close) => (
            <>
              <div className="flex items-center gap-3 border-b border-line px-2.5 pb-2.5 pt-1.5">
                <Avatar name={name} size={32} />
                <div className="min-w-0">
                  <div className="truncate text-[13px] font-semibold text-ink">{name}</div>
                  <div className="truncate text-xs text-ink-2">{email}</div>
                </div>
              </div>
              <div className="pt-1">
                <MenuItem
                  icon={<Icon.User size={15} />}
                  onClick={() => {
                    close();
                    go("account");
                  }}
                >
                  Account
                </MenuItem>
                <MenuItem
                  icon={<Icon.Shield size={15} />}
                  onClick={() => {
                    close();
                    go("security");
                  }}
                >
                  Security
                </MenuItem>
                <MenuItem
                  danger
                  icon={<Icon.SignOut size={15} />}
                  onClick={() => {
                    close();
                    setSigningOut(true);
                  }}
                >
                  Disconnect
                </MenuItem>
              </div>
            </>
          )}
        </Menu>
      </div>
      {stopping && (
        <Modal
          title="Stop everything on this computer?"
          onClose={stopPending ? undefined : () => setStopping(false)}
          footer={
            <>
              <Button disabled={stopPending} onClick={() => setStopping(false)}>Cancel</Button>
              <Button
                variant="stop"
                disabled={stopPending}
                onClick={async () => {
                  setStopPending(true);
                  setStopError(null);
                  try {
                    const r = await api.emergencyStop();
                    setStopping(false);
                    setResult(`Stopped ${r.stopped_workloads} job(s). Sharing is off.`);
                    await policy.refresh();
                  } catch (error) {
                    setStopError(error instanceof Error ? error.message : String(error));
                  } finally {
                    setStopPending(false);
                  }
                }}
              >
                {stopPending ? "Stopping…" : "Stop now"}
              </Button>
            </>
          }
        >
          <p className="text-[13px] leading-relaxed text-ink-2">
            This stops local jobs and pauses sharing. Eligible jobs can resume on other computers using their last checkpoint.
          </p>
          {stopError && <div className="mt-3"><Notice tone="error">{stopError}</Notice></div>}
        </Modal>
      )}
      {signingOut && (
        <Modal
          title="Disconnect this computer?"
          onClose={() => setSigningOut(false)}
          footer={
            <>
              <Button onClick={() => setSigningOut(false)}>Cancel</Button>
              <Button
                variant="danger"
                onClick={async () => {
                  setSigningOut(false);
                  await api.signOut().catch(() => undefined);
                  await refreshStatus();
                }}
              >
                Disconnect
              </Button>
            </>
          }
        >
          <p className="text-[13px] leading-relaxed text-ink-2">
            {status?.control_plane.local_host
              ? "Sharing pauses. You can reconnect from the next screen to manage your group."
              : "Sharing pauses and this computer leaves the group view. Paste the join code again to reconnect."}
          </p>
        </Modal>
      )}
      {result && (
        <Modal title="Stopped" onClose={() => setResult(null)} footer={<Button onClick={() => setResult(null)}>OK</Button>}>
          <p className="text-[13px] text-ink-2">{result}</p>
        </Modal>
      )}
      {sharingError && (
        <Modal title="Sharing settings" onClose={() => setSharingError(null)} footer={<Button onClick={() => setSharingError(null)}>OK</Button>}>
          <Notice tone="error">{sharingError}</Notice>
        </Modal>
      )}
    </header>
  );
}

function Starting({ reason }: { reason: string | null }) {
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    const t = setTimeout(() => setSlow(true), 20000);
    return () => clearTimeout(t);
  }, []);
  return (
    <div className="flex h-full flex-col items-center justify-center gap-5 bg-bg px-8 text-center">
      <svg width="48" height="48" viewBox="0 0 32 32" aria-hidden>
        <rect width="32" height="32" rx="7" fill="var(--accent)" />
        <path d="M9 23V9l14 14V9" stroke="#fff" strokeWidth="3" fill="none" strokeLinecap="round" strokeLinejoin="round" />
      </svg>
      <div>
        <div className="flex items-center justify-center gap-2 text-[15px] font-semibold text-ink">
          <Icon.Spinner size={16} /> Starting Ncompute
        </div>
        <p className="mt-1.5 max-w-[440px] text-[13px] text-ink-2">
          {slow ? "This is taking longer than usual. The background service may not be running." : "Starting the background service on this computer…"}
        </p>
      </div>
      {slow && reason && <p className="max-w-[520px] rounded-[6px] border border-line bg-surface-2 px-3 py-2 font-mono text-[11px] text-ink-3">{reason}</p>}
    </div>
  );
}

export default function App() {
  return (
    <AgentProvider>
      <UpdateProvider>
        <Shell />
      </UpdateProvider>
    </AgentProvider>
  );
}
