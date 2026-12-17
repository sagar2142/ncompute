import { useEffect, useRef, useState, type ReactNode } from "react";
import { BrandMark } from "../components/BrandMark";
import { Icon } from "../components/icons";
import { Button, cx, imageLabel, Notice, Progress } from "../components/ui";
import { bytes } from "../lib/format";
import { api } from "../lib/api";
import { useAgent, usePoll } from "../lib/store";
import type { EngineView, ImageView } from "../lib/types";
import { JoinForm } from "./Auth";
import { GroupInvite, GroupOption, HostGroup, type HostedGroup } from "./GroupSetup";
import { RestoreGroup } from "./GroupRecovery";

export type Step = "welcome" | "prepare" | "account" | "ready";
const STEPS: { id: Step; label: string; hint: string }[] = [
  { id: "welcome", label: "Welcome", hint: "What Ncompute does" },
  { id: "prepare", label: "Prepare this computer", hint: "The private engine for jobs" },
  { id: "account", label: "Set up a group", hint: "Host or join a group" },
  { id: "ready", label: "Get ready", hint: "Join code or job environments" },
];

/**
 * First run: from a fresh install to a signed-in computer shared into a group. `joinCode` comes
 * from an invite link that opened the app: the group step then starts on the join form with it.
 */
export function Onboarding({ onDone, initial = "welcome", joinCode }: { onDone: () => void; initial?: Step; joinCode?: string | null }) {
  const [step, setStep] = useState<Step>(initial);
  const [group, setGroup] = useState<HostedGroup | null>(null);
  const idx = STEPS.findIndex((s) => s.id === step);
  return (
    <div className="grid h-full grid-cols-1 overflow-hidden md:grid-cols-[minmax(240px,300px)_minmax(0,1fr)]">
      <aside className="hidden min-h-0 flex-col overflow-y-auto bg-side px-7 py-8 text-side-ink md:flex">
        <div className="flex items-center gap-2.5">
          <BrandMark size={30} />
          <div className="text-[16px] font-semibold tracking-[-0.01em]">Ncompute</div>
        </div>
        <ol className="mt-12 flex flex-col gap-1">
          {STEPS.map((s, i) => (
            <li key={s.id} className={cx("flex gap-3 rounded-[6px] px-3 py-2.5", i === idx && "bg-side-2")}>
              <span
                className={cx(
                  "mt-px flex size-6 shrink-0 items-center justify-center rounded-[6px] text-[11px] font-semibold",
                  i < idx ? "bg-[var(--ok)] text-white" : i === idx ? "bg-accent text-white" : "bg-white/10 text-side-muted",
                )}
              >
                {i < idx ? <Icon.Check size={13} /> : i + 1}
              </span>
              <span>
                <span className={cx("block text-[13px] font-medium", i > idx && "text-side-muted")}>{s.label}</span>
                <span className="block text-[11px] text-side-muted">{s.hint}</span>
              </span>
            </li>
          ))}
        </ol>
        <div className="mt-auto flex gap-2.5 rounded-[6px] bg-white/5 p-3 text-[11px] leading-relaxed text-side-muted">
          <span className="mt-0.5 text-[var(--ok)]">
            <Icon.Lock size={14} />
          </span>
          Jobs from your group run in a locked box on this computer. They never see your files, and they stop when you say so.
        </div>
      </aside>
      <main className="min-h-0 overflow-y-auto overflow-x-hidden bg-bg">
        <div className="@container mx-auto max-w-[600px] px-5 py-10 sm:px-10 sm:py-14">
          {joinCode && (step === "welcome" || step === "prepare") && (
            <div className="mb-6">
              <Notice tone="info">You opened an invite link. Prepare this computer first; the join code is filled in for you at the group step.</Notice>
            </div>
          )}
          {step === "welcome" && <Welcome next={() => setStep("prepare")} />}
          {step === "prepare" && <Prepare back={() => setStep("welcome")} next={() => setStep("account")} />}
          {step === "account" && (
            <AccountStep
              key={joinCode ?? ""}
              joinCode={joinCode}
              back={() => setStep("prepare")}
              joined={() => setStep("ready")}
              hosted={(created) => {
                setGroup(created);
                setStep("ready");
              }}
            />
          )}
          {step === "ready" && (group ? (
            <>
              <Heading kicker="Step 4 of 4" title={`Invite computers to “${group.name}”`} />
              <GroupInvite group={group} done={onDone} />
            </>
          ) : <Ready done={onDone} />)}
        </div>
      </main>
    </div>
  );
}

