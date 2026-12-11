import qrcode from "qrcode-generator";
import { useMemo } from "react";

/** A QR code as an SVG, dark modules on white with the standard four-module quiet zone, in either theme. */
export function QrCode({ value, size = 168, label }: { value: string; size?: number; label: string }) {
  const { path, modules } = useMemo(() => {
    const qr = qrcode(0, "M");
    qr.addData(value);
    qr.make();
    const n = qr.getModuleCount();
    let d = "";
    for (let row = 0; row < n; row++) {
      for (let col = 0; col < n; col++) if (qr.isDark(row, col)) d += `M${col} ${row}h1v1h-1z`;
    }
    return { path: d, modules: n };
  }, [value]);
  return (
    <svg
      role="img"
      aria-label={label}
      viewBox={`-4 -4 ${modules + 8} ${modules + 8}`}
      width={size}
      height={size}
      shapeRendering="crispEdges"
      className="shrink-0 rounded-[6px] bg-white"
    >
      <path d={path} fill="#000" />
    </svg>
  );
}
