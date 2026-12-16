import { useState, type ReactNode } from "react";
import { inviteLink, inviteMessage } from "../lib/invite";
import { Icon } from "./icons";
import { CopyField, cx } from "./ui";
import { QrCode } from "./QrCode";

/**
 * Everything needed to invite a computer: the join code, an invite link that opens Ncompute on
 * the join form, a ready-to-send message, and a QR code of the link for a phone to pass on.
 */
export function InviteShare({ code, group, expiresAt, children }: { code: string; group?: string | null; expiresAt?: string | null; children?: ReactNode }) {
  const link = inviteLink(code);
  return (
    <div className="flex flex-col gap-4 @min-[520px]:flex-row @min-[520px]:items-start">
      <QrCode value={link} size={148} label="QR code of the invite link" />
      <div className="flex min-w-0 flex-1 flex-col gap-2.5">
        <CopyField label="Join code" value={code} />
        <div className="flex flex-wrap gap-2">
          <CopyButton text={link} icon={<Icon.Copy size={13} />}>Copy invite link</CopyButton>
          <CopyButton text={inviteMessage(code, group ?? null, expiresAt ?? null)} icon={<Icon.Copy size={13} />}>Copy invite message</CopyButton>
        </div>
        <p className="text-[11px] leading-relaxed text-ink-3">
          The link opens Ncompute on the other computer with this code filled in; they still choose to join. The message also says where to download
          Ncompute. Send it privately: anyone with the code can join until it expires.
        </p>
        {children}
      </div>
    </div>
  );
}

function CopyButton({ text, icon, children }: { text: string; icon: ReactNode; children: ReactNode }) {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(text);
          setCopied(true);
          setTimeout(() => setCopied(false), 1500);
        } catch {
          /* clipboard unavailable: the code above is selectable */
        }
      }}
      className={cx(
        "inline-flex h-8 items-center gap-1.5 rounded-[6px] bg-surface-3 px-3 text-xs font-medium text-ink-2 transition-colors hover:bg-line-strong/60 hover:text-ink",
        copied && "text-ok",
      )}
    >
      {copied ? <Icon.Check size={13} /> : icon}
      {copied ? "Copied" : children}
    </button>
  );
}
