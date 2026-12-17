import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type KeyboardEvent } from "react";
import { Icon } from "../components/icons";
import { CopyButton, Markdown } from "../components/Markdown";
import { Button, cx, Empty, Field, inputClass, Modal, Notice, pageWidth, Segmented } from "../components/ui";
import { chatsOf, type ChatOptions, type Conversation, type Message, type Writing } from "../lib/chats";
import { ago } from "../lib/format";
import { modelName, serverStatus, usable } from "../lib/models";
import { useAgent } from "../lib/store";
import type { ModelServer } from "../lib/types";
import { OLD_HOST, ServerChip, useModels, useServiceStatus } from "./AiModels";
import { GroupPicker, noGroupPage, useJobRoom } from "./jobsShared";

/** The conversation open when the page was left, by account. */
const lastOpen = new Map<string, string | null>();

const STARTERS = [
  "Explain what a hash function does, in simple words.",
  "Write a Python function that removes duplicates from a list and keeps the order.",
  "Draft a short, polite email that asks for two more days for a report.",
];

/** AI → Chat: talk to a model that runs in the group. */
export function AiChat({ go }: { go: (p: string) => void }) {
  const account = useAgent().status?.control_plane.signed_in_as ?? "";
  const { signedIn, rooms, room, setRoomId } = useJobRoom();
  const chats = chatsOf(account);
  const { list, writing, options } = useSyncExternalStore(chats.watch, () => chats.state);
  // `chat/<job>`: opened from that model, for a new chat with it.
  const [asked, setAsked] = useState<string | null>(() => window.location.hash.slice(1).split("/")[1] ?? null);
  const [id, setId] = useState<string | null>(() => (asked ? null : lastOpen.get(account) ?? null));
  const [showList, setShowList] = useState(false);
  const [settings, setSettings] = useState(false);
  const [removing, setRemoving] = useState<Conversation | null>(null);
  const [text, setText] = useState("");
  const input = useRef<HTMLTextAreaElement>(null);
  const models = useModels(room);
  const servers = usable(models.data?.servers ?? []);
  const chat = chats.get(id);
  const server = servers.find((s) => s.id === asked) ?? servers.find((s) => s.model === chat?.model) ?? servers[0] ?? null;
  const service = useServiceStatus(server);
  const status = server ? serverStatus(server, service.data ? service.data.ready : null) : null;
  const ready = status?.tone === "ok";
  // One the group taught: it is tried with the questions it was taught for.
  const own = models.data?.taught?.find((t) => t.name === server?.model);
  const ideas = own?.result?.answers.filter((x) => x.wanted).map((x) => x.ask);

  const empty = noGroupPage("Chat", signedIn, rooms, go);
  if (empty) return empty;

  const open = (next: string | null) => {
    setId(next);
    lastOpen.set(account, next);
    setAsked(null);
    setShowList(false);
    requestAnimationFrame(() => input.current?.focus());
  };
  const target = server && { id: server.id, model: server.model, device: server.device_name };
  const busy = !!id && !!writing[id];
  const send = () => {
    if (!text.trim() || !target || !ready || busy) return;
    const next = chats.ask(chat ? id : null, text, target);
    setText("");
    setId(next);
    lastOpen.set(account, next);
  };
  const old = models.error?.status === 404;
  const viewer = room?.my_role === "viewer";
  return (
    <div className={cx(pageWidth, "@container/page flex h-full min-h-0 flex-col gap-4 pb-4 pt-5")}>
      <header className="flex shrink-0 flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <h1 className="text-[22px] font-semibold leading-tight tracking-[-0.015em] text-ink">Chat</h1>
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <span className="@min-[820px]/page:hidden"><Button aria-pressed={showList} onClick={() => setShowList((v) => !v)}>{showList ? "Back to the chat" : "All chats"}</Button></span>
          <GroupPicker rooms={rooms} room={room} onChange={(r) => { setRoomId(r); setAsked(null); }} />
          {servers.length > 0 && (
            <select className={cx(inputClass, "h-8! w-auto! min-w-0 max-w-[320px]")} aria-label="Model" value={server?.id} onChange={(e) => setAsked(e.target.value)}>
              {servers.map((s) => <option key={s.id} value={s.id}>{modelName(s.model).name}{s.device_name ? ` on ${s.device_name}` : ""}</option>)}
            </select>
          )}
          <Button title="Instructions, creativity and the length of answers" onClick={() => setSettings(true)}><Icon.Settings size={14} /> Settings</Button>
        </div>
      </header>

      <div className="grid min-h-0 flex-1 gap-4 @min-[820px]/page:grid-cols-[240px_minmax(0,1fr)] @min-[1200px]/page:grid-cols-[280px_minmax(0,1fr)]">
        <ChatList list={list} writing={writing} open={chat ? id : null} onOpen={open} onRemove={setRemoving} className={showList ? "flex" : "hidden @min-[820px]/page:flex"} />
        <section className={cx("panel min-h-0 min-w-0 flex-col overflow-hidden", showList ? "hidden @min-[820px]/page:flex" : "flex")} aria-label={chat?.title ?? "New chat"}>
          {chat ? (
            <Transcript key={chat.id} chat={chat} writing={writing[chat.id] ?? null} onAgain={ready && target && !busy ? () => chats.again(chat.id, target) : undefined} />
          ) : (
            <div className="flex min-h-0 flex-1 flex-col overflow-y-auto p-5">
              <div className="m-auto flex w-full max-w-[560px] flex-col gap-4">
                {old ? <Notice tone="warn">{OLD_HOST}</Notice>
                  : !models.data ? <p className="text-center text-xs text-ink-3">{models.error?.message ?? "Loading…"}</p>
                  : !server ? (
                    <Empty title="No model is running" action={<Button variant="primary" onClick={() => go("models")}>{viewer ? "See the models" : "Choose a model"}</Button>}>
                      {viewer ? "Viewers can follow the group's work. Ask an owner or admin for the member role to chat." : `Start one on a computer in ${room?.name ?? "the group"} and chat with it here. Nothing is sent to an outside service.`}
                    </Empty>
                  ) : (
                    <>
                      <div className="flex flex-col items-center gap-2 text-center">
                        <span className="flex size-10 items-center justify-center rounded-[8px] bg-accent-soft text-accent"><Icon.Sparkle size={18} /></span>
                        <h2 className="text-[16px] font-semibold text-ink [overflow-wrap:anywhere]">{modelName(server.model).name}</h2>
                        <p className="max-w-[56ch] text-balance text-xs leading-relaxed text-ink-2">{own ? <>Taught by {own.mine ? "you" : own.taught_by}{own.result ? ` from ${own.result.examples} examples` : ""}, and runs</> : <>A small model that runs</>} {server.device_name ? `on ${server.device_name}` : "in your group"}. {own ? "It still makes things up: check its answers before you rely on them." : "Good for drafts, explanations and short code; check facts before you use them."}</p>
                      </div>
                      <div className="flex flex-col gap-1.5">
                        {(ideas?.length ? ideas : STARTERS).map((s) => (
                          <button key={s} type="button" className="rounded-[6px] bg-surface-2 px-3 py-2.5 text-left text-[13px] text-ink hover:bg-surface-3" onClick={() => { setText(s); input.current?.focus(); }}>{s}</button>
                        ))}
                      </div>
                    </>
                  )}
              </div>
            </div>
          )}
          {(chat || server) && (
            <Composer ref={input} text={text} onText={setText} canSend={ready && !busy} onSend={send} onStop={busy ? () => chats.stop(id!) : undefined}
              note={server && status && !ready ? <span className="flex flex-wrap items-center gap-2"><ServerChip status={status} /> {status.detail ?? "You can write to it as soon as it is ready."}</span>
                : !server && models.data ? <span>No model is running now. <button type="button" className="font-medium text-accent hover:underline" onClick={() => go("models")}>Start one</button> to go on with this chat.</span>
                : null}
              footer={server ? <Footer server={server} /> : null} />
          )}
        </section>
      </div>

      {settings && <Settings options={options} chats={list.length} onSave={(o) => chats.setOptions(o)} onClear={() => { chats.clear(); open(null); }} onClose={() => setSettings(false)} />}
      {removing && (
        <Modal title="Delete this chat?" onClose={() => setRemoving(null)} footer={<>
          <Button onClick={() => setRemoving(null)}>Cancel</Button>
          <Button variant="danger" onClick={() => { chats.remove(removing.id); if (removing.id === id) open(null); setRemoving(null); }}>Delete</Button>
        </>}>
          <p className="text-[13px] leading-relaxed text-ink-2 [overflow-wrap:anywhere]">“{removing.title}” is kept only on this PC, so it cannot be brought back.</p>
        </Modal>
      )}
    </div>
  );
}