function Heading({ kicker, title, children }: { kicker: string; title: string; children?: ReactNode }) {
  return (
    <header className="mb-8">
      <div className="text-[11px] font-semibold uppercase tracking-[0.08em] text-accent">{kicker}</div>
      <h1 className="mt-2 text-[26px] font-semibold leading-tight tracking-[-0.02em] text-ink">{title}</h1>
      {children && <p className="mt-2.5 text-[14px] leading-relaxed text-ink-2">{children}</p>}
    </header>
  );
}

function Welcome({ next }: { next: () => void }) {
  const promises: { icon: ReactNode; title: string; body: string }[] = [
    { icon: <Icon.Box size={18} />, title: "Jobs run in a locked box", body: "A private engine keeps every job away from your files, your apps and your network." },
    { icon: <Icon.Sliders size={18} />, title: "You set the limits", body: "Choose how many cores, how much memory and whether the graphics card is shared. Nothing runs while the laptop is hot, or on battery unless you allow it." },
    { icon: <Icon.Pause size={18} />, title: "Stop any time", body: "Pause sharing with one click, or close the app. Running jobs move to another computer in your group." },
  ];
  return (
    <>
      <Heading kicker="Welcome" title="Share this computer's spare power with people you trust">
        Ncompute links computers into a private group. Work moves to whichever computer has room, and continues elsewhere if one goes away.
      </Heading>
      <div className="flex flex-col gap-3">
        {promises.map((p) => (
          <div key={p.title} className="panel flex gap-4 p-4">
            <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-accent-soft text-accent">{p.icon}</span>
            <div>
              <div className="text-[14px] font-semibold text-ink">{p.title}</div>
              <div className="mt-0.5 text-[13px] leading-relaxed text-ink-2">{p.body}</div>
            </div>
          </div>
        ))}
      </div>
      <div className="mt-8 flex justify-end">
        <BigButton onClick={next}>
          Get started <Icon.Arrow size={15} />
        </BigButton>
      </div>
    </>
  );
}

function Row({ icon, title, state, detail, action }: { icon: ReactNode; title: string; state: "ok" | "busy" | "todo" | "bad" | "na"; detail: ReactNode; action?: ReactNode }) {
  const badge = {
    ok: <span className="flex size-6 items-center justify-center rounded-[6px] bg-ok-soft text-ok"><Icon.Check size={14} /></span>,
    busy: <span className="flex size-6 items-center justify-center text-accent"><Icon.Spinner size={18} /></span>,
    todo: <span className="flex size-6 items-center justify-center rounded-[6px] bg-warm-soft text-warm"><Icon.Alert size={13} /></span>,
    bad: <span className="flex size-6 items-center justify-center rounded-[6px] bg-critical-soft text-critical"><Icon.X size={13} /></span>,
    na: <span className="flex size-6 items-center justify-center rounded-[6px] bg-na-soft text-na">–</span>,
  }[state];
  return (
    <div className="flex items-center gap-4 px-5 py-3.5">
      <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-surface-2 text-ink-2">{icon}</span>
      <div className="min-w-0 flex-1">
        <div className="text-[13px] font-semibold text-ink">{title}</div>
        <div className="mt-0.5 text-xs text-ink-2">{detail}</div>
      </div>
      {action}
      {badge}
    </div>
  );
}

