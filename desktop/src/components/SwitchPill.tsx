interface SwitchPillProps {
  checked: boolean;
  onChange: (next: boolean) => void;
  ariaLabel?: string;
  id?: string;
  disabled?: boolean;
}

/**
 * Custom Apple macOS/iOS translucent pill toggle switch replacing native checkboxes.
 */
export function SwitchPill({
  checked,
  onChange,
  ariaLabel,
  id,
  disabled = false,
}: SwitchPillProps) {
  return (
    <button
      id={id}
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex h-6 w-10 shrink-0 cursor-pointer items-center rounded-full p-0.5 transition-colors duration-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-sky-400/70 disabled:cursor-not-allowed disabled:opacity-50 ${
        checked
          ? "bg-sky-500/90 shadow-[inset_0_1px_1px_rgba(255,255,255,0.28),0_0_12px_rgba(56,189,248,0.45)]"
          : "bg-white/15 ring-1 ring-inset ring-[var(--glass-border)]"
      }`}
    >
      <span
        className={`pointer-events-none block h-5 w-5 rounded-full bg-white shadow-[0_2px_6px_rgba(0,0,0,0.35)] transition-transform duration-200 ease-out ${
          checked ? "translate-x-4" : "translate-x-0"
        }`}
      />
    </button>
  );
}
