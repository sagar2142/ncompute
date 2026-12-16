import { lazy, Suspense, useCallback, useEffect, useState, type ReactNode } from "react";
import { BrandMark } from "./components/BrandMark";
import { Icon } from "./components/icons";
import { Avatar, Button, cx, Dot, Menu, MenuItem, Modal, Notice, pageWidth, StatusBadge, Toggle } from "./components/ui";
import { api } from "./lib/api";
import { useJobAlerts } from "./lib/jobAlerts";
import { AgentProvider, useAgent, usePoll, useTelemetry } from "./lib/store";
import { SidebarUpdate, UpdateDot, UpdateMemo, WhatsNew } from "./components/UpdateNotice";
import { useTrayFeedback } from "./components/Tray";
import { UpdateProvider, useUpdates, type UpdateInfo } from "./lib/updates";
import { HostGroupScreen, JoinInviteDialog, ReconnectScreen, useAccountName } from "./pages/Auth";
import { Home } from "./pages/Home";
import type { Step } from "./pages/Onboarding";
import { useInviteLink } from "./lib/inviteLinks";

/*
 * Pages load when they are needed, so the window opens with only Home's code; the rest follows
 * in idle time, and opening a page never waits for it.
 */
const later = {
  about: () => import("./pages/About"),
  aiChat: () => import("./pages/AiChat"),
  aiModels: () => import("./pages/AiModels"),
  aiTrain: () => import("./pages/AiTrain"),
  account: () => import("./pages/Account"),
  dashboard: () => import("./pages/Dashboard"),
  devices: () => import("./pages/Devices"),
  engine: () => import("./pages/Engine"),
  hardware: () => import("./pages/Hardware"),
  jobs: () => import("./pages/Workloads"),
  jobsTabs: () => import("./pages/JobsTabs"),
  migration: () => import("./pages/Migration"),
  onboarding: () => import("./pages/Onboarding"),
  performance: () => import("./pages/Performance"),
  rooms: () => import("./pages/Rooms"),
  security: () => import("./pages/Security"),
  sharing: () => import("./pages/Sharing"),
};
const About = lazy(() => later.about().then((m) => ({ default: m.About })));
const UpdateDialog = lazy(() => later.about().then((m) => ({ default: m.UpdateDialog })));
const AiChat = lazy(() => later.aiChat().then((m) => ({ default: m.AiChat })));
const AiModels = lazy(() => later.aiModels().then((m) => ({ default: m.AiModels })));
const AiTrain = lazy(() => later.aiTrain().then((m) => ({ default: m.AiTrain })));
const Account = lazy(() => later.account().then((m) => ({ default: m.Account })));
const Dashboard = lazy(() => later.dashboard().then((m) => ({ default: m.Dashboard })));
const Devices = lazy(() => later.devices().then((m) => ({ default: m.Devices })));
const Engine = lazy(() => later.engine().then((m) => ({ default: m.Engine })));
const Hardware = lazy(() => later.hardware().then((m) => ({ default: m.Hardware })));
const Workloads = lazy(() => later.jobs().then((m) => ({ default: m.Workloads })));
const Datasets = lazy(() => later.jobsTabs().then((m) => ({ default: m.Datasets })));
const SchedulesPage = lazy(() => later.jobsTabs().then((m) => ({ default: m.SchedulesPage })));
const Migration = lazy(() => later.migration().then((m) => ({ default: m.Migration })));
const Onboarding = lazy(() => later.onboarding().then((m) => ({ default: m.Onboarding })));
const Performance = lazy(() => later.performance().then((m) => ({ default: m.Performance })));
const Rooms = lazy(() => later.rooms().then((m) => ({ default: m.Rooms })));
const Security = lazy(() => later.security().then((m) => ({ default: m.Security })));
const Sharing = lazy(() => later.sharing().then((m) => ({ default: m.Sharing })));

/** Load the pages one after another while nothing else needs the processor. */
function useIdlePages() {
  useEffect(() => {
    const rest = Object.values(later);
    let task = 0;
    const next = () => {
      const load = rest.shift();
      if (load) void load().catch(() => undefined).then(() => (task = requestIdleCallback(next, { timeout: 4000 })));
    };
    task = requestIdleCallback(next, { timeout: 4000 });
    return () => {
      rest.length = 0;
      cancelIdleCallback(task);
    };
  }, []);
}

type PageId = "home" | "hardware" | "sharing" | "engine" | "rooms" | "devices" | "capacity" | "workloads" | "datasets" | "schedules" | "migration" | "chat" | "models" | "train" | "performance" | "account" | "security" | "about";

type SectionId = "home" | "run" | "ai" | "group" | "pc" | "settings";

