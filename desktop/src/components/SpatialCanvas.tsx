import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, Plug, Sparkles, Unlink, Wifi, WifiOff } from "lucide-react";
import {
  describeTunnelLink,
  formatCompactDeviceName,
  formatSlotId,
  getModeBadge,
  inferDeviceKind,
  inferPeerOs,
} from "../lib/format";
import { useTailCable } from "../lib/store";
import { buildSideTreeBranches, type MeasuredNodeBox } from "../lib/treeGeometry";
import type {
  DeviceKind,
  SharedSlotInfo,
  UsbDeviceSummary,
} from "../lib/types";
import { DevicePopover, type InspectedNode } from "./DevicePopover";
import { DeviceSilhouetteSvg, HostComputerSvg, PeerPortalSvg } from "./HardwareArt";

interface SpatialDeviceItem {
  id: string;
  side: "left" | "right";
  origin: InspectedNode["origin"];
  title: string;
  slotId: string;
  modeShort: string;
  modeAccent: "sky" | "emerald" | "amber" | "violet" | "slate";
  kind: DeviceKind;
  glowAccent: "idle" | "emerald" | "sky" | "amber";
  statusCaption?: string;
  animatedBranch: boolean;
  branchColor: string;
  inspected: InspectedNode;
  attachmentId?: string;
  peerHostname?: string;
}

interface BranchGeometry {
  id: string;
  path: string;
  color: string;
  animated: boolean;
  reverse?: boolean;
}

interface TunnelGeometry {
  path: string;
  midX: number;
  midY: number;
}

interface DragState {
  item: SpatialDeviceItem;
  startClientX: number;
  startClientY: number;
  clientX: number;
  clientY: number;
  stageX: number;
  stageY: number;
  active: boolean;
  hoverZone: "left" | "right" | null;
}

function buildTetherPath(x1: number, y1: number, x2: number, y2: number): string {
  const midX = (x1 + x2) / 2;
  const sag = Math.min(72, Math.abs(x2 - x1) * 0.24 + 28);
  const ctrlY = Math.min(y1, y2) - sag * 0.35;
  return `M ${x1.toFixed(1)} ${y1.toFixed(1)} Q ${midX.toFixed(1)} ${ctrlY.toFixed(1)} ${x2.toFixed(1)} ${y2.toFixed(1)}`;
}

function isPointInsideRect(x: number, y: number, rect: DOMRect | undefined): boolean {
  if (!rect || (rect.width === 0 && rect.height === 0)) return false;
  return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
}

