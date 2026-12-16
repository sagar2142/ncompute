/** 16px stroke icons (1.5px), drawn for this app. `currentColor` everywhere. */
import type { ReactNode } from "react";

function S({ children, size = 16 }: { children: ReactNode; size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
      {children}
    </svg>
  );
}

type P = { size?: number };
export const Icon = {
  Home: (p: P) => <S {...p}><path d="M2.5 7.2 8 2.5l5.5 4.7V13a.5.5 0 0 1-.5.5H9.5V10h-3v3.5H3a.5.5 0 0 1-.5-.5z" /></S>,
  Chip: (p: P) => <S {...p}><rect x="4" y="4" width="8" height="8" rx="1" /><path d="M6 1.5V4M10 1.5V4M6 12v2.5M10 12v2.5M1.5 6H4M1.5 10H4M12 6h2.5M12 10h2.5" /></S>,
  Devices: (p: P) => <S {...p}><rect x="1.5" y="3" width="9" height="6.5" rx="1" /><path d="M4 12.5h4M6 9.5v3" /><rect x="11.5" y="5" width="3" height="8" rx=".8" /></S>,
  Group: (p: P) => <S {...p}><circle cx="5.5" cy="5.5" r="2" /><circle cx="11" cy="6" r="1.6" /><path d="M1.8 13c.4-2.2 1.9-3.5 3.7-3.5s3.3 1.3 3.7 3.5M9.6 9.7c.4-.2.9-.3 1.4-.3 1.6 0 2.8 1.1 3.1 3" /></S>,
  Sliders: (p: P) => <S {...p}><path d="M3 2.5v11M8 2.5v11M13 2.5v11" /><rect x="1.5" y="9" width="3" height="2" rx=".6" fill="currentColor" stroke="none" /><rect x="6.5" y="4.5" width="3" height="2" rx=".6" fill="currentColor" stroke="none" /><rect x="11.5" y="7.5" width="3" height="2" rx=".6" fill="currentColor" stroke="none" /></S>,
  Jobs: (p: P) => <S {...p}><rect x="2" y="2.5" width="12" height="11" rx="1.5" /><path d="M5 6h6M5 8.5h6M5 11h3.5" /></S>,
  Move: (p: P) => <S {...p}><path d="M2 5.5h9.5L9 3M14 10.5H4.5L7 13" /></S>,
  Chart: (p: P) => <S {...p}><path d="M2 13.5h12M3.5 11l3-3.5 2.5 2 4-5" /></S>,
  Shield: (p: P) => <S {...p}><path d="M8 1.8 13.2 3.6v4c0 3.1-2.2 5.4-5.2 6.6-3-1.2-5.2-3.5-5.2-6.6v-4z" /><path d="m5.8 8 1.6 1.6L10.4 6.5" /></S>,
  Engine: (p: P) => <S {...p}><path d="M8 1.8 13.5 5v6L8 14.2 2.5 11V5z" /><path d="M2.5 5 8 8.2 13.5 5M8 8.2v6" /></S>,
  Check: (p: P) => <S {...p}><path d="m3.2 8.4 3 3 6.6-6.6" /></S>,
  X: (p: P) => <S {...p}><path d="m4 4 8 8M12 4l-8 8" /></S>,
  Alert: (p: P) => <S {...p}><path d="M8 2 14.5 13.5h-13z" /><path d="M8 6.5v3M8 11.6v.01" /></S>,
  Lock: (p: P) => <S {...p}><rect x="3" y="7" width="10" height="7" rx="1.2" /><path d="M5.2 7V5a2.8 2.8 0 0 1 5.6 0v2" /></S>,
  Box: (p: P) => <S {...p}><rect x="2" y="3" width="12" height="10" rx="1.5" /><path d="M2 6.5h12" /><circle cx="4.3" cy="4.75" r=".4" fill="currentColor" /></S>,
  Gpu: (p: P) => <S {...p}><rect x="1.5" y="4" width="13" height="7.5" rx="1" /><circle cx="6" cy="7.75" r="1.8" /><path d="M10 6.5h2.5M10 9h2.5M3.5 11.5v2" /></S>,
  Bolt: (p: P) => <S {...p}><path d="M9 1.5 3.5 9H8l-1 5.5L12.5 7H8z" /></S>,
  Thermo: (p: P) => <S {...p}><path d="M8 2.2a1.6 1.6 0 0 0-1.6 1.6v5.4a2.8 2.8 0 1 0 3.2 0V3.8A1.6 1.6 0 0 0 8 2.2z" /><path d="M8 7v4" /></S>,
  Pause: (p: P) => <S {...p}><path d="M5.5 3.5v9M10.5 3.5v9" /></S>,
  Sparkle: (p: P) => <S {...p}><path d="M7 2.5c.5 3.2 1.8 4.5 5 5-3.2.5-4.5 1.8-5 5-.5-3.2-1.8-4.5-5-5 3.2-.5 4.5-1.8 5-5z" /><path d="M12.8 10.5v3M11.3 12h3" /></S>,
  Chat: (p: P) => <S {...p}><path d="M3.5 2.5h9A1.5 1.5 0 0 1 14 4v5.5a1.5 1.5 0 0 1-1.5 1.5H8l-3.5 2.8V11h-1A1.5 1.5 0 0 1 2 9.5V4a1.5 1.5 0 0 1 1.5-1.5z" /><path d="M5 5.8h6M5 8h3.5" /></S>,
  Send: (p: P) => <S {...p}><path d="M8 13V3.5M4 7.2 8 3.2l4 4" /></S>,
  Play: (p: P) => <S {...p}><path d="M5 3.2v9.6L12.5 8z" /></S>,
  Stop: (p: P) => <S {...p}><rect x="3.5" y="3.5" width="9" height="9" rx="1.2" /></S>,
  Copy: (p: P) => <S {...p}><rect x="5" y="5" width="8.5" height="8.5" rx="1.2" /><path d="M11 5V3.5A1 1 0 0 0 10 2.5H3.5a1 1 0 0 0-1 1V10a1 1 0 0 0 1 1H5" /></S>,
  Arrow: (p: P) => <S {...p}><path d="M3 8h10M9 4l4 4-4 4" /></S>,
  Link: (p: P) => <S {...p}><path d="M6.5 9.5 9.5 6.5" /><path d="M7.2 4.6 8.3 3.5a2.8 2.8 0 0 1 4 4l-1.1 1.1M8.8 11.4l-1.1 1.1a2.8 2.8 0 0 1-4-4l1.1-1.1" /></S>,
  Refresh: (p: P) => <S {...p}><path d="M13 3.5v3h-3" /><path d="M12.6 6.3A5 5 0 1 0 13 9" /></S>,
  Trash: (p: P) => <S {...p}><path d="M2.5 4.5h11M6 4.5V3h4v1.5M4 4.5l.7 9h6.6l.7-9" /></S>,
  Download: (p: P) => <S {...p}><path d="M8 2.5v8M4.5 7 8 10.5 11.5 7M2.5 13.5h11" /></S>,
  Sun: (p: P) => <S {...p}><circle cx="8" cy="8" r="2.8" /><path d="M8 1.5v1.3M8 13.2v1.3M1.5 8h1.3M13.2 8h1.3M3.4 3.4l.9.9M11.7 11.7l.9.9M3.4 12.6l.9-.9M11.7 4.3l.9-.9" /></S>,
  Moon: (p: P) => <S {...p}><path d="M13.5 9.6A5.5 5.5 0 0 1 6.4 2.5a5.5 5.5 0 1 0 7.1 7.1z" /></S>,
  Monitor: (p: P) => <S {...p}><rect x="1.5" y="2.5" width="13" height="8.5" rx="1" /><path d="M5.5 13.5h5" /></S>,
  Info: (p: P) => <S {...p}><rect x="2" y="2" width="12" height="12" rx="2" /><path d="M8 7.2v4M8 4.9v.01" /></S>,
  User: (p: P) => <S {...p}><circle cx="8" cy="5.5" r="2.7" /><path d="M2.8 13.8c.6-2.6 2.7-4.1 5.2-4.1s4.6 1.5 5.2 4.1" /></S>,
  SignOut: (p: P) => <S {...p}><path d="M6.5 13.5H3.5a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1h3M10.5 11 13.5 8l-3-3M13.5 8H6" /></S>,
  Key: (p: P) => <S {...p}><circle cx="5" cy="10.5" r="2.8" /><path d="m7 8.5 6.5-6.5M11 4.5l1.5 1.5M9.5 6l1.2 1.2" /></S>,
  Eye: (p: P) => <S {...p}><path d="M1.5 8S4 3.5 8 3.5 14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8z" /><circle cx="8" cy="8" r="2" /></S>,
  EyeOff: (p: P) => <S {...p}><path d="M2 2l12 12M6.4 4A6.7 6.7 0 0 1 8 3.5C12 3.5 14.5 8 14.5 8a11 11 0 0 1-2 2.6M9.4 9.5A2 2 0 0 1 6.5 6.6M4.2 5.2A11 11 0 0 0 1.5 8S4 12.5 8 12.5c1 0 1.9-.3 2.7-.7" /></S>,
  Back: (p: P) => <S {...p}><path d="M13 8H3M7 4 3 8l4 4" /></S>,
  ChevronRight: (p: P) => <S {...p}><path d="m6 3.5 4.5 4.5L6 12.5" /></S>,
  ChevronDown: (p: P) => <S {...p}><path d="m3.5 6 4.5 4.5L12.5 6" /></S>,
  Battery: (p: P) => <S {...p}><rect x="1.5" y="5" width="11.5" height="6" rx="1" /><path d="M14.5 7v2" /><rect x="3" y="6.5" width="5" height="3" fill="currentColor" stroke="none" /></S>,
  Plug: (p: P) => <S {...p}><path d="M5.5 1.5v3M10.5 1.5v3M3.5 4.5h9v2.5A4.5 4.5 0 0 1 8 11.5 4.5 4.5 0 0 1 3.5 7zM8 11.5v3" /></S>,
  Wifi: (p: P) => <S {...p}><path d="M1.5 6a9.5 9.5 0 0 1 13 0M3.8 8.5a6.2 6.2 0 0 1 8.4 0M6.1 11a2.9 2.9 0 0 1 3.8 0" /><path d="M8 13.4v.01" /></S>,
  Memory: (p: P) => <S {...p}><rect x="1.5" y="4.5" width="13" height="6" rx="1" /><path d="M4 7h1M7 7h1M10 7h1M3.5 10.5v2M6.5 10.5v2M9.5 10.5v2M12.5 10.5v2" /></S>,
  Disk: (p: P) => <S {...p}><rect x="2" y="3" width="12" height="10" rx="1.5" /><path d="M2 9.5h12M11.5 11.3v.01" /></S>,
  Sidebar: (p: P) => <S {...p}><rect x="1.5" y="2.5" width="13" height="11" rx="1.5" /><path d="M6 2.5v11" /></S>,
  Settings: (p: P) => <S {...p}><circle cx="8" cy="8" r="2.2" /><path d="M8 1.5v2M8 12.5v2M1.5 8h2M12.5 8h2M3.4 3.4l1.4 1.4M11.2 11.2l1.4 1.4M3.4 12.6l1.4-1.4M11.2 4.8l1.4-1.4" /></S>,
  Terminal: (p: P) => <S {...p}><rect x="1.5" y="2.5" width="13" height="11" rx="1.5" /><path d="m4.5 6.5 2 1.75-2 1.75M8.5 10.5h3" /></S>,
  Code: (p: P) => <S {...p}><path d="M5.5 4.5 2 8l3.5 3.5M10.5 4.5 14 8l-3.5 3.5M9 3l-2 10" /></S>,
  Braces: (p: P) => <S {...p}><path d="M5.5 2.5c-1.4 0-2 .6-2 1.9v1.7c0 1-.5 1.7-1.5 1.9 1 .2 1.5.9 1.5 1.9v1.7c0 1.3.6 1.9 2 1.9M10.5 2.5c1.4 0 2 .6 2 1.9v1.7c0 1 .5 1.7 1.5 1.9-1 .2-1.5.9-1.5 1.9v1.7c0 1.3-.6 1.9-2 1.9" /></S>,
  Folder: (p: P) => <S {...p}><path d="M1.8 4.2c0-.7.5-1.2 1.2-1.2h3l1.5 1.7H13c.7 0 1.2.5 1.2 1.2V12c0 .7-.5 1.2-1.2 1.2H3c-.7 0-1.2-.5-1.2-1.2z" /></S>,
  Layers: (p: P) => <S {...p}><path d="M8 2 14 5 8 8 2 5z" /><path d="m2 8 6 3 6-3M2 11l6 3 6-3" /></S>,
  Grid: (p: P) => <S {...p}><rect x="2" y="2" width="5" height="5" rx="1" /><rect x="9" y="2" width="5" height="5" rx="1" /><rect x="2" y="9" width="5" height="5" rx="1" /><rect x="9" y="9" width="5" height="5" rx="1" /></S>,
  Network: (p: P) => <S {...p}><rect x="6" y="1.8" width="4" height="3.4" rx=".8" /><rect x="1.5" y="10.8" width="4" height="3.4" rx=".8" /><rect x="10.5" y="10.8" width="4" height="3.4" rx=".8" /><path d="M8 5.2v2.8M3.5 10.8V8h9v2.8" /></S>,
  Search: (p: P) => <S {...p}><circle cx="7" cy="7" r="4.5" /><path d="m10.5 10.5 3.5 3.5" /></S>,
  Plus: (p: P) => <S {...p}><path d="M8 3v10M3 8h10" /></S>,
  Image: (p: P) => <S {...p}><rect x="2" y="2.5" width="12" height="11" rx="1.5" /><circle cx="5.8" cy="6" r="1.2" /><path d="m2.5 12 3.8-3.8 2.7 2.7 1.8-1.8 2.7 2.7" /></S>,
  Table: (p: P) => <S {...p}><rect x="2" y="2.5" width="12" height="11" rx="1.5" /><path d="M2 6.5h12M2 10h12M6.5 6.5v7" /></S>,
  Calendar: (p: P) => <S {...p}><rect x="2" y="3" width="12" height="11" rx="1.5" /><path d="M2 6.5h12M5.5 1.8v2.4M10.5 1.8v2.4" /></S>,
  Database: (p: P) => <S {...p}><ellipse cx="8" cy="3.8" rx="5.5" ry="2" /><path d="M2.5 3.8v8.4c0 1.1 2.5 2 5.5 2s5.5-.9 5.5-2V3.8M2.5 8c0 1.1 2.5 2 5.5 2s5.5-.9 5.5-2" /></S>,
  Spinner: (p: P) => (
    <svg width={p.size ?? 16} height={p.size ?? 16} viewBox="0 0 16 16" fill="none" aria-hidden className="animate-spin">
      <circle cx="8" cy="8" r="6" stroke="currentColor" strokeOpacity=".2" strokeWidth="2" />
      <path d="M14 8a6 6 0 0 0-6-6" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
    </svg>
  ),
};