function Footer({ server }: { server: ModelServer }) {
  return <>Chats are kept on this PC only. {server.device_name ?? "The computer that runs the model"} sees them while it answers.</>;
}

function ChatList({ list, writing, open, onOpen, onRemove, className }: {
  list: Conversation[]; writing: Record<string, Writing>; open: string | null;
  onOpen: (id: string | null) => void; onRemove: (c: Conversation) => void; className: string;
}) {
  return (
    <section className={cx("panel min-h-0 min-w-0 flex-col", className)} aria-label="Chats">
      <div className="border-b border-line/40 p-3"><Button full onClick={() => onOpen(null)}><Icon.Plus size={14} /> New chat</Button></div>
      <div className="min-h-0 flex-1 overflow-y-auto p-1.5">
        {list.length === 0 ? <p className="px-2.5 py-3 text-xs text-ink-3">Your chats appear here.</p> : (
          <ul className="flex flex-col gap-0.5">
            {list.map((c) => (
              <li key={c.id} className={cx("group relative rounded-[6px]", open === c.id ? "bg-accent-soft" : "hover:bg-surface-2")}>
                <button type="button" aria-current={open === c.id ? "true" : undefined} onClick={() => onOpen(c.id)} className="block w-full rounded-[6px] py-2 pl-2.5 pr-9 text-left">
                  <span className="line-clamp-2 text-[13px] text-ink [overflow-wrap:anywhere]">{c.title}</span>
                  <span className="mt-0.5 flex items-center gap-1.5 text-[11px] text-ink-3">
                    {writing[c.id] ? <><Icon.Spinner size={11} /> Answering</> : <span className="num truncate">{modelName(c.model).name} · {ago(new Date(c.updated).toISOString())}</span>}
                  </span>
                </button>
                <button type="button" aria-label={`Delete “${c.title}”`} title="Delete" onClick={() => onRemove(c)}
                  className="absolute right-1.5 top-1.5 flex size-6 items-center justify-center rounded-[4px] text-ink-3 opacity-0 hover:bg-surface-3 hover:text-ink focus-visible:opacity-100 group-hover:opacity-100"><Icon.X size={12} /></button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}

function Transcript({ chat, writing, onAgain }: { chat: Conversation; writing: Writing | null; onAgain?: () => void }) {
  const box = useRef<HTMLDivElement>(null);
  // Follow the answer while the end is in view; someone reading further up is left alone.
  const atEnd = useRef(true);
  const [away, setAway] = useState(false);
  const toEnd = () => { const el = box.current; if (el) el.scrollTop = el.scrollHeight; };
  const questions = chat.messages.filter((m) => m.role === "user").length;
  useLayoutEffect(() => { atEnd.current = true; toEnd(); }, [questions]);
  useLayoutEffect(() => { if (atEnd.current) toEnd(); }, [chat.messages, writing]);
  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div ref={box} className="min-h-0 flex-1 overflow-y-auto px-5 py-5" onScroll={(e) => {
        const el = e.currentTarget;
        atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
        setAway(!atEnd.current);
      }}>
        <div className="mx-auto flex max-w-[820px] flex-col gap-6" role="log" aria-live="off">
          {chat.messages.map((m, i) => {
            const last = i === chat.messages.length - 1;
            return m.role === "user"
              ? <div key={i} className="select-text ml-auto max-w-[85%] whitespace-pre-wrap rounded-[8px] bg-surface-3 px-3.5 py-2.5 text-[13.5px] leading-[1.6] text-ink [overflow-wrap:anywhere]">{m.content}</div>
              : <Answer key={i} m={m} writing={last ? writing : null} onAgain={last ? onAgain : undefined} />;
          })}
          {/* A question whose answer was lost when the app closed. */}
          {chat.messages.at(-1)?.role === "user" && !writing && onAgain && <div><Button onClick={onAgain}><Icon.Refresh size={13} /> Answer it</Button></div>}
        </div>
      </div>
      {away && <div className="pointer-events-none absolute inset-x-0 bottom-3 flex justify-center"><span className="pointer-events-auto rounded-[6px] bg-raised shadow-lg"><Button onClick={toEnd}><Icon.ChevronDown size={13} /> To the end</Button></span></div>}
    </div>
  );
}

function Answer({ m, writing, onAgain }: { m: Message; writing: Writing | null; onAgain?: () => void }) {
  const speed = m.tokens && m.seconds ? (m.tokens - 1) / m.seconds : null;
  const facts = [
    m.model && `${modelName(m.model).name}${m.on ? ` on ${m.on}` : ""}`,
    speed && speed > 0 && `${speed.toFixed(speed < 10 ? 1 : 0)} tokens per second`,
    m.cut === "stopped" && "stopped",
  ].filter(Boolean).join(" · ");
  return (
    <div className="flex min-w-0 flex-col gap-2">
      {m.content && <div className="select-text"><Markdown text={m.content} /></div>}
      {writing && (!m.content || (writing.waiting ?? 0) > 0) && (
        <p className="flex items-center gap-2 text-xs text-ink-2" role="status"><Icon.Spinner size={13} />
          {writing.waiting ? `Waiting for ${writing.waiting === 1 ? "one other answer" : `${writing.waiting} other answers`}. The model takes one question at a time.` : "Reading your message…"}
        </p>
      )}
      {m.error && <Notice tone="error">{m.error}</Notice>}
      {!writing && (
        <>
          {m.cut === "length" && <p className="text-xs text-ink-2">Cut at the longest allowed answer. You can allow longer ones in Settings, or write “go on”.</p>}
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span className="num text-[11px] text-ink-3">{facts}</span>
            {m.content && <CopyButton text={m.content} />}
            {onAgain && <button type="button" className="inline-flex h-6 items-center gap-1 rounded-[4px] px-1.5 text-[11px] text-ink-2 hover:bg-surface-3 hover:text-ink" onClick={onAgain}><Icon.Refresh size={12} /> Try again</button>}
          </div>
        </>
      )}
    </div>
  );
}

function Composer({ ref, text, onText, canSend, onSend, onStop, note, footer }: {
  ref: React.RefObject<HTMLTextAreaElement | null>; text: string; onText: (t: string) => void; canSend: boolean;
  onSend: () => void; onStop?: () => void; note: React.ReactNode; footer: React.ReactNode;
}) {
  // As high as its text, up to a third of the window.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, Math.max(72, window.innerHeight / 3))}px`;
  }, [text, ref]);
  useEffect(() => ref.current?.focus(), [ref]);
  const key = (e: KeyboardEvent) => {
    // Enter that ends a word in an input method (Japanese, Chinese, Korean) is not a send.
    if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing) return;
    e.preventDefault();
    onSend();
  };
  return (
    <div className="shrink-0 px-4 pb-3 pt-1">
      <div className="mx-auto flex max-w-[852px] flex-col gap-2">
        {note && <div className="px-1 text-xs text-ink-2">{note}</div>}
        <div className="flex items-end gap-2 rounded-[8px] bg-surface-3 p-2 focus-within:ring-2 focus-within:ring-accent/40">
          <textarea ref={ref} rows={1} value={text} onChange={(e) => onText(e.target.value)} onKeyDown={key} aria-label="Message" placeholder="Write a message" maxLength={60000}
            // The box around it shows the focus.
            style={{ outline: "none" }}
            className="min-h-8 min-w-0 flex-1 resize-none bg-transparent px-1.5 py-1.5 text-[13.5px] leading-[1.45] text-ink placeholder:text-ink-3" />
          {onStop ? <Button onClick={onStop}><Icon.Stop size={13} /> Stop</Button>
            : <Button variant="primary" disabled={!canSend || !text.trim()} onClick={onSend} title="Enter sends, Shift+Enter starts a new line"><Icon.Send size={13} /> Send</Button>}
        </div>
        {footer && <p className="px-1 text-[11px] text-ink-3">{footer}</p>}
      </div>
    </div>
  );
}

const LENGTHS = [256, 512, 1024, 2048, 4096];

function Settings({ options, chats, onSave, onClear, onClose }: { options: ChatOptions; chats: number; onSave: (o: ChatOptions) => void; onClear: () => void; onClose: () => void }) {
  const [o, setO] = useState(options);
  const [sure, setSure] = useState(false);
  const style = o.temperature <= 0.2 ? "exact" : o.temperature >= 1 ? "creative" : "balanced";
  return (
    <Modal title="Chat settings" onClose={onClose} footer={<>
      <Button onClick={onClose}>Cancel</Button>
      <Button variant="primary" onClick={() => { onSave({ ...o, instructions: o.instructions.trim() }); onClose(); }}>Save</Button>
    </>}>
      <div className="flex flex-col gap-4">
        <Field label="Instructions" hint="Sent before every chat. Small models follow short, plain instructions best.">
          <textarea className={cx(inputClass, "h-24 resize-y py-2 leading-relaxed")} maxLength={4000} value={o.instructions} placeholder="Answer in short sentences. Write code in Python." onChange={(e) => setO({ ...o, instructions: e.target.value })} />
        </Field>
        <div className="flex flex-col gap-1.5">
          <span className="text-xs font-medium text-ink">Style of answers</span>
          <Segmented label="Style of answers" value={style} onChange={(v) => setO({ ...o, temperature: v === "exact" ? 0 : v === "creative" ? 1 : 0.7 })}
            options={[{ value: "exact", label: "Exact" }, { value: "balanced", label: "Balanced" }, { value: "creative", label: "Creative" }]} />
        </div>
        <Field label="Longest answer" hint="Others in the group wait while the model answers you.">
          <select className={inputClass} value={o.maxTokens} onChange={(e) => setO({ ...o, maxTokens: Number(e.target.value) })}>
            {LENGTHS.map((n) => <option key={n} value={n}>About {Math.round((n * 0.75) / 10) * 10} words</option>)}
          </select>
        </Field>
        {chats > 0 && (
          <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-ink-2">
            <span className="num">{chats} {chats === 1 ? "chat" : "chats"} on this PC</span>
            {sure ? <Button variant="danger" onClick={() => { onClear(); onClose(); }}>Delete {chats === 1 ? "it" : `all ${chats}`} for good</Button> : <Button variant="ghost" onClick={() => setSure(true)}>Delete all chats</Button>}
          </div>
        )}
      </div>
    </Modal>
  );
}