export function EngineChecklist({ engine }: { engine: EngineView | null }) {
  const { inventory } = useAgent();
  const st = engine?.status;
  const gpu = inventory?.gpus[0];
  const wsl: [Parameters<typeof Row>[0]["state"], ReactNode, ReactNode?] =
    !engine || engine.kind === "docker"
      ? ["na", "Not needed: this computer uses Docker"]
      : st?.state === "virtualization_off"
        ? ["bad", st.detail]
        : st?.state === "wsl_missing"
          ? [
              "todo",
              <>
                Not turned on yet. Windows asks you once to allow it (an administrator account is needed).
                {st.detail && !/is not installed\.?$/i.test(st.detail.trim()) && <span className="mt-1 block text-ink-3">{st.detail}</span>}
              </>,
              <Button key="b" variant="primary" onClick={() => api.enableWsl()}>
                Turn on
              </Button>,
            ]
          : st?.state === "enabling_wsl"
            ? ["busy", "Approve the Windows prompt. Installing WSL can take a few minutes…"]
            : st?.state === "restart_required"
              ? ["todo", "Turned on. Restart Windows, then open Ncompute again."]
              : st?.state === "checking"
                ? ["busy", "Checking…"]
                : ["ok", "Ready"];
  const eng: [Parameters<typeof Row>[0]["state"], ReactNode, ReactNode?] = !engine
    ? ["busy", "Connecting to the agent…"]
    : engine.kind === "docker"
      ? engine.available
        ? ["ok", `Docker ${engine.version ?? ""}`]
        : ["bad", engine.detail ?? "Docker is not running"]
      : st?.state === "running"
        ? ["ok", `Running · private, isolated, encrypted connection · ${engine.version ?? st.version}`]
        : st?.state === "installing"
          ? ["busy", st.detail]
          : st?.state === "starting" || st?.state === "checking"
            ? ["busy", "Starting…"]
            : st?.state === "failed"
              ? ["bad", st.detail, <Button key="r" onClick={() => api.restartEngine()}>Try again</Button>]
              : st?.state === "wsl_missing" || st?.state === "enabling_wsl" || st?.state === "restart_required" || st?.state === "virtualization_off"
                ? ["na", "Waits for virtualization"]
                : ["busy", "Preparing…"];
  return (
    <div className="panel divide-y divide-line/40">
      <Row icon={<Icon.Monitor size={18} />} title="Windows virtualization (WSL 2)" state={wsl[0]} detail={wsl[1]} action={wsl[2]} />
      <Row icon={<Icon.Engine size={18} />} title="Ncompute engine" state={eng[0]} detail={eng[1]} action={eng[2]} />
      <Row
        icon={<Icon.Gpu size={18} />}
        title="Graphics card"
        state={gpu ? (engine?.gpu ? "ok" : engine?.available ? "na" : "busy") : "na"}
        detail={gpu ? `${gpu.name}${engine?.available ? (engine.gpu ? " · ready for GPU jobs" : " · not usable by the engine") : ""}` : "No NVIDIA graphics card: CPU jobs only"}
      />
    </div>
  );
}

function Prepare({ back, next }: { back: () => void; next: () => void }) {
  const engine = usePoll(() => api.engine(), 1500, [], "engine");
  const ready = !!engine.data?.available;
  return (
    <>
      <Heading kicker="Step 2 of 4" title="Prepare this computer">
        Ncompute runs jobs in its own private engine, a small Linux environment that sees only a dedicated job folder. Setting it up takes
        about a minute the first time and uses roughly 300 MB.
      </Heading>
      <EngineChecklist engine={engine.data} />
      {engine.error && (
        <div className="mt-3">
          <Notice tone="warn">Starting the agent… ({engine.error.message})</Notice>
        </div>
      )}
      <div className="mt-8 flex items-center justify-between">
        <Button variant="ghost" onClick={back}>
          Back
        </Button>
        <BigButton onClick={next} disabled={!ready}>
          {ready ? (
            <>
              Continue <Icon.Arrow size={15} />
            </>
          ) : (
            <>
              <Icon.Spinner size={15} /> Setting up
            </>
          )}
        </BigButton>
      </div>
    </>
  );
}

function AccountStep({ back, joined, hosted, joinCode }: { back: () => void; joined: () => void; hosted: (group: HostedGroup) => void; joinCode?: string | null }) {
  const [action, setAction] = useState<"host" | "join" | "restore" | null>(joinCode ? "join" : null);
  const chooseAgain = () => setAction(null);
  return (
    <>
      <Heading kicker="Step 3 of 4" title={action === "host" ? "Host a group" : action === "join" ? "Join a group" : action === "restore" ? "Restore a group" : "Host or join a group"} />
      {action === null ? (
        <>
          <div className="flex flex-col gap-3">
            <GroupOption icon={<Icon.Group size={18} />} title="Host a group" onClick={() => setAction("host")}>
              Start a private group on this computer and get a join code to share.
            </GroupOption>
            <GroupOption icon={<Icon.Arrow size={18} />} title="Join a group" onClick={() => setAction("join")}>
              Connect to an existing group with a join code from its host.
            </GroupOption>
            <GroupOption icon={<Icon.Lock size={18} />} title="Restore a group" onClick={() => setAction("restore")}>
              Move an existing group here using an encrypted backup.
            </GroupOption>
          </div>
          <div className="mt-6"><Button variant="ghost" onClick={back}>Back</Button></div>
        </>
      ) : (
        <div className="panel p-6">
          {action === "host" ? <HostGroup onBack={chooseAgain} onDone={hosted} />
            : action === "restore" ? <RestoreGroup onBack={chooseAgain} onDone={joined} />
            : <JoinForm initialCode={joinCode} onBack={chooseAgain} onDone={joined} />}
        </div>
      )}
    </>
  );
}

