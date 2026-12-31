import React from "react";
import type { DeviceKind, HostOs } from "../lib/types";

export function TailCableMarkSvg({ className = "w-5 h-5" }: { className?: string }) {
  return (
    <svg viewBox="0 0 32 32" fill="none" className={className} aria-hidden="true">
      <defs>
        <linearGradient id="tc-mark-arc" x1="4" y1="22" x2="28" y2="22" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#7DD3FC" />
          <stop offset="50%" stopColor="#38BDF8" />
          <stop offset="100%" stopColor="#34D399" />
        </linearGradient>
      </defs>
      <path
        d="M7 21C7 10.5 25 10.5 25 21"
        stroke="url(#tc-mark-arc)"
        strokeWidth="3.2"
        strokeLinecap="round"
        opacity="0.28"
      />
      <path
        d="M7 21C7 10.5 25 10.5 25 21"
        stroke="url(#tc-mark-arc)"
        strokeWidth="2.1"
        strokeLinecap="round"
      />
      <circle cx="16" cy="13.2" r="2.2" fill="#E0F2FE" />
      <circle cx="7" cy="21" r="3.4" fill="#0F172A" stroke="#7DD3FC" strokeWidth="1.8" />
      <circle cx="25" cy="21" r="3.4" fill="#0F172A" stroke="#34D399" strokeWidth="1.8" />
    </svg>
  );
}

interface HostComputerSvgProps {
  os: HostOs;
  online?: boolean;
  isLight?: boolean;
  highlighted?: boolean;
  highlightTone?: "emerald" | "sky" | "amber";
  className?: string;
}

/**
 * Refined custom SVG hardware illustration for MacBook Air, Windows PC, or Linux Host.
 */
