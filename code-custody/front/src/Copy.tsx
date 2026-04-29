import { useState } from "react";

type Props = {
  text: string;
  label?: string;
  className?: string;
};

export function CopyButton({ text, label = "复制", className = "" }: Props) {
  const [done, setDone] = useState(false);
  const onClick = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setDone(true);
      setTimeout(() => setDone(false), 1200);
    } catch {
      // clipboard write can fail in non-secure contexts; silently no-op
      // (the demo runs on localhost over http, so this should be fine)
    }
  };
  return (
    <button
      type="button"
      onClick={onClick}
      className={`inline-flex items-center gap-1 text-[10.5px] uppercase tracking-wider rounded px-1.5 py-0.5 transition ${
        done
          ? "bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300"
          : "bg-zinc-100 text-zinc-600 hover:bg-zinc-200 dark:bg-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-700"
      } ${className}`}
      aria-label={label}
    >
      {done ? "✓ 已复制" : label}
    </button>
  );
}