/**
 * Task-first navigation (ADR-0010, updates 2026-12-02 and 2026-12-15): six sections in the sidebar, each with its pages as tabs.
 * Page ids stay the routing unit, so `go("devices/<id>")` and stored hashes keep working.
 */
const SECTIONS: { id: SectionId; label: string; hint: string; icon: (size: number) => ReactNode; pages: { id: PageId; label: string }[] }[] = [
  { id: "home", label: "Home", hint: "What is happening now", icon: (s) => <Icon.Home size={s} />, pages: [{ id: "home", label: "Overview" }] },
  {
    id: "run", label: "Run jobs", hint: "Start, follow and revisit work", icon: (s) => <Icon.Play size={s} />,
    pages: [{ id: "workloads", label: "Jobs" }, { id: "datasets", label: "Datasets" }, { id: "schedules", label: "Schedules" }, { id: "migration", label: "Move a job" }],
  },
  {
    id: "ai", label: "AI", hint: "Chat with models your group runs, and train your own", icon: (s) => <Icon.Sparkle size={s} />,
    pages: [{ id: "chat", label: "Chat" }, { id: "models", label: "Models" }, { id: "train", label: "Train" }],
  },
  {
    id: "group", label: "My group", hint: "Computers and people you share with", icon: (s) => <Icon.Group size={s} />,
    pages: [{ id: "devices", label: "Computers" }, { id: "rooms", label: "Groups & invites" }, { id: "capacity", label: "Capacity" }],
  },
  {
    id: "pc", label: "This PC", hint: "What this computer shares and how it is doing", icon: (s) => <Icon.Monitor size={s} />,
    pages: [{ id: "sharing", label: "Sharing" }, { id: "hardware", label: "Hardware" }, { id: "engine", label: "Engine" }, { id: "performance", label: "Performance" }],
  },
  {
    id: "settings", label: "Settings", hint: "Account, security and updates", icon: (s) => <Icon.Settings size={s} />,
    pages: [{ id: "account", label: "Account" }, { id: "security", label: "Security" }, { id: "about", label: "About & updates" }],
  },
];
const sectionOf = (p: PageId) => SECTIONS.find((s) => s.pages.some((x) => x.id === p))!;
const ALL_PAGES = SECTIONS.flatMap((s) => s.pages.map((p) => p.id));
const LEGACY: Record<string, PageId> = { dashboard: "capacity" };

function Logo({ compact }: { compact?: boolean }) {
  return (
    <div className="flex items-center gap-2.5">
      <BrandMark size={28} />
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
    return ALL_PAGES.includes(p) ? p : null;
  };
  try {
    return pick(window.location.hash.slice(1)) ?? pick(localStorage.getItem("nc-page")) ?? "home";
  } catch {
    return "home";
  }
}

