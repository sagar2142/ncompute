import { useRef, type ChangeEvent, type DragEvent, type ReactNode, type RefObject } from "react";
import { Button, cx } from "./ui";

/** A file or folder picker that looks like the rest of the app (not the browser's control). */
export function FilePick({ icon, title, detail, button, accept, multiple, directory, disabled, onChange, onDrop, inputRef }: {
  icon: ReactNode;
  title: ReactNode;
  detail?: ReactNode;
  button: string;
  accept?: string;
  multiple?: boolean;
  directory?: boolean;
  disabled?: boolean;
  onChange: (e: ChangeEvent<HTMLInputElement>) => void;
  onDrop?: (e: DragEvent) => void;
  inputRef?: RefObject<HTMLInputElement | null>;
}) {
  const own = useRef<HTMLInputElement>(null);
  const input = inputRef ?? own;
  return (
    <div
      onDragOver={onDrop ? (e) => e.preventDefault() : undefined}
      onDrop={onDrop}
      className={cx("flex items-center gap-3 rounded-[6px] bg-surface-2 px-3 py-2.5", disabled && "opacity-60")}
    >
      <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-surface-3 text-ink-2">{icon}</span>
      <div className="min-w-0 flex-1">
        <div className="truncate text-[13px] font-medium text-ink">{title}</div>
        {detail && <div className="mt-0.5 truncate text-[11px] text-ink-3">{detail}</div>}
      </div>
      <Button disabled={disabled} onClick={() => input.current?.click()}>{button}</Button>
      <input
        ref={input}
        type="file"
        className="sr-only"
        tabIndex={-1}
        aria-hidden
        accept={accept}
        multiple={multiple}
        {...(directory ? { webkitdirectory: "" } : {})}
        disabled={disabled}
        onChange={onChange}
      />
    </div>
  );
}
