import { useEffect, useState, type ReactNode } from "react";
import { cx, Dot, StatusBadge } from "./components/ui";
import { AgentProvider, useAgent } from "./lib/store";
import { Dashboard } from "./pages/Dashboard";
import { Devices } from "./pages/Devices";
import { Hardware } from "./pages/Hardware";
import { NotYet } from "./pages/NotYet";
import { Performance } from "./pages/Performance";
import { Rooms } from "./pages/Rooms";
import { Security } from "./pages/Security";
import { Sharing } from "./pages/Sharing";

type PageId = "dashboard" | "hardware" | "devices" | "rooms" | "sharing" | "workloads" | "migration" | "performance" | "security";

const NAV: { id: PageId; label: string; icon: ReactNode; group: string }[] = [
  { id: "dashboard", label: "Dashboard", icon: <I d="M2 2h5v5H2zM9 2h5v3H9zM9 7h5v7H9zM2 9h5v5H2z" />, group: "Overview" },
  { id: "hardware", label: "Hardware", icon: <I d="M4 4h8v8H4zM6 1v3M10 1v3M6 12v3M10 12v3M1 6h3M1 10h3M12 6h3M12 10h3" />, group: "Overview" },
  { id: "devices", label: "Devices", icon: <I d="M2 3h12v8H2zM5 14h6M8 11v3" />, group: "Cluster" },
  { id: "rooms", label: "Compute rooms", icon: <I d="M2 6l6-4 6 4v8H2zM6 14v-4h4v4" />, group: "Cluster" },
  { id: "sharing", label: "Resource sharing", icon: <I d="M3 4h10M3 8h10M3 12h10M6 2v4M10 6v4M7 10v4" />, group: "Cluster" },
  { id: "workloads", label: "Workloads", icon: <I d="M2 4h12M2 8h12M2 12h7" />, group: "Compute" },
  { id: "migration", label: "Migration", icon: <I d="M2 5h9l-3-3M14 11H5l3 3" />, group: "Compute" },
  { id: "performance", label: "Performance", icon: <I d="M2 13l4-5 3 3 5-7" />, group: "Compute" },
  { id: "security", label: "Security", icon: <I d="M8 1l6 2v5c0 3.5-2.6 6-6 7-3.4-1-6-3.5-6-7V3z" />, group: "Admin" },
];

function I({ d }: { d: string }) {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
      <path d={d} />
    </svg>
  );
}

