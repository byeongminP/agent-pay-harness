type Props = { size?: number };

/** Icon box in design px, multiplied by the global UI scale (--u). */
export const px = (n: number) => ({ width: `calc(${n} * var(--u))`, height: `calc(${n} * var(--u))` });

export function ReceiptIcon({ size = 16 }: Props) {
  return (
    <svg style={px(size)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinejoin="round" strokeLinecap="round" aria-hidden>
      <path d="M6 3h12v18l-2-1.4-2 1.4-2-1.4-2 1.4-2-1.4L6 21z" />
      <path d="M9 8h6M9 12h6" />
    </svg>
  );
}

export function ShieldOff({ size = 20 }: Props) {
  return (
    <svg style={px(size)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinejoin="round" strokeLinecap="round" aria-hidden>
      <path d="M12 3l7 3v5.5c0 4.5-3 8-7 9.5-4-1.5-7-5-7-9.5V6z" />
      <path d="M5 20L19 4" />
    </svg>
  );
}

export function ShieldOn({ size = 20 }: Props) {
  return (
    <svg style={px(size)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinejoin="round" strokeLinecap="round" aria-hidden>
      <path d="M12 3l7 3v5.5c0 4.5-3 8-7 9.5-4-1.5-7-5-7-9.5V6z" />
      <path d="M8.5 12l2.5 2.5 4.5-5" />
    </svg>
  );
}

export function ChartIcon() {
  return (
    <svg style={px(15)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden>
      <path d="M5 20V12M12 20V5M19 20v-9" />
    </svg>
  );
}

export function MicIcon() {
  return (
    <svg style={px(14)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden>
      <rect x="9" y="3" width="6" height="11" rx="3" />
      <path d="M5 11a7 7 0 0 0 14 0M12 18v3" />
    </svg>
  );
}

export function PlayIcon() {
  return (
    <svg style={px(13)} viewBox="0 0 24 24" fill="currentColor" aria-hidden>
      <path d="M7 4.5v15l12-7.5z" />
    </svg>
  );
}

export function Chevron({ dir, className }: { dir: "right" | "left" | "down"; className?: string }) {
  const d = dir === "left" ? "M15 5l-7 7 7 7" : "M9 5l7 7-7 7";
  return (
    <svg className={className} style={{ ...px(14), ...(dir === "down" ? { transform: "rotate(90deg)" } : {}) }} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
      <path d={d} />
    </svg>
  );
}

export function Fingerprint() {
  return (
    <svg style={px(26)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
      <path d="M12 11v3.5c0 2 .6 3.8 1.6 5.3M8.5 20c-.8-1.4-1.3-3.100-1.300-5V11a4.800 4.800 0 0 1 9.600 0v1.500M5 17c-.4-1-.6-2.100-.6-3.300V11a7.600 7.600 0 0 1 15.200 0v2.500c0 1.700.3 3.100.9 4.300M12 15.500c0 1.800.4 3.200 1.100 4.500" />
    </svg>
  );
}
