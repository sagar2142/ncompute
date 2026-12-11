/*
 * Invite links: `ncompute://join/<join code>` opens Ncompute (or brings the running app forward)
 * on the join form with the code filled in. A link never joins by itself: the person still
 * presses "Join group", because joining lets that group run jobs on their computer.
 */

export const INVITE_SCHEME = "ncompute";
/** Where people without Ncompute download it. */
export const DOWNLOAD_PAGE = "https://github.com/sagar2142/ncompute-releases/releases/latest";

const CODE = /^[0-9A-Z]+(?:-[0-9A-Z]+)*$/;
const LINK = /ncompute:\/\/join\/?(?:\?code=)?([0-9a-z-]+)/i;

/** Upper case, with no spaces or line breaks (codes are often pasted from chats). */
export function normalizeCode(text: string): string {
  return text.replace(/\s+/g, "").toUpperCase();
}

/** The join code in what someone pasted: the code itself, an invite link, or a whole invite message. */
export function codeFromText(text: string): string {
  const link = LINK.exec(text);
  if (link) return normalizeCode(link[1]!);
  const labelled = /join code:[ \t]*([0-9a-z-]+)/i.exec(text);
  return normalizeCode(labelled ? labelled[1]! : text);
}

/** Shaped like a join code. The agent checks the code's checksum and host when it is used. */
export function looksLikeCode(code: string): boolean {
  return code.length >= 10 && code.length <= 256 && CODE.test(code);
}

/** The link that opens Ncompute's join form with this code. */
export function inviteLink(joinCode: string): string {
  return `${INVITE_SCHEME}://join/${normalizeCode(joinCode)}`;
}

/** A message to send someone: how to get Ncompute, then the link and the code. */
export function inviteMessage(joinCode: string, group: string | null, expiresAt: string | null): string {
  const code = normalizeCode(joinCode);
  const until = expiresAt ? new Date(expiresAt) : null;
  const lines = [
    group ? `Join my Ncompute group "${group}".` : "Join my Ncompute group.",
    "",
    `1. Install Ncompute (Windows 10 or 11): ${DOWNLOAD_PAGE}`,
    "2. Open this link, or open Ncompute, choose Join a group and paste the join code:",
    inviteLink(code),
    "",
    `Join code: ${code}`,
  ];
  if (until && !Number.isNaN(until.getTime())) lines.push(`It works until ${until.toLocaleDateString()}.`);
  return lines.join("\n");
}