export function HostComputerSvg({
  os,
  online = true,
  isLight = false,
  highlighted = false,
  highlightTone = "sky",
  className = "w-[172px] h-[116px]",
}: HostComputerSvgProps) {
  const uid = React.useId().replace(/:/g, "");
  const glowColor =
    highlightTone === "emerald"
      ? "#34D399"
      : highlightTone === "amber"
        ? "#FBBF24"
        : "#38BDF8";

  if (os === "windows") {
    return (
      <svg viewBox="0 0 220 148" fill="none" className={className} aria-hidden="true">
        <defs>
          <radialGradient id={`win-aura-${uid}`} cx="50%" cy="54%" r="48%">
            <stop offset="0%" stopColor={highlighted ? glowColor : "#38BDF8"} stopOpacity={highlighted ? "0.42" : online ? "0.22" : "0.08"} />
            <stop offset="100%" stopColor="#38BDF8" stopOpacity="0" />
          </radialGradient>
          <linearGradient id={`win-screen-${uid}`} x1="34" y1="18" x2="186" y2="112" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stopColor={online ? "#1E4C7A" : "#273041"} />
            <stop offset="48%" stopColor={online ? "#0E2A4B" : "#182030"} />
            <stop offset="100%" stopColor={online ? "#0B1E38" : "#121824"} />
          </linearGradient>
          <linearGradient id={`win-sheen-${uid}`} x1="40" y1="18" x2="136" y2="96" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stopColor="#FFFFFF" stopOpacity="0.24" />
            <stop offset="100%" stopColor="#FFFFFF" stopOpacity="0" />
          </linearGradient>
          <linearGradient id={`win-body-${uid}`} x1="16" y1="115" x2="204" y2="128" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stopColor={isLight ? "#64748B" : "#475569"} />
            <stop offset="50%" stopColor={isLight ? "#94A3B8" : "#64748B"} />
            <stop offset="100%" stopColor={isLight ? "#475569" : "#334155"} />
          </linearGradient>
        </defs>
        <ellipse cx="110" cy="84" rx="92" ry="54" fill={`url(#win-aura-${uid})`} />
        {/* Soft drop shadow */}
        <ellipse cx="110" cy="131" rx="86" ry="7" fill="rgba(0,0,0,0.34)" />
        {/* Display lid */}
        <rect x="34" y="18" width="152" height="96" rx="8" fill="#1E293B" stroke="rgba(255,255,255,0.22)" strokeWidth="1.4" />
        <rect x="40" y="24" width="140" height="84" rx="4.5" fill={`url(#win-screen-${uid})`} />
        {/* Stylized Windows bloom waves */}
        <path
          d="M40 84C68 58 112 96 180 56V108H40V84Z"
          fill={online ? "#38BDF8" : "#64748B"}
          opacity={online ? "0.22" : "0.08"}
        />
        <path
          d="M40 72C82 40 132 74 180 42V76C136 96 86 68 40 94V72Z"
          fill={online ? "#60A5FA" : "#475569"}
          opacity={online ? "0.18" : "0.06"}
        />
        <path d="M40 24H122L82 108H40V24Z" fill={`url(#win-sheen-${uid})`} />
        {/* Camera dot */}
        <circle cx="110" cy="21" r="1.4" fill="rgba(255,255,255,0.4)" />
        {/* Aluminum workstation base */}
        <path d="M18 116H202L194 125C192 127 189 128 186 128H34C31 128 28 127 26 125L18 116Z" fill={`url(#win-body-${uid})`} />
        <rect x="92" y="116" width="36" height="3.2" rx="1.6" fill="rgba(15,23,42,0.52)" />
        {/* Subtle bottom port hub dot */}
        <circle cx="110" cy="128" r="3.4" fill={online ? "#38BDF8" : "#94A3B8"} />
      </svg>
    );
  }

  if (os === "linux") {
    return (
      <svg viewBox="0 0 220 148" fill="none" className={className} aria-hidden="true">
        <defs>
          <radialGradient id={`lnx-aura-${uid}`} cx="50%" cy="54%" r="48%">
            <stop offset="0%" stopColor={highlighted ? glowColor : "#34D399"} stopOpacity={highlighted ? "0.42" : online ? "0.2" : "0.08"} />
            <stop offset="100%" stopColor="#34D399" stopOpacity="0" />
          </radialGradient>
          <linearGradient id={`lnx-screen-${uid}`} x1="36" y1="20" x2="184" y2="112" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stopColor={online ? "#123539" : "#222A36"} />
            <stop offset="100%" stopColor={online ? "#0B1B24" : "#141A24"} />
          </linearGradient>
        </defs>
        <ellipse cx="110" cy="82" rx="90" ry="52" fill={`url(#lnx-aura-${uid})`} />
        <ellipse cx="110" cy="131" rx="82" ry="7" fill="rgba(0,0,0,0.34)" />
        <rect x="36" y="18" width="148" height="94" rx="9" fill="#182230" stroke="rgba(255,255,255,0.2)" strokeWidth="1.4" />
        <rect x="43" y="25" width="134" height="80" rx="5" fill={`url(#lnx-screen-${uid})`} />
        {/* Minimal terminal telemetry accents */}
        <rect x="54" y="38" width="38" height="3.5" rx="1.75" fill="#34D399" opacity={online ? "0.7" : "0.25"} />
        <rect x="54" y="48" width="66" height="3" rx="1.5" fill="rgba(226,232,240,0.28)" />
        <rect x="54" y="57" width="50" height="3" rx="1.5" fill="rgba(226,232,240,0.2)" />
        <rect x="54" y="66" width="84" height="3" rx="1.5" fill="rgba(56,189,248,0.32)" />
        <rect x="86" y="112" width="48" height="10" rx="2" fill="#334155" />
        <rect x="64" y="121" width="92" height="6" rx="3" fill="#64748B" />
        <circle cx="110" cy="127" r="3.4" fill={online ? "#34D399" : "#94A3B8"} />
      </svg>
    );
  }

  // Default: Museum-grade sleek MacBook Air silhouette (inspired by Apple / Surge spatial trees)
  return (
    <svg viewBox="0 0 220 148" fill="none" className={className} aria-hidden="true">
      <defs>
        <radialGradient id={`mac-aura-${uid}`} cx="50%" cy="54%" r="48%">
          <stop
            offset="0%"
            stopColor={highlighted ? glowColor : "#60A5FA"}
            stopOpacity={highlighted ? "0.45" : online ? "0.25" : "0.14"}
          />
          <stop offset="100%" stopColor="#38BDF8" stopOpacity="0" />
        </radialGradient>
        <linearGradient id={`mac-lid-${uid}`} x1="34" y1="16" x2="186" y2="114" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#CBD5E1" stopOpacity="0.65" />
          <stop offset="50%" stopColor="#94A3B8" stopOpacity="0.4" />
          <stop offset="100%" stopColor="#64748B" stopOpacity="0.55" />
        </linearGradient>
        <linearGradient id={`mac-screen-${uid}`} x1="40" y1="22" x2="180" y2="108" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#5698E8" />
          <stop offset="35%" stopColor="#265EA8" />
          <stop offset="72%" stopColor="#16376B" />
          <stop offset="100%" stopColor="#0E2247" />
        </linearGradient>
        <radialGradient id={`mac-wallpaper-${uid}`} cx="62%" cy="38%" r="60%">
          <stop offset="0%" stopColor="#93C5FD" stopOpacity="0.65" />
          <stop offset="55%" stopColor="#38BDF8" stopOpacity="0.18" />
          <stop offset="100%" stopColor="#1E3A8A" stopOpacity="0" />
        </radialGradient>
        <linearGradient id={`mac-sheen-${uid}`} x1="40" y1="22" x2="128" y2="108" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#FFFFFF" stopOpacity="0.28" />
          <stop offset="100%" stopColor="#FFFFFF" stopOpacity="0" />
        </linearGradient>
        <linearGradient id={`mac-base-${uid}`} x1="12" y1="115" x2="208" y2="126" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor={isLight ? "#CBD5E1" : "#94A3B8"} />
          <stop offset="18%" stopColor={isLight ? "#F1F5F9" : "#E2E8F0"} />
          <stop offset="50%" stopColor={isLight ? "#E2E8F0" : "#CBD5E1"} />
          <stop offset="82%" stopColor={isLight ? "#F1F5F9" : "#E2E8F0"} />
          <stop offset="100%" stopColor={isLight ? "#94A3B8" : "#64748B"} />
        </linearGradient>
        <linearGradient id={`mac-base-bottom-${uid}`} x1="18" y1="122" x2="202" y2="129" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#475569" />
          <stop offset="50%" stopColor="#64748B" />
          <stop offset="100%" stopColor="#334155" />
        </linearGradient>
      </defs>

      {/* Ambient luminous halo */}
      <ellipse cx="110" cy="80" rx="96" ry="56" fill={`url(#mac-aura-${uid})`} />
      {/* Floor shadow */}
      <ellipse cx="110" cy="132" rx="90" ry="7" fill="rgba(0,0,0,0.34)" />

      {/* Outer aluminum display frame */}
      <rect x="33" y="16" width="154" height="99" rx="9.5" fill="#0F172A" stroke={`url(#mac-lid-${uid})`} strokeWidth="1.5" />
      {/* Inner black bezel */}
      <rect x="36.5" y="19.5" width="147" height="92" rx="6.5" fill="#090D16" />
      {/* Glowing Retina display */}
      <rect x="40" y="23" width="140" height="85" rx="3.5" fill={`url(#mac-screen-${uid})`} />
      <rect x="40" y="23" width="140" height="85" rx="3.5" fill={`url(#mac-wallpaper-${uid})`} />
      {/* Subtle abstract Sonoma/Sequoia horizon silk wave */}
      <path
        d="M40 84C68 62 114 90 148 64C162 53 172 52 180 56V108H40V84Z"
        fill="#7DD3FC"
        opacity="0.22"
      />
      {/* Diagonal glass sheen */}
      <path d="M40 23H114L76 108H40V23Z" fill={`url(#mac-sheen-${uid})`} />
      {/* Precision MacBook Air camera notch */}
      <path d="M100 23H120V25.5C120 26.8 118.9 27.8 117.6 27.8H102.4C101.1 27.8 100 26.8 100 25.5V23Z" fill="#090D16" />
      <circle cx="110" cy="25.4" r="0.9" fill="#334155" />

      {/* Precision milled aluminum unibody deck */}
      <path
        d="M14 115H206C207.2 115 208 116 207.7 117.2L206.4 121.6C205.6 124 203.4 125.6 200.9 125.6H19.1C16.6 125.6 14.4 124 13.6 121.6L12.3 117.2C12 116 12.8 115 14 115Z"
        fill={`url(#mac-base-${uid})`}
      />
      {/* Underside lip shadow */}
      <path
        d="M21 125.6H199C197 127.6 193.5 128.4 188 128.4H32C26.5 128.4 23 127.6 21 125.6Z"
        fill={`url(#mac-base-bottom-${uid})`}
      />
      {/* Center thumb indent */}
      <path d="M93 115H127V117.2C127 118.6 125.8 119.6 124.4 119.6H95.6C94.2 119.6 93 118.6 93 117.2V115Z" fill="rgba(15,23,42,0.28)" />
      {/* Active USB bus root dot */}
      <circle cx="110" cy="128.5" r="3.4" fill={online ? "#38BDF8" : "#94A3B8"} />
    </svg>
  );
}