export function ImageList({ images, flush }: { images: ImageView[]; flush?: boolean }) {
  const shown = images.filter((i) => i.state !== "not_needed");
  // What the last press of Download came to, until the list tells it (the agent's answer is polled).
  const [asked, setAsked] = useState<{ reference: string; error: string | null } | null>(null);
  const download = async (reference: string) => {
    setAsked({ reference, error: null });
    try {
      await api.getEnvironment(reference);
    } catch (e) {
      setAsked({ reference, error: e instanceof Error ? e.message : String(e) });
    }
  };
  return (
    <div className={cx("divide-y divide-line/40", !flush && "panel")}>
      {shown.map((i) => {
        const l = imageLabel(i.reference);
        let detail: ReactNode;
        let bar: ReactNode = null;
        switch (i.state) {
          case "ready":
            detail = "Ready";
            break;
          case "downloading":
            detail = `${bytes(i.done)} of ${bytes(i.total)} · from ${i.from.join(", ")}`;
            bar = <Progress value={i.done} max={i.total} />;
            break;
          case "preparing":
            detail = `${i.from} is preparing it…`;
            bar = <Progress />;
            break;
          case "loading":
            detail = "Checking and installing…";
            bar = <Progress />;
            break;
          case "waiting":
            detail = i.detail;
            break;
          case "failed":
            detail = <span className="text-critical">{i.detail}</span>;
            break;
          default:
            detail = "";
        }
        // No computer of the group sends it (or that failed): its owner can get it from the release page.
        const stuck = i.state === "waiting" || i.state === "failed";
        const mine = asked?.reference === i.reference ? asked : null;
        if (stuck && mine?.error) detail = <span className="text-critical">{mine.error}</span>;
        return (
          <div key={i.reference} className="flex items-center gap-4 px-5 py-3">
            <span className={cx("flex size-9 shrink-0 items-center justify-center rounded-[6px]", i.state === "ready" ? "bg-ok-soft text-ok" : "bg-surface-2 text-ink-2")}>
              {i.state === "ready" ? <Icon.Check size={16} /> : i.gpu ? <Icon.Gpu size={16} /> : <Icon.Box size={16} />}
            </span>
            <div className="min-w-0 flex-1">
              <div className="flex items-baseline justify-between gap-3">
                <span className="text-[13px] font-semibold text-ink">
                  {l.name} <span className="font-normal text-ink-3">· {l.detail}</span>
                </span>
              </div>
              <div className="mt-0.5 text-xs text-ink-2">{detail}</div>
              {bar && <div className="mt-2">{bar}</div>}
            </div>
            {stuck && i.download && (
              <Button onClick={() => void download(i.reference)} title="Download it from the Ncompute release page">
                <Icon.Download size={15} /> Download ({bytes(i.size)})
              </Button>
            )}
          </div>
        );
      })}
      {shown.length === 0 && <div className="px-4 py-6 text-center text-xs text-ink-3">No job environments are pinned in this build.</div>}
    </div>
  );
}

function Ready({ done }: { done: () => void }) {
  const engine = usePoll(() => api.engine(), 1500, [], "engine");
  const images = engine.data?.images ?? [];
  const needed = images.filter((i) => i.state !== "not_needed");
  const ready = needed.filter((i) => i.state === "ready").length;
  const left = useRef(false);
  useEffect(() => {
    // nothing to fetch in a build without pinned images
    if (!engine.data || engine.data.image_lock || left.current) return;
    left.current = true;
    done();
  }, [engine.data, done]);
  return (
    <>
      <Heading kicker="Step 4 of 4" title={needed.length > 0 && ready === needed.length ? "All set" : "Getting job environments"}>
        Ncompute sets up the Python environment and can copy additional environments from other computers in your group. It checks each environment against the app’s pinned fingerprint.
      </Heading>
      <ImageList images={images} />
      <div className="mt-8 flex items-center justify-between">
        <span className="text-xs text-ink-3">{needed.length > 0 && `${ready} of ${needed.length} ready · continues in the background`}</span>
        <BigButton onClick={done}>
          Open Ncompute <Icon.Arrow size={15} />
        </BigButton>
      </div>
    </>
  );
}

function BigButton({ children, onClick, disabled, type = "button" }: { children: ReactNode; onClick?: () => void; disabled?: boolean; type?: "button" | "submit" }) {
  return (
    <button
      type={type}
      onClick={onClick}
      disabled={disabled}
      className="inline-flex h-10 items-center gap-2 rounded-[6px] bg-accent px-5 text-[14px] font-semibold text-accent-fg shadow-sm transition-colors hover:bg-accent-hover disabled:cursor-not-allowed disabled:opacity-60"
    >
      {children}
    </button>
  );
}