function Shell() {
  const [page, setPage] = useState<PageId>(initialPage);
  // Each section reopens on the tab last used in it.
  const [lastIn, setLastIn] = useState<Partial<Record<SectionId, PageId>>>(() => {
    try {
      const v = JSON.parse(localStorage.getItem("nc-last-tab") ?? "{}") as Partial<Record<SectionId, PageId>>;
      return Object.fromEntries(Object.entries(v).filter(([, p]) => ALL_PAGES.includes(p as PageId)));
    } catch {
      return {};
    }
  });
  // Bumped on every navigation so a page opened again (e.g. another computer) remounts.
  const [visit, setVisit] = useState(0);
  const [theme, setTheme] = useTheme();
  const { status, offline } = useAgent();
  useIdlePages();
  // First run (never connected to a group): the guided setup, kept until its last step.
  const [firstRun, setFirstRun] = useState<boolean | null>(null);
  const [hosting, setHosting] = useState(false);
  const narrow = useMedia("(max-width: 1120px)");
  const [pinnedOpen, setPinnedOpen] = useState(false);
  const collapsed = narrow && !pinnedOpen;
  // On a small window the opened sidebar lies over the page instead of squeezing it.
  const small = useMedia("(max-width: 860px)");
  const over = small && pinnedOpen;
  const updates = useUpdates();
  const [updating, setUpdating] = useState<UpdateInfo | null>(null);
  // An invite link (`ncompute://join/<code>`) that opened the app or was clicked while it runs.
  const [invite, clearInvite] = useInviteLink();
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
    setLastIn((prev) => {
      const next = { ...prev, [sectionOf(id).id]: id };
      try {
        localStorage.setItem("nc-last-tab", JSON.stringify(next));
      } catch {
        /* ignore */
      }
      return next;
    });
    if (narrow) setPinnedOpen(false);
    try {
      localStorage.setItem("nc-page", id);
    } catch {
      /* ignore */
    }
  }, [narrow]);
  const openGroups = useCallback(() => go("rooms"), [go]);
  useJobAlerts(status?.control_plane.signed_in_as);
  const trayFeedback = useTrayFeedback(openGroups);

  if (!status) return <><Starting reason={offline} />{trayFeedback}</>;
  const cp = status.control_plane;
  if (preview || firstRun)
    return (
      <><Suspense fallback={null}><Onboarding
        initial={preview ?? "welcome"}
        joinCode={invite}
        onDone={() => {
          clearInvite();
          setFirstRun(false);
          go("home");
        }}
      /></Suspense>{trayFeedback}</>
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
  if (!cp.signed_in_as)
    return <><ReconnectScreen inviteCode={invite} onDone={() => { clearInvite(); go("home"); }} onHost={() => setHosting(true)} />{trayFeedback}</>;

  const section = sectionOf(page);
  return (
    <div className={cx("relative grid h-full overflow-hidden", over ? "grid-cols-[minmax(0,1fr)] pl-[64px]" : "grid-cols-[auto_minmax(0,1fr)]")}>
      {over && <div className="absolute inset-0 z-30 bg-black/45" onMouseDown={() => setPinnedOpen(false)} aria-hidden />}
      <aside className={cx("flex h-full min-h-0 flex-col bg-side text-side-ink", collapsed ? "w-[64px]" : "w-[236px]", over && "absolute inset-y-0 left-0 z-40 shadow-2xl")}>
        <div className={cx("flex h-14 shrink-0 items-center", collapsed ? "justify-center" : "justify-between px-4")}>
          <Logo compact={collapsed} />
          {narrow && !collapsed && (
            <button onClick={() => setPinnedOpen(false)} className="rounded-[4px] p-1 text-side-muted hover:bg-side-2 hover:text-side-ink" aria-label="Collapse sidebar">
              <Icon.Sidebar size={15} />
            </button>
          )}
        </div>
        <div className={cx("shrink-0 pb-2 pt-1", collapsed ? "px-2" : "px-3")}>
          <button
            onClick={() => go("workloads")}
            title={collapsed ? "Run a job" : undefined}
            className={cx(
              "flex w-full items-center justify-center rounded-[6px] bg-accent text-[13px] font-medium text-accent-fg transition-colors hover:bg-accent-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--accent)]",
              collapsed ? "h-10" : "h-9 gap-2",
            )}
          >
            <Icon.Play size={collapsed ? 16 : 13} />
            {!collapsed && "Run a job"}
          </button>
        </div>
        <nav aria-label="Sections" className={cx("min-h-0 flex-1 overflow-y-auto overflow-x-hidden pb-3 pt-2", collapsed ? "px-2" : "px-3")}>
          {SECTIONS.map((s) => {
            const active = section.id === s.id;
            return (
              <button
                key={s.id}
                onClick={() => go(lastIn[s.id] ?? s.pages[0]!.id)}
                aria-current={active ? "page" : undefined}
                title={collapsed ? s.label : s.hint}
                className={cx(
                  "group relative mb-0.5 flex w-full items-center rounded-[6px] text-left text-[13px] transition-colors",
                  collapsed ? "h-10 justify-center" : "gap-2.5 px-2.5 py-2",
                  active ? "bg-side-2 font-medium text-side-ink" : "text-side-muted hover:bg-side-2/60 hover:text-side-ink",
                )}
              >
                {active && <span className="absolute inset-y-1.5 left-0 w-[3px] rounded-[1px] bg-[var(--ok)]" aria-hidden />}
                <span className={active ? "text-[var(--ok)]" : "text-side-muted group-hover:text-side-ink"}>{s.icon(collapsed ? 18 : 16)}</span>
                {!collapsed && s.label}
                {s.id === "settings" && <UpdateDot className={collapsed ? "absolute right-2 top-2" : "ml-auto"} />}
              </button>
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
        <TopBar go={go} section={section.label} tab={section.pages.length > 1 ? section.pages.find((p) => p.id === page)!.label : null} />
        {section.pages.length > 1 && <SectionTabs pages={section.pages} page={page} go={go} />}
        <main className="min-h-0 flex-1 overflow-y-auto overflow-x-hidden [scrollbar-gutter:stable]">
          <Suspense fallback={null}>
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
          {page === "workloads" && <Workloads key={visit} go={go} />}
          {page === "datasets" && <Datasets go={go} />}
          {page === "schedules" && <SchedulesPage go={go} />}
          {page === "migration" && <Migration go={go} />}
          {page === "chat" && <AiChat key={visit} go={go} />}
          {page === "models" && <AiModels go={go} />}
          {page === "train" && <AiTrain key={visit} go={go} />}
          </Suspense>
        </main>
      </div>
      <UpdateMemo onOpen={openUpdate} />
      <WhatsNew />
      {trayFeedback}
      {updating && <Suspense fallback={null}><UpdateDialog info={updating} onClose={() => setUpdating(null)} /></Suspense>}
      {invite && (
        <JoinInviteDialog
          code={invite}
          onClose={clearInvite}
          onJoined={() => {
            clearInvite();
            go("rooms");
          }}
        />
      )}
    </div>
  );
}

/** The pages of the current section, as tabs under the top bar (arrow keys move between them). */
function SectionTabs({ pages, page, go }: { pages: { id: PageId; label: string }[]; page: PageId; go: (p: string) => void }) {
  const move = (dir: number) => {
    const i = pages.findIndex((p) => p.id === page);
    const next = pages[(i + dir + pages.length) % pages.length]!;
    go(next.id);
    requestAnimationFrame(() => document.getElementById(`tab-${next.id}`)?.focus());
  };
  return (
    // The page below keeps room for its scrollbar; the same room here keeps the two in line.
    <div className="shrink-0 overflow-hidden border-b border-line bg-bg [scrollbar-gutter:stable]">
      <div role="tablist" aria-label="Pages in this section" className={cx(pageWidth, "flex")}
        onKeyDown={(e) => {
          if (e.key === "ArrowRight") { e.preventDefault(); move(1); }
          if (e.key === "ArrowLeft") { e.preventDefault(); move(-1); }
        }}>
        {pages.map((p) => {
          const active = p.id === page;
          return (
            <button
              key={p.id}
              id={`tab-${p.id}`}
              role="tab"
              aria-selected={active}
              tabIndex={active ? 0 : -1}
              onClick={() => go(p.id)}
              className={cx(
                "relative mr-5 h-10 min-w-0 truncate text-[13px] transition-colors last:mr-0",
                active ? "font-medium text-ink" : "text-ink-2 hover:text-ink",
              )}
            >
              {p.label}
              {active && <span className="absolute inset-x-0 bottom-0 h-[2px] rounded-[1px] bg-accent" aria-hidden />}
            </button>
          );
        })}
      </div>
    </div>
  );
}

/** On its own, so a new reading every two seconds does not redraw the whole window. */
function Health() {
  const { latest } = useTelemetry();
  return latest ? <StatusBadge state={latest.health.overall} size="md" /> : null;
}

/** Always visible: where you are, health, the sharing switch, the emergency stop, the account. */
function TopBar({ go, section, tab }: { go: (p: string) => void; section: string; tab: string | null }) {
  const { status, refreshStatus } = useAgent();
  const { name, email } = useAccountName();
  const policy = usePoll(() => api.sharing(), 4000, [], "sharing");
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
    <header className="z-20 flex h-14 shrink-0 items-center justify-between gap-3 border-b border-line bg-bg px-4 sm:gap-4 sm:px-8">
      <div className="flex min-w-0 items-center gap-2 text-[13px]">
        <span className={cx("truncate", tab ? "hidden text-ink-3 md:inline" : "font-medium text-ink")}>{section}</span>
        {tab && <span className="hidden shrink-0 text-ink-3 md:inline"><Icon.ChevronRight size={12} /></span>}
        {tab && <span className="truncate font-medium text-ink">{tab}</span>}
      </div>
      <div className="flex shrink-0 items-center gap-3">
        <span className="hidden text-xs text-ink-2 lg:inline">{status?.device_name}</span>
        <Health />
        <div className="flex h-8 items-center gap-2.5 rounded-[6px] bg-surface px-2.5"
          title={on && status?.owner_busy ? "Shared work is held back while you use this computer (This PC → Sharing)" : undefined}>
          <span className={cx("text-xs font-medium", on ? "text-ink" : "text-ink-2")}>
            {!on ? "Paused" : status?.owner_busy ? (status.owner_busy.includes("game mode") ? "Game mode" : "You're active") : "Sharing"}
          </span>
          <Toggle checked={on} onChange={toggle} label="Share this computer" disabled={!policy.data} />
        </div>
        <Button variant="stop" aria-label="Stop everything" onClick={() => { setStopError(null); setStopping(true); }} title="Stop every job here and turn sharing off">
          <Icon.Stop size={13} /> <span className="hidden md:inline">Stop everything</span>
        </Button>
        <Menu
          trigger={(open) => (
            <button className={cx("flex h-8 items-center gap-2 rounded-[6px] px-1.5 text-left", open ? "bg-surface-3" : "hover:bg-surface-3")} aria-label="Account menu">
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
      {slow && reason && <p className="max-w-[520px] rounded-[6px] bg-surface-2 px-3 py-2 font-mono text-[11px] text-ink-3">{reason}</p>}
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