export function PeerPortalSvg({
  highlighted = false,
  className = "w-[148px] h-[108px]",
}: {
  highlighted?: boolean;
  className?: string;
}) {
  return (
    <svg viewBox="0 0 180 132" fill="none" className={className} aria-hidden="true">
      <ellipse
        cx="90"
        cy="66"
        rx="74"
        ry="46"
        stroke={highlighted ? "rgba(251, 191, 36, 0.7)" : "rgba(148, 163, 184, 0.32)"}
        strokeWidth="1.4"
        strokeDasharray="5 6"
        className="animate-orbit-pulse"
      />
      <rect
        x="46"
        y="30"
        width="88"
        height="58"
        rx="8"
        fill="rgba(148, 163, 184, 0.08)"
        stroke={highlighted ? "rgba(251, 191, 36, 0.65)" : "rgba(203, 213, 225, 0.28)"}
        strokeWidth="1.4"
        strokeDasharray="4 4"
      />
      <path
        d="M34 90H146L141 96H39L34 90Z"
        fill="rgba(148, 163, 184, 0.14)"
        stroke="rgba(203, 213, 225, 0.24)"
        strokeWidth="1.2"
      />
      {/* Subtle wireless discovery arcs */}
      <path d="M78 58C84.5 52.5 95.5 52.5 102 58" stroke="rgba(125,211,252,0.55)" strokeWidth="1.8" strokeLinecap="round" />
      <path d="M83 64C86.8 60.8 93.2 60.8 97 64" stroke="rgba(52,211,153,0.65)" strokeWidth="1.8" strokeLinecap="round" />
      <circle cx="90" cy="69" r="2.5" fill="#7DD3FC" />
    </svg>
  );
}