export function SpatialCanvas() {
  const {
    t,
    locale,
    resolvedTheme,
    hostInfo,
    hostOs,
    status,
    daemonOnline,
    daemonRunning,
    setActiveDrawer,
    peers,
    pairedLanPeers,
    selectedPeer,
    localDevices,
    sharedSlots,
    attachments,
    remoteSlots,
    loadingRemoteSlots,
    shareLocalToPeer,
    unshareSlot,
    attachSlot,
    detachAttachment,
    unpairLanPeer,
    busyAction,
  } = useTailCable();

  const isLight = resolvedTheme === "light";
  const stageRef = useRef<HTMLDivElement | null>(null);
  const leftZoneRef = useRef<HTMLDivElement | null>(null);
  const rightZoneRef = useRef<HTMLDivElement | null>(null);
  const leftHubRef = useRef<HTMLDivElement | null>(null);
  const rightHubRef = useRef<HTMLDivElement | null>(null);
  const leftTunnelAnchorRef = useRef<HTMLDivElement | null>(null);
  const rightTunnelAnchorRef = useRef<HTMLDivElement | null>(null);
  const nodeAnchorsRef = useRef<Map<string, HTMLDivElement>>(new Map());
  const nodeBoxesRef = useRef<Map<string, HTMLDivElement>>(new Map());

  const [hoveredNodeId, setHoveredNodeId] = useState<string | null>(null);
  const [inspected, setInspected] = useState<InspectedNode | null>(null);
  const [drag, setDrag] = useState<DragState | null>(null);
  const dragRef = useRef<DragState | null>(null);
  const isDraggingSession = drag !== null;
  const [branches, setBranches] = useState<BranchGeometry[]>([]);
  const [tunnelArc, setTunnelArc] = useState<TunnelGeometry | null>(null);
  const [hubCoords, setHubCoords] = useState<{
    left: { x: number; y: number } | null;
    right: { x: number; y: number } | null;
  }>({ left: null, right: null });

  const isPaired = Boolean(selectedPeer);
  const selfHostname =
    status?.mesh.self_node?.hostname?.trim() || hostInfo.hostname || "MacBook";
  const selfIp = status?.mesh.self_node?.tailnet_ips?.[0] ?? null;

  // Build spatial nodes for Left Tree (Local Host) and Right Tree (Selected Peer)
  const { leftNodes, rightNodes, hasActiveBridge } = useMemo(() => {
    const sharedBySlot = new Map<string, SharedSlotInfo>();
    for (const s of sharedSlots) {
      sharedBySlot.set(s.slot_id, s);
    }

    const left: SpatialDeviceItem[] = [];
    const right: SpatialDeviceItem[] = [];
    let bridgedCount = 0;

    // 1. Local physical USB devices
    for (const dev of localDevices) {
      const slotId = formatSlotId(dev.slot);
      const sharedInfo = sharedBySlot.get(slotId);
      const modeMeta = getModeBadge(dev.device.inferred_mode, locale);
      const kind = inferDeviceKind(dev.device);
      const title = formatCompactDeviceName(dev.device, locale);

      const sharedToFocusedPeer = Boolean(
        selectedPeer &&
          sharedInfo &&
          (sharedInfo.policy.allow_peers?.includes(selectedPeer.hostname) ||
            sharedInfo.active_lease_holder === selectedPeer.hostname),
      );

      if (sharedToFocusedPeer && sharedInfo) {
        bridgedCount += 1;
        right.push({
          id: `local-shared:${slotId}`,
          side: "right",
          origin: "local_shared",
          title,
          slotId,
          modeShort: modeMeta.shortLabel,
          modeAccent: modeMeta.accent,
          kind,
          glowAccent: "emerald",
          statusCaption: t("canvas.badgeFromLocal"),
          animatedBranch: true,
          branchColor: "#34D399",
          inspected: { origin: "local_shared", device: dev, slot: sharedInfo },
        });
      } else if (sharedInfo) {
        left.push({
          id: `local-shared-other:${slotId}`,
          side: "left",
          origin: "local_shared",
          title,
          slotId,
          modeShort: modeMeta.shortLabel,
          modeAccent: modeMeta.accent,
          kind,
          glowAccent: "emerald",
          statusCaption:
            sharedInfo.policy.allow_peers && sharedInfo.policy.allow_peers.length > 0
              ? `→ ${sharedInfo.policy.allow_peers[0]}`
              : t("canvas.badgeSharedAny"),
          animatedBranch: true,
          branchColor: "#34D399",
          inspected: { origin: "local_shared", device: dev, slot: sharedInfo },
        });
      } else {
        left.push({
          id: `local-idle:${slotId}`,
          side: "left",
          origin: "local_idle",
          title,
          slotId,
          modeShort: modeMeta.shortLabel,
          modeAccent: modeMeta.accent,
          kind,
          glowAccent: "idle",
          animatedBranch: false,
          branchColor: "var(--branch-idle)",
          inspected: { origin: "local_idle", device: dev },
        });
      }
    }

    // 2. Remote slots attached locally (dock onto Left Tree with glowing cyan halo!)
    const attachedRemoteKey = new Set<string>();
    for (const att of attachments) {
      const peerFromAtt = peers.find(
        (p) =>
          p.hostname === att.peer_addr ||
          p.tailnet_ips.includes(att.peer_addr) ||
          att.attachment_id.startsWith(`${p.hostname}/`),
      );
      const matchingSlot = remoteSlots.find((s) => s.slot_id === att.slot_id);
      if (
        selectedPeer &&
        (peerFromAtt?.hostname === selectedPeer.hostname ||
          att.attachment_id.startsWith(`${selectedPeer.hostname}/`))
      ) {
        attachedRemoteKey.add(att.slot_id);
        bridgedCount += 1;
      }

      const usb: UsbDeviceSummary | null = matchingSlot?.current_device ?? null;
      const modeMeta = getModeBadge(usb?.inferred_mode ?? "unknown", locale);
      const isReenum = att.state === "reenumerating";
      const isStorageNfsFastpath = !isReenum && att.fast_path === "storage_nfs";
      const isStorageWebdavFastpath = !isReenum && att.fast_path === "storage";
      const isStorageFastpath = isStorageNfsFastpath || isStorageWebdavFastpath;
      const isAdbFastpath = Boolean(
        !isReenum &&
          !isStorageFastpath &&
          (att.fast_path === "adb" ||
            (att.local_bridge_addr && (usb?.inferred_mode === "adb" || !usb))),
      );

      const fastpathGlow = isStorageFastpath || isAdbFastpath;
      const storageCaption = isStorageNfsFastpath
        ? att.volume_name
          ? t("canvas.badgeStorageNfsFastpath", { volume: att.volume_name })
          : t("canvas.badgeStorageNfsReady")
        : att.volume_name
          ? t("canvas.badgeStorageFastpath", { volume: att.volume_name })
          : t("canvas.badgeStorageReady");

      left.push({
        id: `remote-attached:${att.attachment_id}`,
        side: "left",
        origin: "remote_attached",
        title: usb ? formatCompactDeviceName(usb, locale) : (att.volume_name ?? att.slot_id),
        slotId: att.slot_id,
        modeShort: modeMeta.shortLabel,
        modeAccent: modeMeta.accent,
        kind: isStorageFastpath && !usb ? "storage" : inferDeviceKind(usb),
        glowAccent: isReenum ? "amber" : fastpathGlow ? "emerald" : "sky",
        statusCaption: isReenum
          ? t("canvas.badgeReenumerating")
          : isStorageFastpath
            ? storageCaption
            : isAdbFastpath && att.local_bridge_addr
              ? t("canvas.badgeAdbFastpath", { addr: att.local_bridge_addr })
              : t("canvas.badgeAttachedLocal"),
        animatedBranch: true,
        branchColor: isReenum ? "#FBBF24" : fastpathGlow ? "#34D399" : "#38BDF8",
        attachmentId: att.attachment_id,
        peerHostname: peerFromAtt?.hostname ?? att.peer_addr,
        inspected: {
          origin: "remote_attached",
          peer: peerFromAtt,
          attachment: att,
          slot: matchingSlot,
        },
      });
    }

    // 3. Remote peer's exported slots not yet attached locally (on Right Tree)
    if (selectedPeer) {
      for (const rSlot of remoteSlots) {
        if (attachedRemoteKey.has(rSlot.slot_id)) continue;
        const usb = rSlot.current_device ?? null;
        const modeMeta = getModeBadge(usb?.inferred_mode ?? "unknown", locale);
        const prefersStorage =
          rSlot.preferred_fast_path === "storage" ||
          rSlot.preferred_fast_path === "storage_nfs";
        right.push({
          id: `remote-avail:${selectedPeer.hostname}/${rSlot.slot_id}`,
          side: "right",
          origin: "remote_available",
          title: usb
            ? formatCompactDeviceName(usb, locale)
            : (rSlot.storage_volume_name ?? rSlot.slot_id),
          slotId: rSlot.slot_id,
          modeShort: modeMeta.shortLabel,
          modeAccent: modeMeta.accent,
          kind: prefersStorage && !usb ? "storage" : inferDeviceKind(usb),
          glowAccent: "idle",
          statusCaption: prefersStorage ? t("canvas.badgeRemoteStorageHint") : undefined,
          peerHostname: selectedPeer.hostname,
          animatedBranch: false,
          branchColor: "var(--branch-idle)",
          inspected: { origin: "remote_available", peer: selectedPeer, slot: rSlot },
        });
      }
    }

    return { leftNodes: left, rightNodes: right, hasActiveBridge: bridgedCount > 0 };
  }, [attachments, localDevices, locale, peers, remoteSlots, selectedPeer, sharedSlots, t]);

  const registerNodeAnchor = useCallback(
    (id: string) => (el: HTMLDivElement | null) => {
      if (el) nodeAnchorsRef.current.set(id, el);
      else nodeAnchorsRef.current.delete(id);
    },
    [],
  );

  const registerNodeBox = useCallback(
    (id: string) => (el: HTMLDivElement | null) => {
      if (el) nodeBoxesRef.current.set(id, el);
      else nodeBoxesRef.current.delete(id);
    },
    [],
  );

  // Compute pixel-accurate SVG curves connecting each Computer hub to its floating Device silhouettes
  const recomputeGeometry = useCallback(() => {
    const stageEl = stageRef.current;
    if (!stageEl) return;
    const stageRect = stageEl.getBoundingClientRect();
    if (stageRect.width === 0 || stageRect.height === 0) return;

    const relPoint = (el: HTMLElement | null): { x: number; y: number } | null => {
      if (!el) return null;
      const r = el.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) return null;
      return {
        x: r.left - stageRect.left + r.width / 2,
        y: r.top - stageRect.top + r.height / 2,
      };
    };

    const leftHub = relPoint(leftHubRef.current);
    const rightHub = relPoint(rightHubRef.current);
    setHubCoords({ left: leftHub, right: rightHub });

    const nextBranches: BranchGeometry[] = [];
    const appendForSide = (
      hub: { x: number; y: number } | null,
      items: SpatialDeviceItem[],
    ) => {
      if (!hub) return;
      const measuredBoxes: MeasuredNodeBox[] = [];
      const itemById = new Map<string, SpatialDeviceItem>();

      for (const item of items) {
        const anchor = nodeAnchorsRef.current.get(item.id);
        if (!anchor) continue;
        const anchorRect = anchor.getBoundingClientRect();
        if (anchorRect.width === 0 && anchorRect.height === 0) continue;

        const anchorX = anchorRect.left - stageRect.left + anchorRect.width / 2;
        const anchorY = anchorRect.top - stageRect.top;
        const boxRect = nodeBoxesRef.current.get(item.id)?.getBoundingClientRect();
        const hasBox = Boolean(boxRect && boxRect.width > 0 && boxRect.height > 0);

        measuredBoxes.push({
          id: item.id,
          anchorX,
          anchorY,
          left: hasBox && boxRect ? boxRect.left - stageRect.left : anchorX - 66,
          right: hasBox && boxRect ? boxRect.right - stageRect.left : anchorX + 66,
          top: hasBox && boxRect ? boxRect.top - stageRect.top : anchorY,
          bottom: hasBox && boxRect ? boxRect.bottom - stageRect.top : anchorY + 124,
        });
        itemById.set(item.id, item);
      }

      const routedPaths = buildSideTreeBranches(hub, measuredBoxes);
      for (const [id, path] of routedPaths) {
        const item = itemById.get(id);
        if (!item) continue;
        nextBranches.push({
          id: item.id,
          path,
          color: item.branchColor,
          animated: item.animatedBranch,
          reverse: item.origin === "remote_attached",
        });
      }
    };

    appendForSide(leftHub, leftNodes);
    appendForSide(rightHub, rightNodes);
    setBranches(nextBranches);

    if (isPaired) {
      const lt = relPoint(leftTunnelAnchorRef.current);
      const rt = relPoint(rightTunnelAnchorRef.current);
      if (lt && rt && rt.x > lt.x + 24) {
        const midX = (lt.x + rt.x) / 2;
        const archLift = Math.min(44, Math.max(24, (rt.x - lt.x) * 0.14));
        const ctrlY = Math.min(lt.y, rt.y) - archLift;
        // Apex of quadratic bezier at t=0.5 is 0.25*y1 + 0.5*ctrlY + 0.25*y2
        const apexY = 0.25 * lt.y + 0.5 * ctrlY + 0.25 * rt.y;
        setTunnelArc({
          path: `M ${lt.x.toFixed(1)} ${lt.y.toFixed(1)} Q ${midX.toFixed(1)} ${ctrlY.toFixed(1)} ${rt.x.toFixed(1)} ${rt.y.toFixed(1)}`,
          midX,
          midY: apexY,
        });
      } else {
        setTunnelArc(null);
      }
    } else {
      setTunnelArc(null);
    }
  }, [isPaired, leftNodes, rightNodes]);

  useLayoutEffect(() => {
    recomputeGeometry();
    const raf = window.requestAnimationFrame(recomputeGeometry);
    return () => window.cancelAnimationFrame(raf);
  }, [recomputeGeometry]);

  useEffect(() => {
    const stageEl = stageRef.current;
    if (!stageEl || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => recomputeGeometry());
    ro.observe(stageEl);
    window.addEventListener("resize", recomputeGeometry);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", recomputeGeometry);
    };
  }, [recomputeGeometry]);

  // Determine which drop zone a point hits (with DOM data-dropzone fallback for headless tests)
  const detectDropZone = useCallback((clientX: number, clientY: number): "left" | "right" | null => {
    const leftRect = leftZoneRef.current?.getBoundingClientRect();
    const rightRect = rightZoneRef.current?.getBoundingClientRect();
    if (isPointInsideRect(clientX, clientY, leftRect)) return "left";
    if (isPointInsideRect(clientX, clientY, rightRect)) return "right";

    // Fallback when running under jsdom (where rects are 0x0): inspect target element hierarchy
    if (typeof document.elementFromPoint === "function") {
      const el = document.elementFromPoint(clientX, clientY);
      const zoneEl = el?.closest?.("[data-dropzone]");
      const attr = zoneEl?.getAttribute("data-dropzone");
      if (attr === "left" || attr === "right") return attr;
    }
    return null;
  }, []);

  const commitDrop = useCallback(
    async (item: SpatialDeviceItem, targetZone: "left" | "right") => {
      if (item.side === targetZone) return;

      if (item.origin === "local_idle" && targetZone === "right") {
        // Least-privilege share: shareLocalToPeer blocks cleanly if offline / no peer / peer offline
        await shareLocalToPeer(item.slotId, selectedPeer);
        return;
      }

      if (item.origin === "local_shared" && targetZone === "left") {
        await unshareSlot(item.slotId);
        return;
      }

      if (item.origin === "remote_available" && targetZone === "left" && item.peerHostname) {
        await attachSlot(item.peerHostname, item.slotId, true);
        return;
      }

      if (item.origin === "remote_attached" && targetZone === "right" && item.attachmentId) {
        await detachAttachment(item.attachmentId);
      }
    },
    [attachSlot, detachAttachment, selectedPeer, shareLocalToPeer, unshareSlot],
  );

  // Pointer-driven drag lifecycle (listeners registered once per drag session via dragRef)
  useEffect(() => {
    if (!isDraggingSession) return;

    const handleMove = (e: PointerEvent) => {
      const current = dragRef.current;
      if (!current) return;
      const stageRect = stageRef.current?.getBoundingClientRect();
      const stageX = stageRect ? e.clientX - stageRect.left : e.clientX;
      const stageY = stageRect ? e.clientY - stageRect.top : e.clientY;
      const dist = Math.hypot(e.clientX - current.startClientX, e.clientY - current.startClientY);
      const active = current.active || dist >= 6;
      let hoverZone = active ? detectDropZone(e.clientX, e.clientY) : null;

      // Also check DOM target directly when events are dispatched synthetically in tests
      if (active && !hoverZone && e.target instanceof Element) {
        const attr = e.target.closest("[data-dropzone]")?.getAttribute("data-dropzone");
        if (attr === "left" || attr === "right") hoverZone = attr;
      }

      const next: DragState = {
        ...current,
        clientX: e.clientX,
        clientY: e.clientY,
        stageX,
        stageY,
        active,
        hoverZone,
      };
      dragRef.current = next;
      setDrag(next);
    };

    const handleUp = (e: PointerEvent) => {
      const current = dragRef.current;
      dragRef.current = null;
      setDrag(null);
      if (!current) return;

      if (!current.active) {
        setInspected(current.item.inspected);
        return;
      }

      let dropZone = detectDropZone(e.clientX, e.clientY) ?? current.hoverZone;
      if (!dropZone && e.target instanceof Element) {
        const attr = e.target.closest("[data-dropzone]")?.getAttribute("data-dropzone");
        if (attr === "left" || attr === "right") dropZone = attr;
      }

      if (dropZone && dropZone !== current.item.side) {
        void commitDrop(current.item, dropZone);
      }
    };

    const handleCancel = () => {
      dragRef.current = null;
      setDrag(null);
    };

    window.addEventListener("pointermove", handleMove);
    window.addEventListener("pointerup", handleUp);
    window.addEventListener("pointercancel", handleCancel);
    return () => {
      window.removeEventListener("pointermove", handleMove);
      window.removeEventListener("pointerup", handleUp);
      window.removeEventListener("pointercancel", handleCancel);
    };
  }, [commitDrop, detectDropZone, isDraggingSession]);

  const handleNodePointerDown = (item: SpatialDeviceItem) => (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const stageRect = stageRef.current?.getBoundingClientRect();
    const initial: DragState = {
      item,
      startClientX: e.clientX,
      startClientY: e.clientY,
      clientX: e.clientX,
      clientY: e.clientY,
      stageX: stageRect ? e.clientX - stageRect.left : e.clientX,
      stageY: stageRect ? e.clientY - stageRect.top : e.clientY,
      active: false,
      hoverZone: null,
    };
    dragRef.current = initial;
    setDrag(initial);
  };

  const tunnelInfo = selectedPeer
    ? describeTunnelLink(selectedPeer.link_path, selectedPeer.rtt_ms)
    : null;

  const canAcceptShareRight = Boolean(daemonRunning && selectedPeer?.online);

  const rightDropLabel = useMemo(() => {
    if (!drag?.active) return null;
    if (drag.item.origin === "local_idle") {
      if (canAcceptShareRight && selectedPeer) {
        return t("canvas.dropToShare", { peer: selectedPeer.hostname });
      }
      return t("canvas.dropBlockedOffline");
    }
    if (drag.item.origin === "remote_attached") {
      return t("canvas.dropToDetach");
    }
    return null;
  }, [canAcceptShareRight, drag, selectedPeer, t]);

  const leftDropLabel = useMemo(() => {
    if (!drag?.active) return null;
    if (drag.item.origin === "remote_available") {
      return t("canvas.dropToAttach");
    }
    if (drag.item.origin === "local_shared") {
      return t("canvas.dropToUnshare");
    }
    return null;
  }, [drag, t]);

  const leftZoneHighlight = Boolean(
    drag?.active && drag.item.side === "right" && drag.hoverZone === "left",
  );
  const rightZoneHighlight = Boolean(
    drag?.active && drag.item.side === "left" && drag.hoverZone === "right",
  );

  // Live glowing SVG tether beam connecting source host hub -> dragged cursor
  const tetherSvgPath = useMemo(() => {
    if (!drag?.active) return null;
    const originHub = drag.item.side === "left" ? hubCoords.left : hubCoords.right;
    if (!originHub) return null;
    return buildTetherPath(originHub.x, originHub.y, drag.stageX, drag.stageY);
  }, [drag, hubCoords]);

  const tetherColor =
    drag?.item.origin === "local_idle"
      ? canAcceptShareRight
        ? "#34D399"
        : "#FBBF24"
      : "#38BDF8";

  const renderDeviceNode = (item: SpatialDeviceItem) => {
    const isDraggingThis = Boolean(drag?.active && drag.item.id === item.id);
    const isHovered = hoveredNodeId === item.id;

    const ringClass =
      item.glowAccent === "emerald"
        ? "shadow-[0_0_28px_-4px_rgba(52,211,153,0.52)] ring-1 ring-emerald-400/45 bg-emerald-500/[0.08]"
        : item.glowAccent === "sky"
          ? "shadow-[0_0_28px_-4px_rgba(56,189,248,0.52)] ring-1 ring-sky-400/45 bg-sky-500/[0.08]"
          : item.glowAccent === "amber"
            ? "shadow-[0_0_28px_-4px_rgba(251,191,36,0.5)] ring-1 ring-amber-400/45 bg-amber-500/[0.08] animate-pulse"
            : isHovered
              ? "shadow-[0_0_26px_-6px_rgba(125,211,252,0.45)] ring-1 ring-sky-300/35 bg-white/[0.06]"
              : "bg-white/[0.025] ring-1 ring-white/[0.06]";

    const modeBadgeClass =
      item.modeAccent === "emerald"
        ? "bg-emerald-500/16 text-emerald-300 ring-emerald-400/25"
        : item.modeAccent === "amber"
          ? "bg-amber-500/16 text-amber-300 ring-amber-400/25"
          : item.modeAccent === "violet"
            ? "bg-violet-500/16 text-violet-300 ring-violet-400/25"
            : item.modeAccent === "sky"
              ? "bg-sky-500/16 text-sky-300 ring-sky-400/25"
              : "bg-white/10 text-[var(--ink-secondary)] ring-white/15";

    return (
      <div
        key={item.id}
        ref={registerNodeBox(item.id)}
        data-testid={`device-node-${item.slotId}`}
        data-origin={item.origin}
        role="button"
        tabIndex={0}
        onPointerDown={handleNodePointerDown(item)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            setInspected(item.inspected);
          }
        }}
        onMouseEnter={() => setHoveredNodeId(item.id)}
        onMouseLeave={() => setHoveredNodeId((cur) => (cur === item.id ? null : cur))}
        className={`group relative flex w-[132px] cursor-grab flex-col items-center text-center transition-all duration-200 active:cursor-grabbing ${
          isDraggingThis ? "scale-95 opacity-30" : "hover:-translate-y-1"
        }`}
      >
        {/* Top branch docking anchor */}
        <div
          ref={registerNodeAnchor(item.id)}
          className="mb-1.5 h-1.5 w-1.5 rounded-full transition-colors"
          style={{
            backgroundColor:
              item.animatedBranch || isHovered
                ? item.animatedBranch
                  ? item.branchColor
                  : "#7DD3FC"
                : "rgba(203, 213, 225, 0.45)",
          }}
        />

        {/* Minimalist floating hardware silhouette — NO boxy rectangle card */}
        <div
          className={`flex h-[68px] w-[68px] items-center justify-center rounded-[22px] transition-all duration-200 ${ringClass}`}
        >
          <DeviceSilhouetteSvg
            kind={item.kind}
            accent={item.glowAccent}
            className="h-[52px] w-[52px] drop-shadow-[0_6px_12px_rgba(0,0,0,0.35)] transition-transform duration-200 group-hover:scale-105"
          />
        </div>

        {/* Clean centered device label + tiny translucent mode pill */}
        <div
          title={item.title}
          className="mt-2 w-full max-w-[132px] truncate text-[12.5px] font-medium text-[var(--ink-primary)]"
        >
          {item.title}
        </div>
        <div className="mt-1 flex w-full max-w-[132px] items-center justify-center gap-1 overflow-hidden">
          <span
            data-testid={`device-mode-pill-${item.slotId}`}
            className={`shrink-0 whitespace-nowrap rounded-full px-1.5 py-[1px] text-[10px] font-medium ring-1 ${modeBadgeClass}`}
          >
            {item.modeShort}
          </span>
          <span
            data-testid={`device-slot-label-${item.slotId}`}
            title={item.slotId}
            className="min-w-0 truncate font-mono text-[10px] text-[var(--ink-muted)]"
          >
            {item.slotId}
          </span>
        </div>

        {item.statusCaption && (
          <div
            className={`mt-1 text-[10px] font-medium ${
              item.glowAccent === "emerald"
                ? "text-emerald-300"
                : item.glowAccent === "amber"
                  ? "text-amber-300"
                  : "text-sky-300"
            }`}
          >
            {item.statusCaption}
          </div>
        )}
      </div>
    );
  };

  return (
    <main
      ref={stageRef}
      data-testid="spatial-canvas"
      className="relative flex flex-1 flex-col overflow-hidden px-6 pb-5 pt-2"
    >
      {/* Full-canvas SVG overlay for silky cubic-bezier hardware branches, WireGuard Tunnel Arc & live drag tether */}
      <svg
        className="pointer-events-none absolute inset-0 z-0 h-full w-full overflow-visible"
        aria-hidden="true"
      >
        <defs>
          <linearGradient id="tc-tunnel-direct" x1="0%" y1="0%" x2="100%" y2="0%">
            <stop offset="0%" stopColor="#38BDF8" />
            <stop offset="50%" stopColor="#34D399" />
            <stop offset="100%" stopColor="#38BDF8" />
          </linearGradient>
          <linearGradient id="tc-tunnel-derp" x1="0%" y1="0%" x2="100%" y2="0%">
            <stop offset="0%" stopColor="#F59E0B" />
            <stop offset="50%" stopColor="#FBBF24" />
            <stop offset="100%" stopColor="#F59E0B" />
          </linearGradient>
          <filter id="tc-soft-glow" x="-30%" y="-30%" width="160%" height="160%">
            <feGaussianBlur stdDeviation="3.5" result="blur" />
            <feMerge>
              <feMergeNode in="blur" />
              <feMergeNode in="SourceGraphic" />
            </feMerge>
          </filter>
        </defs>

        {/* Silky Curved SVG Tree Branches */}
        {branches.map((b) => {
          const hovered = hoveredNodeId === b.id;
          const stroke = b.animated
            ? b.color
            : hovered
              ? "var(--branch-hover)"
              : b.color;
          return (
            <g key={b.id}>
              {(b.animated || hovered) && (
                <path
                  d={b.path}
                  fill="none"
                  stroke={b.animated ? b.color : "#38BDF8"}
                  strokeWidth="4.5"
                  strokeLinecap="round"
                  opacity="0.2"
                  filter="url(#tc-soft-glow)"
                />
              )}
              <path
                d={b.path}
                fill="none"
                stroke={stroke}
                strokeWidth={b.animated || hovered ? "2" : "1.5"}
                strokeLinecap="round"
                opacity={b.animated ? 0.85 : hovered ? 0.9 : 0.72}
              />
              {b.animated && (
                <path
                  d={b.path}
                  fill="none"
                  stroke="#FFFFFF"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeDasharray="6 18"
                  opacity="0.82"
                  className={b.reverse ? "animate-flow-reverse" : "animate-flow"}
                />
              )}
            </g>
          );
        })}

        {/* Horizontal WireGuard Tunnel Arc connecting Local Host <-> Selected Peer */}
        {tunnelArc && selectedPeer && tunnelInfo && (
          <g>
            <path
              d={tunnelArc.path}
              fill="none"
              stroke={
                !selectedPeer.online
                  ? "rgba(148,163,184,0.28)"
                  : tunnelInfo.kind === "derp"
                    ? "url(#tc-tunnel-derp)"
                    : "url(#tc-tunnel-direct)"
              }
              strokeWidth="6"
              strokeLinecap="round"
              opacity={selectedPeer.online ? 0.16 : 0.08}
              filter="url(#tc-soft-glow)"
            />
            <path
              d={tunnelArc.path}
              fill="none"
              stroke={
                !selectedPeer.online
                  ? "rgba(148,163,184,0.35)"
                  : tunnelInfo.kind === "derp"
                    ? "url(#tc-tunnel-derp)"
                    : "url(#tc-tunnel-direct)"
              }
              strokeWidth="2"
              strokeLinecap="round"
              strokeDasharray={selectedPeer.online ? undefined : "5 6"}
              opacity={selectedPeer.online ? 0.82 : 0.5}
            />
            {selectedPeer.online && hasActiveBridge && (
              <path
                d={tunnelArc.path}
                fill="none"
                stroke="#FFFFFF"
                strokeWidth="2.4"
                strokeLinecap="round"
                strokeDasharray="8 28"
                opacity="0.9"
                className="animate-flow"
              />
            )}
          </g>
        )}

        {/* Live Glowing SVG Tether Beam while dragging a USB device */}
        {tetherSvgPath && (
          <g>
            <path
              d={tetherSvgPath}
              fill="none"
              stroke={tetherColor}
              strokeWidth="8"
              strokeLinecap="round"
              opacity="0.24"
              filter="url(#tc-soft-glow)"
            />
            <path
              d={tetherSvgPath}
              fill="none"
              stroke={tetherColor}
              strokeWidth="2.4"
              strokeLinecap="round"
            />
            <path
              d={tetherSvgPath}
              fill="none"
              stroke="#FFFFFF"
              strokeWidth="2.2"
              strokeLinecap="round"
              strokeDasharray="7 17"
              className="animate-flow-fast"
            />
          </g>
        )}
      </svg>

      {/* Floating WireGuard Link Health Capsule at the apex of the Tunnel Arc */}
      {isPaired && selectedPeer && tunnelInfo && (
        <div
          data-testid="tunnel-health-pill"
          style={
            tunnelArc
              ? {
                  position: "absolute",
                  left: `${tunnelArc.midX}px`,
                  top: `${Math.max(10, tunnelArc.midY - 16)}px`,
                  transform: "translateX(-50%)",
                }
              : undefined
          }
          title={tunnelInfo.kind === "derp" ? t("canvas.derpTooltip") : undefined}
          className={`z-20 mx-auto mb-1 flex w-fit items-center gap-1.5 rounded-full px-3 py-1 text-[11.5px] font-medium backdrop-blur-xl transition-all ${
            !selectedPeer.online
              ? "glass-pill text-[var(--ink-muted)]"
              : tunnelInfo.kind === "derp"
                ? "bg-amber-500/18 text-amber-200 ring-1 ring-amber-400/45 shadow-[0_0_24px_-4px_rgba(251,191,36,0.45)]"
                : tunnelInfo.kind === "lan_direct" || tunnelInfo.kind === "direct"
                  ? "bg-emerald-500/16 text-emerald-200 ring-1 ring-emerald-400/40 shadow-[0_0_24px_-4px_rgba(52,211,153,0.42)]"
                  : "glass-pill text-sky-200"
          }`}
        >
          {!selectedPeer.online ? (
            <>
              <span className="h-1.5 w-1.5 rounded-full bg-slate-400/60" />
              <span>{t("canvas.tunnelOffline")}</span>
            </>
          ) : tunnelInfo.kind === "derp" ? (
            <>
              <AlertTriangle className="h-3.5 w-3.5 text-amber-300" />
              <span>
                {t("canvas.tunnelDerp", { region: tunnelInfo.region ?? "DERP" })}
                {tunnelInfo.rttText ? ` · ${tunnelInfo.rttText}` : ""}
              </span>
            </>
          ) : tunnelInfo.kind === "lan_direct" ? (
            <>
              <span className="h-1.5 w-1.5 rounded-full bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.95)]" />
              <span>
                {t("canvas.tunnelLanDirect")}
                {tunnelInfo.rttText ? ` · ${tunnelInfo.rttText}` : ""}
              </span>
            </>
          ) : tunnelInfo.kind === "direct" ? (
            <>
              <span className="h-1.5 w-1.5 rounded-full bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.95)]" />
              <span>
                {t("canvas.tunnelDirect")}
                {tunnelInfo.rttText ? ` · ${tunnelInfo.rttText}` : ""}
              </span>
            </>
          ) : (
            <>
              <Wifi className="h-3 w-3 text-sky-300" />
              <span>{t("canvas.tunnelPending")}</span>
            </>
          )}
        </div>
      )}

      {/* Main Spatial Trees Stage: Adaptive Solo (Centered Tree + Peer Portal) <-> Paired (Two Balanced Trees) */}
      <div
        className={`relative z-10 mx-auto flex w-full max-w-[1060px] flex-1 items-center justify-center gap-6 ${
          isPaired ? "grid grid-cols-2 items-stretch pt-5" : "flex-col lg:flex-row lg:items-center lg:gap-12"
        }`}
      >
        {/* LEFT TREE — THIS COMPUTER (Host A) */}
        <section
          ref={leftZoneRef}
          data-dropzone="left"
          data-testid="host-tree-local"
          className={`relative flex flex-col items-center rounded-3xl px-4 py-4 transition-all duration-200 ${
            isPaired ? "justify-start" : "min-w-[380px] flex-1 justify-center"
          } ${
            leftZoneHighlight
              ? "bg-sky-500/[0.09] ring-1 ring-sky-400/50 shadow-[0_0_48px_-12px_rgba(56,189,248,0.45)]"
              : ""
          }`}
        >
          {/* Host Computer Header & Illustration */}
          <div className="relative flex flex-col items-center">
            {leftZoneHighlight && (
              <div className="pointer-events-none absolute -inset-4 rounded-full border border-sky-400/55 bg-sky-400/[0.06] animate-orbit-pulse" />
            )}

            <div className="relative flex items-center">
              <HostComputerSvg
                os={hostOs}
                online={daemonOnline || localDevices.length > 0}
                isLight={isLight}
                highlighted={leftZoneHighlight}
                highlightTone="sky"
                className="h-[116px] w-[176px] drop-shadow-[0_14px_24px_rgba(0,0,0,0.28)]"
              />
              {/* Right-side horizontal tunnel anchor */}
              <div
                ref={leftTunnelAnchorRef}
                className="pointer-events-none absolute right-1 top-[52%] h-2 w-2"
              />
            </div>

            <div className="mt-1 flex items-center gap-1.5">
              <h2 className="text-[16px] font-semibold tracking-tight text-[var(--ink-primary)]">
                {selfHostname}
              </h2>
            </div>
            <p className="mt-0.5 text-[12px] text-[var(--ink-muted)]">
              {daemonOnline && selfIp
                ? t("canvas.localOnlineSub", { ip: selfIp })
                : t("canvas.localOfflineSub")}
            </p>

            {/* Drop magnetic pill cue when dragging from Right -> Left */}
            {leftDropLabel && leftZoneHighlight && (
              <div className="mt-2 rounded-full bg-sky-500/22 px-3 py-1 text-[11.5px] font-medium text-sky-200 ring-1 ring-sky-400/50">
                {leftDropLabel}
              </div>
            )}

            {/* Tree trunk root hub */}
            <div ref={leftHubRef} className="mt-3 h-2 w-2 rounded-full bg-sky-400/75 shadow-[0_0_10px_rgba(56,189,248,0.85)]" />
          </div>

          {/* Floating USB Device Branches beneath Local Host */}
          <div className="mt-12 flex w-full flex-wrap items-start justify-center gap-x-6 gap-y-9">
            {leftNodes.length > 0 ? (
              leftNodes.map(renderDeviceNode)
            ) : (
              <div className="flex max-w-[280px] flex-col items-center pt-2 text-center">
                <div className="flex h-12 w-12 items-center justify-center rounded-2xl bg-white/[0.04] text-[var(--ink-muted)] ring-1 ring-[var(--glass-border)]">
                  <Plug className="h-5 w-5" />
                </div>
                <div className="mt-2.5 text-[13px] font-medium text-[var(--ink-secondary)]">
                  {t("canvas.noLocalUsbTitle")}
                </div>
                <p className="mt-1 text-[11.5px] leading-relaxed text-[var(--ink-muted)]">
                  {t("canvas.noLocalUsbSub")}
                </p>
              </div>
            )}
          </div>
        </section>

        {/* RIGHT SIDE — PAIRED REMOTE PEER TREE OR SOLO PEER PORTAL */}
        <section
          ref={rightZoneRef}
          data-dropzone="right"
          data-testid={isPaired ? "host-tree-remote" : "peer-portal"}
          className={`relative flex flex-col items-center rounded-3xl px-4 py-4 transition-all duration-200 ${
            isPaired
              ? "justify-start"
              : "w-[280px] shrink-0 justify-center py-7"
          } ${
            rightZoneHighlight
              ? canAcceptShareRight || drag?.item.origin === "remote_attached"
                ? "bg-emerald-500/[0.09] ring-1 ring-emerald-400/50 shadow-[0_0_48px_-12px_rgba(52,211,153,0.45)]"
                : "bg-amber-500/[0.08] ring-1 ring-amber-400/45"
              : ""
          }`}
        >
          {isPaired && selectedPeer ? (
            <>
              <div
                className={`relative flex flex-col items-center transition-opacity duration-200 ${
                  selectedPeer.online ? "" : "opacity-65"
                }`}
              >
                {rightZoneHighlight && (
                  <div
                    className={`pointer-events-none absolute -inset-4 rounded-full border animate-orbit-pulse ${
                      canAcceptShareRight || drag?.item.origin === "remote_attached"
                        ? "border-emerald-400/55 bg-emerald-400/[0.06]"
                        : "border-amber-400/55 bg-amber-400/[0.06]"
                    }`}
                  />
                )}

                <div className="relative flex items-center">
                  {/* Left-side horizontal tunnel anchor */}
                  <div
                    ref={rightTunnelAnchorRef}
                    className="pointer-events-none absolute left-1 top-[52%] h-2 w-2"
                  />
                  <HostComputerSvg
                    os={inferPeerOs(selectedPeer)}
                    online={selectedPeer.online}
                    isLight={isLight}
                    highlighted={rightZoneHighlight}
                    highlightTone={canAcceptShareRight ? "emerald" : "amber"}
                    className={`h-[116px] w-[176px] drop-shadow-[0_14px_24px_rgba(0,0,0,0.28)] ${
                      selectedPeer.online ? "" : "grayscale-[35%]"
                    }`}
                  />
                </div>

                <h2 className="mt-1 text-[16px] font-semibold tracking-tight text-[var(--ink-primary)]">
                  {selectedPeer.hostname}
                </h2>
                <div className="mt-0.5 flex items-center justify-center gap-1.5 text-[12px] text-[var(--ink-muted)]">
                  <span>
                    {selectedPeer.online
                      ? t("canvas.remoteOnlineSub", {
                          ip: selectedPeer.tailnet_ips[0] ?? "Tailnet",
                        })
                      : t("canvas.remoteOfflineSub")}
                  </span>
                  {selectedPeer.online &&
                    (selectedPeer.tags?.includes("lan:paired") ||
                      selectedPeer.node_id.startsWith("lan-") ||
                      pairedLanPeers.some(
                        (p) =>
                          p.node_id === selectedPeer.node_id ||
                          p.hostname === selectedPeer.hostname,
                      )) && (
                      <>
                        <span aria-hidden="true" className="opacity-45">
                          ·
                        </span>
                        <button
                          type="button"
                          data-testid="online-peer-unpair-btn"
                          disabled={busyAction === `lan-unpair:${selectedPeer.node_id}`}
                          onClick={() =>
                            void unpairLanPeer(selectedPeer.node_id, selectedPeer.hostname)
                          }
                          className="cursor-pointer text-[11.5px] text-[var(--ink-muted)] transition-colors hover:text-rose-300 disabled:opacity-50"
                        >
                          {t("settings.unpair")}
                        </button>
                      </>
                    )}
                </div>

                {rightDropLabel && rightZoneHighlight && (
                  <div
                    className={`mt-2 rounded-full px-3 py-1 text-[11.5px] font-medium ring-1 ${
                      canAcceptShareRight || drag?.item.origin === "remote_attached"
                        ? "bg-emerald-500/22 text-emerald-200 ring-emerald-400/50"
                        : "bg-amber-500/22 text-amber-200 ring-amber-400/50"
                    }`}
                  >
                    {rightDropLabel}
                  </div>
                )}

                <div
                  ref={rightHubRef}
                  className={`mt-3 h-2 w-2 rounded-full ${
                    selectedPeer.online
                      ? "bg-emerald-400/80 shadow-[0_0_10px_rgba(52,211,153,0.85)]"
                      : "bg-slate-400/35"
                  }`}
                />
              </div>

              <div className="mt-12 flex w-full flex-wrap items-start justify-center gap-x-6 gap-y-9">
                {!selectedPeer.online ? (
                  <div
                    data-testid="remote-peer-offline-state"
                    className="flex max-w-[290px] flex-col items-center pt-2 text-center"
                  >
                    <div className="flex h-12 w-12 items-center justify-center rounded-2xl bg-white/[0.04] text-[var(--ink-muted)] ring-1 ring-[var(--glass-border)]">
                      <WifiOff className="h-5 w-5" />
                    </div>
                    <div className="mt-2.5 text-[13px] font-medium text-[var(--ink-secondary)]">
                      {t("canvas.remoteOfflineTitle")}
                    </div>
                    <p className="mt-1 text-[11.5px] leading-relaxed text-[var(--ink-muted)]">
                      {t("canvas.remoteOfflineSubHint")}
                    </p>
                    {(selectedPeer.tags?.includes("lan:paired") ||
                      selectedPeer.node_id.startsWith("lan-") ||
                      pairedLanPeers.some(
                        (p) =>
                          p.node_id === selectedPeer.node_id ||
                          p.hostname === selectedPeer.hostname,
                      )) && (
                      <button
                        type="button"
                        data-testid="offline-peer-unpair-btn"
                        disabled={busyAction === `lan-unpair:${selectedPeer.node_id}`}
                        onClick={() =>
                          void unpairLanPeer(selectedPeer.node_id, selectedPeer.hostname)
                        }
                        className="glass-pill mt-4 flex cursor-pointer items-center gap-1.5 rounded-full px-3.5 py-1.5 text-[12px] font-medium text-[var(--ink-secondary)] transition-colors hover:bg-rose-500/20 hover:text-rose-200 disabled:opacity-50"
                      >
                        <Unlink className="h-3.5 w-3.5" />
                        <span>{t("canvas.removePairedDevice")}</span>
                      </button>
                    )}
                  </div>
                ) : rightNodes.length > 0 ? (
                  rightNodes.map(renderDeviceNode)
                ) : loadingRemoteSlots ? (
                  <div className="pt-4 text-[12px] text-[var(--ink-muted)]">
                    {t("canvas.loadingRemote")}
                  </div>
                ) : (
                  <div className="flex max-w-[270px] flex-col items-center pt-2 text-center">
                    <div className="flex h-12 w-12 items-center justify-center rounded-2xl bg-white/[0.04] text-[var(--ink-muted)] ring-1 ring-[var(--glass-border)]">
                      <Sparkles className="h-5 w-5" />
                    </div>
                    <div className="mt-2.5 text-[13px] font-medium text-[var(--ink-secondary)]">
                      {t("canvas.noRemoteUsbTitle")}
                    </div>
                    <p className="mt-1 text-[11.5px] leading-relaxed text-[var(--ink-muted)]">
                      {t("canvas.noRemoteUsbSub", { peer: selectedPeer.hostname })}
                    </p>
                  </div>
                )}
              </div>
            </>
          ) : (
            /* Solo Mode: Inviting translucent floating Peer Portal */
            <div className="glass-card flex flex-col items-center rounded-3xl px-6 py-7 text-center">
              <PeerPortalSvg highlighted={rightZoneHighlight} className="h-[104px] w-[144px]" />
              <div className="mt-2 text-[14px] font-semibold text-[var(--ink-primary)]">
                {t("canvas.peerPortalTitle")}
              </div>
              <p className="mt-1.5 text-[12px] leading-relaxed text-[var(--ink-muted)]">
                {daemonRunning ? t("canvas.peerPortalSub") : t("canvas.peerPortalStartHint")}
              </p>
              <button
                type="button"
                data-testid="portal-lan-pair-btn"
                onClick={() => setActiveDrawer("lan-pair")}
                className="glass-pill mt-4 flex cursor-pointer items-center gap-1.5 rounded-full px-3.5 py-1.5 text-[12px] font-medium text-sky-200 transition-all hover:text-white"
              >
                <Wifi className="h-3.5 w-3.5 text-sky-300" />
                <span>{t("lan.pairButton")}</span>
              </button>
              {rightDropLabel && rightZoneHighlight && (
                <div className="mt-3 rounded-full bg-amber-500/20 px-3 py-1 text-[11px] font-medium text-amber-200 ring-1 ring-amber-400/40">
                  {rightDropLabel}
                </div>
              )}
            </div>
          )}
        </section>
      </div>

      {/* Whisper-quiet bottom interaction guide */}
      <footer className="relative z-10 mt-auto flex items-center justify-center pt-2">
        <div className="flex flex-wrap items-center justify-center gap-1.5 rounded-full px-3.5 py-1 text-[11.5px] text-[var(--ink-muted)]">
          <span>{t("canvas.dragTipFooter")}</span>
          <span aria-hidden="true" className="opacity-45">
            ·
          </span>
          <button
            type="button"
            data-testid="footer-platform-matrix-btn"
            onClick={() => setActiveDrawer("doctor")}
            className="cursor-pointer font-medium text-sky-300/90 transition-colors hover:text-sky-200"
          >
            {t("canvas.platformMatrixBtn")}
          </button>
        </div>
      </footer>

      {/* Floating elevated Ghost Device following pointer during drag */}
      {drag?.active && (
        <div
          data-testid="drag-ghost"
          style={{
            position: "fixed",
            left: `${drag.clientX}px`,
            top: `${drag.clientY}px`,
            transform: "translate(-50%, -50%) scale(1.12)",
          }}
          className="pointer-events-none z-50 flex flex-col items-center"
        >
          <div className="flex h-[70px] w-[70px] items-center justify-center rounded-[22px] bg-slate-900/75 shadow-[0_0_38px_rgba(56,189,248,0.6)] ring-2 ring-sky-300/75 backdrop-blur-xl">
            <DeviceSilhouetteSvg
              kind={drag.item.kind}
              accent={drag.item.side === "left" ? "emerald" : "sky"}
              className="h-[52px] w-[52px]"
            />
          </div>
          <div className="mt-1.5 rounded-full bg-slate-950/85 px-2.5 py-0.5 text-[11px] font-medium text-white shadow-lg ring-1 ring-white/20">
            {drag.item.title}
          </div>
        </div>
      )}

      {/* Compact Apple-style Floating Device Popover on click */}
      {inspected && <DevicePopover item={inspected} onClose={() => setInspected(null)} />}
    </main>
  );
}
