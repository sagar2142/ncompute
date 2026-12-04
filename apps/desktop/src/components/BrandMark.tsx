import { useId } from "react";

/** The Ncompute mark: an N drawn as four linked computers, one of them chosen (amber). */
export function BrandMark({ size = 28 }: { size?: number }) {
  // url(#…) references need a plain id: React's ids may contain colons or guillemets.
  const id = `nc${useId().replace(/[^A-Za-z0-9_-]/g, "")}`;
  const tile = `${id}-tile`;
  const holes = `${id}-holes`;
  return (
    <svg width={size} height={size} viewBox="0 0 1024 1024" aria-hidden className="shrink-0">
      <defs>
        <linearGradient id={tile} x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#2b7c5b" />
          <stop offset="1" stopColor="#133c2d" />
        </linearGradient>
        <mask id={holes} maskUnits="userSpaceOnUse" x="0" y="0" width="1024" height="1024">
          <rect width="1024" height="1024" fill="#fff" />
          <circle cx="316" cy="708" r="38" fill="#000" />
          <circle cx="316" cy="316" r="38" fill="#000" />
          <circle cx="708" cy="708" r="38" fill="#000" />
        </mask>
      </defs>
      <rect width="1024" height="1024" rx="232" fill={`url(#${tile})`} />
      <g mask={`url(#${holes})`} fill="#fff">
        <path d="M316 708V316L708 708V316" fill="none" stroke="#fff" strokeWidth="84" strokeLinecap="round" strokeLinejoin="round" />
        <circle cx="316" cy="708" r="96" />
        <circle cx="316" cy="316" r="96" />
        <circle cx="708" cy="708" r="96" />
      </g>
      <circle cx="708" cy="316" r="96" fill="#e5aa50" />
    </svg>
  );
}