interface DeviceSilhouetteSvgProps {
  kind: DeviceKind;
  accent?: "idle" | "emerald" | "sky" | "amber";
  className?: string;
}

/**
 * Minimalist luminous floating hardware silhouettes — NO cluttered rectangular card boxes.
 */
export function DeviceSilhouetteSvg({
  kind,
  accent = "idle",
  className = "w-14 h-14",
}: DeviceSilhouetteSvgProps) {
  const uid = React.useId().replace(/:/g, "");
  const screenTop =
    accent === "emerald"
      ? "#34D399"
      : accent === "sky"
        ? "#38BDF8"
        : accent === "amber"
          ? "#FBBF24"
          : "#60A5FA";
  const screenBottom =
    accent === "emerald"
      ? "#064E3B"
      : accent === "sky"
        ? "#0C4A6E"
        : accent === "amber"
          ? "#78350F"
          : "#1E3A5F";

  switch (kind) {
    case "iphone":
      return (
        <svg viewBox="0 0 64 64" fill="none" className={className} aria-hidden="true">
          <defs>
            <linearGradient id={`ip-${uid}`} x1="18" y1="8" x2="46" y2="56" gradientUnits="userSpaceOnUse">
              <stop offset="0%" stopColor={screenTop} stopOpacity="0.9" />
              <stop offset="100%" stopColor={screenBottom} />
            </linearGradient>
          </defs>
          <rect x="17" y="7" width="30" height="50" rx="7.5" fill="#0F172A" stroke="rgba(226,232,240,0.42)" strokeWidth="1.6" />
          <rect x="20" y="10" width="24" height="44" rx="5" fill={`url(#ip-${uid})`} />
          <rect x="27" y="12.2" width="10" height="2.6" rx="1.3" fill="#090D16" />
          <rect x="27" y="50.5" width="10" height="1.5" rx="0.75" fill="rgba(255,255,255,0.55)" />
        </svg>
      );

    case "ipad":
      return (
        <svg viewBox="0 0 64 64" fill="none" className={className} aria-hidden="true">
          <defs>
            <linearGradient id={`pd-${uid}`} x1="10" y1="12" x2="54" y2="52" gradientUnits="userSpaceOnUse">
              <stop offset="0%" stopColor={screenTop} stopOpacity="0.88" />
              <stop offset="100%" stopColor={screenBottom} />
            </linearGradient>
          </defs>
          <rect x="9" y="13" width="46" height="38" rx="6" fill="#0F172A" stroke="rgba(226,232,240,0.42)" strokeWidth="1.6" />
          <rect x="12.5" y="16.5" width="39" height="31" rx="3.2" fill={`url(#pd-${uid})`} />
          <circle cx="52.8" cy="32" r="1.2" fill="rgba(255,255,255,0.45)" />
        </svg>
      );

    case "android":
      return (
        <svg viewBox="0 0 64 64" fill="none" className={className} aria-hidden="true">
          <defs>
            <linearGradient id={`an-${uid}`} x1="18" y1="8" x2="46" y2="56" gradientUnits="userSpaceOnUse">
              <stop offset="0%" stopColor={screenTop} stopOpacity="0.92" />
              <stop offset="100%" stopColor={screenBottom} />
            </linearGradient>
          </defs>
          <rect x="17" y="7" width="30" height="50" rx="6" fill="#111827" stroke="rgba(226,232,240,0.42)" strokeWidth="1.6" />
          <rect x="19.8" y="10" width="24.4" height="44" rx="4" fill={`url(#an-${uid})`} />
          <circle cx="32" cy="13.2" r="1.4" fill="#090D16" />
          {/* Clean diagonal glass highlight */}
          <path d="M19.8 10H34L24 54H19.8V10Z" fill="rgba(255,255,255,0.14)" />
          <rect x="28" y="50.5" width="8" height="1.5" rx="0.75" fill="rgba(255,255,255,0.5)" />
        </svg>
      );

    case "board":
      return (
        <svg viewBox="0 0 64 64" fill="none" className={className} aria-hidden="true">
          <defs>
            <linearGradient id={`pcb-${uid}`} x1="12" y1="12" x2="52" y2="52" gradientUnits="userSpaceOnUse">
              <stop offset="0%" stopColor="#123846" />
              <stop offset="100%" stopColor="#0A1E2B" />
            </linearGradient>
          </defs>
          {/* PCB substrate */}
          <rect x="13" y="12" width="38" height="42" rx="5.5" fill={`url(#pcb-${uid})`} stroke="rgba(125,211,252,0.46)" strokeWidth="1.5" />
          {/* USB-C header at top */}
          <rect x="25" y="7.5" width="14" height="6" rx="2" fill="#CBD5E1" />
          {/* RF shield / MCU package */}
          <rect x="22" y="21" width="20" height="17" rx="2.5" fill="#94A3B8" fillOpacity="0.28" stroke="rgba(226,232,240,0.5)" strokeWidth="1.2" />
          <rect x="26" y="25" width="12" height="9" rx="1.5" fill={screenTop} fillOpacity="0.32" />
          {/* Gold GPIO pin headers */}
          {[18, 24, 30, 36, 42, 48].map((y) => (
            <React.Fragment key={y}>
              <circle cx="16.8" cy={y} r="1.4" fill="#FBBF24" opacity="0.82" />
              <circle cx="47.2" cy={y} r="1.4" fill="#FBBF24" opacity="0.82" />
            </React.Fragment>
          ))}
          {/* Live status LED */}
          <circle cx="32" cy="46.5" r="2.6" fill={screenTop} />
        </svg>
      );

    case "debugger":
      return (
        <svg viewBox="0 0 64 64" fill="none" className={className} aria-hidden="true">
          <defs>
            <linearGradient id={`dbg-${uid}`} x1="16" y1="14" x2="48" y2="54" gradientUnits="userSpaceOnUse">
              <stop offset="0%" stopColor="#1E293B" />
              <stop offset="100%" stopColor="#0F172A" />
            </linearGradient>
          </defs>
          {/* USB-C metal plug */}
          <rect x="24" y="8" width="16" height="9" rx="2.5" fill="#CBD5E1" />
          <rect x="27" y="10.5" width="3" height="2" rx="0.5" fill="#475569" />
          <rect x="34" y="10.5" width="3" height="2" rx="0.5" fill="#475569" />
          {/* Sleek debugger housing */}
          <rect x="17" y="16" width="30" height="36" rx="6.5" fill={`url(#dbg-${uid})`} stroke="rgba(226,232,240,0.4)" strokeWidth="1.5" />
          {/* TX/RX wave + telemetry LEDs */}
          <path d="M23 33H27L29.5 27.5L33 38L36 31.5L38 33H41" stroke={screenTop} strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" />
          <circle cx="27" cy="44" r="2.1" fill="#34D399" />
          <circle cx="37" cy="44" r="2.1" fill="#38BDF8" />
          {/* SWD pin tail */}
          <rect x="24" y="52" width="16" height="4.5" rx="1.5" fill="#64748B" />
        </svg>
      );

    case "storage":
      return (
        <svg viewBox="0 0 64 64" fill="none" className={className} aria-hidden="true">
          <rect x="23" y="9" width="18" height="11" rx="2" fill="#CBD5E1" />
          <rect x="26" y="12" width="3.5" height="3" rx="0.6" fill="#475569" />
          <rect x="34.5" y="12" width="3.5" height="3" rx="0.6" fill="#475569" />
          <rect x="19" y="19" width="26" height="36" rx="7" fill="#1E293B" stroke="rgba(226,232,240,0.4)" strokeWidth="1.5" />
          <circle cx="32" cy="44" r="3" fill={screenTop} opacity="0.85" />
        </svg>
      );

    default:
      return (
        <svg viewBox="0 0 64 64" fill="none" className={className} aria-hidden="true">
          <rect x="24" y="9" width="16" height="10" rx="2.5" fill="#CBD5E1" />
          <rect x="18" y="18" width="28" height="34" rx="7" fill="#1E293B" stroke="rgba(226,232,240,0.4)" strokeWidth="1.5" />
          <path d="M32 27V43M32 27L28 31M32 27L36 31" stroke={screenTop} strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round" />
          <circle cx="32" cy="44" r="2.2" fill={screenTop} />
        </svg>
      );
  }
}