function Logo() {
  return (
    <div className="flex items-center gap-2.5">
      <svg width="26" height="26" viewBox="0 0 32 32" aria-hidden>
        <rect width="32" height="32" rx="7" fill="var(--accent)" />
        <path d="M9 23V9l14 14V9" stroke="#fff" strokeWidth="3" fill="none" strokeLinecap="round" strokeLinejoin="round" />
      </svg>
      <div className="leading-tight">
        <div className="text-[14px] font-semibold tracking-[-0.01em] text-side-ink">Ncompute</div>
        <div className="text-[11px] text-side-muted">Elastic Compute</div>
      </div>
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

function Shell() {
  const [page, setPage] = useState<PageId>(() => {
    const fromHash = window.location.hash.slice(1) as PageId;
    if (NAV.some((n) => n.id === fromHash)) return fromHash;
    try {
      return (localStorage.getItem("nc-page") as PageId) || "dashboard";
    } catch {
      return "dashboard";
    }
  });
  const [theme, setTheme] = useTheme();
  const { status, latest, offline } = useAgent();
  const go = (p: string) => {
    setPage(p as PageId);
    window.history.replaceState(null, "", `#${p}`);
    try {
      localStorage.setItem("nc-page", p);
    } catch {
      /* ignore */
    }
  };

  let groupShown = "";
  return (
    <div className="flex h-full">
      <aside className="flex w-[232px] shrink-0 flex-col bg-side text-side-ink">
        <div className="px-4 pb-4 pt-5">
          <Logo />
        </div>
        <nav className="flex-1 overflow-y-auto px-2">
          {NAV.map((n) => {
            const header = n.group !== groupShown ? n.group : null;
            groupShown = n.group;
            return (
              <div key={n.id}>
                {header && <div className="px-2.5 pb-1 pt-4 text-[10px] font-semibold uppercase tracking-[0.08em] text-side-muted">{header}</div>}
                <button
                  onClick={() => go(n.id)}
                  aria-current={page === n.id ? "page" : undefined}
                  className={cx(
                    "flex w-full items-center gap-2.5 rounded-md px-2.5 py-1.5 text-left text-[13px] transition-colors",
                    page === n.id ? "bg-side-2 text-side-ink" : "text-side-muted hover:bg-side-2/60 hover:text-side-ink",
                  )}
                >
                  <span className={page === n.id ? "text-[var(--ok)]" : ""}>{n.icon}</span>
                  {n.label}
                </button>
              </div>
            );
          })}
        </nav>
        <div className="flex flex-col gap-2 border-t border-white/10 px-4 py-3 text-[11px]">
          <div className="flex items-center justify-between">
            <span className="flex items-center gap-2 text-side-muted">
              <Dot tone={offline ? "critical" : "ok"} /> Local agent
            </span>
            <span className="text-side-ink">{offline ? "offline" : status ? `v${status.agent_version}` : "…"}</span>
          </div>
          <div className="flex items-center justify-between">
            <span className="flex items-center gap-2 text-side-muted">
              <Dot tone={status?.control_plane.connected ? "ok" : "na"} /> Control plane
            </span>
            <span className="text-side-ink">{status?.control_plane.connected ? "connected" : status?.control_plane.signed_in_as ? "reconnecting" : "signed out"}</span>
          </div>
          <div className="mt-1 flex gap-1" role="radiogroup" aria-label="Theme">
            {(["system", "light", "dark"] as Theme[]).map((t) => (
              <button
                key={t}
                role="radio"
                aria-checked={theme === t}
                onClick={() => setTheme(t)}
                className={cx("flex-1 rounded px-1.5 py-1 capitalize", theme === t ? "bg-side-2 text-side-ink" : "text-side-muted hover:text-side-ink")}
              >
                {t}
              </button>
            ))}
          </div>
        </div>
      </aside>

      <main className="min-w-0 flex-1 overflow-y-auto">
        <div className="sticky top-0 z-20 flex h-11 items-center justify-between border-b border-line bg-bg/95 px-7 backdrop-blur">
          <div className="text-xs text-ink-2">
            {status ? (
              <>
                <span className="font-medium text-ink">{status.device_name}</span>
                <span className="mx-1.5 text-ink-3">·</span>
                {status.control_plane.signed_in_as ?? "not signed in"}
              </>
            ) : (
              "Connecting to local agent…"
            )}
          </div>
          {latest && <StatusBadge state={latest.health.overall} size="md" />}
        </div>
        {offline && !status ? (
          <AgentOffline reason={offline} />
        ) : (
          <>
            {page === "dashboard" && <Dashboard go={go} />}
            {page === "hardware" && <Hardware />}
            {page === "devices" && <Devices go={go} />}
            {page === "rooms" && <Rooms go={go} />}
            {page === "sharing" && <Sharing />}
            {page === "performance" && <Performance />}
            {page === "security" && <Security />}
            {page === "workloads" && (
              <NotYet
                title="Workloads"
                phase="Phase 3"
                what="Submitting and monitoring jobs that run in isolated containers on shared computers. Sandboxed execution, with CPU, memory and PID quotas, no host mounts and network off by default, comes in the next milestone."
                needs={["nc-executor sandbox runtime (Docker / WSL2)", "Execution leases with epoch fencing in the control plane", "Peer dispatch over QUIC"]}
              />
            )}
            {page === "migration" && (
              <NotYet
                title="Migration"
                phase="Phases 7–8"
                what="Moving a running, checkpoint-capable workload to another compatible computer without restarting from zero. It uses the durable migration state machine, content-addressed checkpoint transfer and ownership transfer under epoch fencing."
                needs={["Checkpoint engine + PyTorch adapter", "Content-addressed store with resumable transfer", "Workloads (Phase 3)"]}
              />
            )}
          </>
        )}
      </main>
    </div>
  );
}

function AgentOffline({ reason }: { reason: string }) {
  return (
    <div className="mx-auto max-w-[640px] px-7 py-16">
      <h1 className="text-[20px] font-semibold text-ink">The local agent is not running</h1>
      <p className="mt-2 text-[13px] text-ink-2">
        Ncompute's desktop app shows data only from the <span className="font-mono">nc-agent</span> service on this computer. Start it,
        and this window connects automatically.
      </p>
      <pre className="mt-4 rounded-md border border-line bg-surface-2 p-3 font-mono text-xs text-ink">cargo run -p nc-agent --release</pre>
      <p className="mt-3 text-xs text-ink-3">Details: {reason}</p>
    </div>
  );
}

export default function App() {
  return (
    <AgentProvider>
      <Shell />
    </AgentProvider>
  );
}
