import {
  computed,
  platform,
  Scroll,
  signal,
  Text,
  View,
  type GestureResponderEvent,
  type ViewRef,
} from "nsh";
import { Button as BaseButton } from "nsh/base";
import {
  describeLinkPath,
  describeShareMode,
  formatCompanions,
  formatDeviceName,
  formatOsLabel,
  formatSlotId,
  formatVidPid,
  getModeMeta,
  getSlotStateMeta,
} from "../lib/format";
import type { AppStore } from "../lib/store";
import type {
  InferredDeviceMode,
  LocalAttachmentInfo,
  LocalUsbDeviceInfo,
  SharedSlotInfo,
} from "../lib/types";
import { Badge } from "../ui/Badge";
import { Banner } from "../ui/Banner";
import { ActionButton } from "../ui/Button";
import { Card } from "../ui/Card";
import { Icon, type IconName } from "../ui/Icon";

type DragPayload =
  | {
      kind: "share_local";
      slotId: string;
      deviceName: string;
      modeLabel: string;
      vidPid: string;
    }
  | {
      kind: "attach_remote";
      peer: string;
      slotId: string;
      deviceName: string;
      modeLabel: string;
      vidPid: string;
    }
  | {
      kind: "unshare_local";
      slotId: string;
      deviceName: string;
    }
  | {
      kind: "detach_remote";
      attachmentId: string;
      peer: string;
      slotId: string;
      deviceName: string;
    };

interface ActiveDrag {
  payload: DragPayload;
  startX: number;
  startY: number;
  x: number;
  y: number;
  active: boolean;
}

interface MeasuredRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

function deviceIconFor(mode: InferredDeviceMode): IconName {
  switch (mode) {
    case "adb":
    case "fastboot":
    case "qualcomm_edl":
    case "mtk_brom":
    case "dfu":
      return "smartphone";
    case "cdc_serial":
      return "terminal";
    case "jtag_swd":
    case "uf2_mass_storage":
      return "cpu";
    default:
      return "usb";
  }
}

function pointInRect(x: number, y: number, rect: MeasuredRect | null): boolean {
  if (!rect) return false;
  return x >= rect.x && x <= rect.x + rect.w && y >= rect.y && y <= rect.y + rect.h;
}

export function TopologyView(props: { store: AppStore }) {
  const s = props.store;

  let leftColumnRef: ViewRef | undefined;
  let rightColumnRef: ViewRef | undefined;
  let leftRect: MeasuredRect | null = null;
  let rightRect: MeasuredRect | null = null;

  const drag = signal<ActiveDrag | null>(null);
  const hoverTarget = signal<"left" | "right" | null>(null);

  const selectedPeer = () => s.selectedPeerObj();
  const selectedLink = () => {
    const p = selectedPeer();
    return p ? describeLinkPath(p.link_path, p.rtt_ms, s.locale()) : null;
  };

  const selfNode = () => s.meshStatus()?.self_node ?? null;
  const selfHostname = () =>
    selfNode()?.hostname || s.config().hostname || s.t("sidebar.localNode");
  const selfIp = () => selfNode()?.tailnet_ips?.[0] ?? null;

  const nodeBadge = () => {
    switch (s.nodeState()) {
      case "online":
        return { label: s.t("status.online"), tone: "success" as const };
      case "needs_login":
        return { label: s.t("status.needsLogin"), tone: "warning" as const };
      case "starting":
        return { label: s.t("status.starting"), tone: "info" as const };
      default:
        return { label: s.t("status.offline"), tone: "neutral" as const };
    }
  };

  // Slots shared to the currently selected peer (or all peers if allow_peers is empty)
  const sharedSlotsForSelectedPeer = computed<SharedSlotInfo[]>(() => {
    const peer = selectedPeer();
    const all = s.sharedSlots();
    if (!peer) return all;
    return all.filter((slot) => {
      const allow = slot.policy.allow_peers ?? [];
      return (
        allow.length === 0 ||
        allow.includes(peer.hostname) ||
        slot.active_lease_holder === peer.hostname
      );
    });
  });

  // Active remote attachments from the selected peer (or all peers if none selected)
  const attachmentsForLeft = computed<LocalAttachmentInfo[]>(() => s.attachments());

  function sharedSlotForLocal(dev: LocalUsbDeviceInfo): SharedSlotInfo | null {
    const slotId = formatSlotId(dev.slot);
    return (
      s.sharedSlots().find((slot) => slot.slot_id === slotId || slot.busid === dev.busid) ?? null
    );
  }

  function attachmentForRemoteSlot(peerHost: string, slotId: string): LocalAttachmentInfo | null {
    const targetId = `${peerHost}/${slotId}`;
    return (
      s
        .attachments()
        .find(
          (a) =>
            a.attachment_id === targetId || (a.peer_addr === peerHost && a.slot_id === slotId),
        ) ?? null
    );
  }

  function targetSideFor(payload: DragPayload): "left" | "right" {
    return payload.kind === "share_local" || payload.kind === "detach_remote" ? "right" : "left";
  }

  function refreshColumnBounds() {
    void leftColumnRef?.measure().then((m) => {
      if (m) {
        leftRect = {
          x: m.pagePosition.x,
          y: m.pagePosition.y,
          w: m.bounds.size.width,
          h: m.bounds.size.height,
        };
      }
    });
    void rightColumnRef?.measure().then((m) => {
      if (m) {
        rightRect = {
          x: m.pagePosition.x,
          y: m.pagePosition.y,
          w: m.bounds.size.width,
          h: m.bounds.size.height,
        };
      }
    });
  }

  function computeHoverZone(state: ActiveDrag): "left" | "right" | null {
    if (!state.active) return null;
    const expected = targetSideFor(state.payload);
    const dx = state.x - state.startX;
    if (expected === "right") {
      if (pointInRect(state.x, state.y, rightRect) || (!rightRect && dx >= 140)) {
        return "right";
      }
      // Also allow strong horizontal sweep past center even if y drifted slightly
      if (rightRect && state.x >= rightRect.x - 20 && dx >= 120) {
        return "right";
      }
      return null;
    } else {
      if (pointInRect(state.x, state.y, leftRect) || (!leftRect && dx <= -140)) {
        return "left";
      }
      if (leftRect && state.x <= leftRect.x + leftRect.w + 20 && dx <= -120) {
        return "left";
      }
      return null;
    }
  }

  function beginDrag(payload: DragPayload, e: GestureResponderEvent) {
    refreshColumnBounds();
    drag.set({
      payload,
      startX: e.pageX,
      startY: e.pageY,
      x: e.pageX,
      y: e.pageY,
      active: false,
    });
    hoverTarget.set(null);
  }

  function updateDragPoint(pageX: number, pageY: number) {
    const cur = drag();
    if (!cur) return;
    const dx = pageX - cur.startX;
    const dy = pageY - cur.startY;
    const active = cur.active || Math.hypot(dx, dy) >= 6;
    const next: ActiveDrag = {
      ...cur,
      x: pageX,
      y: pageY,
      active,
    };
    drag.set(next);
    hoverTarget.set(computeHoverZone(next));
  }

  function updateDrag(e: GestureResponderEvent) {
    updateDragPoint(e.pageX, e.pageY);
  }

  function cancelDrag() {
    drag.set(null);
    hoverTarget.set(null);
  }

  function finishDragPoint(pageX: number, pageY: number) {
    const cur = drag();
    if (!cur) return;
    const dx = pageX - cur.startX;
    const dy = pageY - cur.startY;
    const finalState: ActiveDrag = {
      ...cur,
      x: pageX,
      y: pageY,
      active: cur.active || Math.hypot(dx, dy) >= 6,
    };
    const zone = computeHoverZone(finalState);
    drag.set(null);
    hoverTarget.set(null);

    if (!finalState.active || !zone) return;

    const payload = finalState.payload;
    if (payload.kind === "share_local" && zone === "right") {
      void shareToSelectedPeer(payload.slotId);
    } else if (payload.kind === "attach_remote" && zone === "left") {
      void s.attachRemoteSlot({
        peer: payload.peer,
        slotId: payload.slotId,
        sticky: true,
      });
    } else if (payload.kind === "unshare_local" && zone === "left") {
      void s.unshareSlot(payload.slotId);
    } else if (payload.kind === "detach_remote" && zone === "right") {
      void s.detachAttachment(payload.attachmentId);
    }
  }

  function finishDrag(e: GestureResponderEvent) {
    finishDragPoint(e.pageX, e.pageY);
  }

  async function shareToSelectedPeer(slotId: string) {
    await s.shareLocalToPeer(slotId, selectedPeer());
  }

  const isDraggingRight = () => {
    const d = drag();
    return Boolean(d?.active && targetSideFor(d.payload) === "right");
  };

  const canDropShareRight = () =>
    s.nodeState() === "online" && Boolean(selectedPeer()?.online);

  const isDraggingLeft = () => {
    const d = drag();
    return Boolean(d?.active && targetSideFor(d.payload) === "left");
  };

  const ghostActionText = () => {
    const d = drag();
    if (!d) return "";
    const peerName = selectedPeer()?.hostname ?? s.t("topo.right.title");
    switch (d.payload.kind) {
      case "share_local":
        return s.t("topo.ghost.shareTo", { peer: peerName });
      case "attach_remote":
        return s.t("topo.ghost.attachLocal");
      case "unshare_local":
        return s.t("topo.ghost.unshare");
      case "detach_remote":
        return s.t("topo.ghost.detach");
    }
  };

  const centerPipeTone = () => {
    if (hoverTarget() === "right" || hoverTarget() === "left") return "primary" as const;
    if (s.nodeState() !== "online" || !selectedPeer()?.online) return "neutral" as const;
    const link = selectedLink();
    if (link?.kind === "direct") return "success" as const;
    if (link?.kind === "derp") return "warning" as const;
    return "info" as const;
  };

  const pipeLineClass = () => {
    switch (centerPipeTone()) {
      case "primary":
        return "bg-primary";
      case "success":
        return "bg-success";
      case "warning":
        return "bg-warning";
      case "info":
        return "bg-info";
      default:
        return "bg-border";
    }
  };

  return (
    <View
      class="flex-1"
      onTouchMove={updateDrag}
      onTouchEnd={finishDrag}
      onTouchCancel={cancelDrag}
      onMouseMove={(e) => {
        if (!drag()) return;
        if (e.pressedButton === null) {
          cancelDrag();
        } else {
          updateDragPoint(e.pagePosition.x, e.pagePosition.y);
        }
      }}
      onMouseUp={(e) => {
        if (drag()) {
          finishDragPoint(e.pagePosition.x, e.pagePosition.y);
        }
      }}
    >
      <Scroll class="flex-1" contentClass="p-5 gap-4">
        {/* Compact Node Bar + Paired Computer Selector */}
        <View class="gap-3 rounded-xl border border-border bg-card p-3.5">
          {/* Top Row: Local Node Info */}
          <View class="flex-row flex-wrap items-center justify-between gap-3">
            <View class="flex-row flex-wrap items-center gap-2.5">
              <Badge label={nodeBadge().label} tone={nodeBadge().tone} dot />
              <Text class="font-mono text-sm font-semibold text-card-foreground">
                {selfHostname()}
              </Text>
              <If when={selfIp()}>
                {(ip) => (
                  <ActionButton
                    testID="topo-copy-ip-btn"
                    label={ip()}
                    icon="copy"
                    variant="outline"
                    size="sm"
                    onPress={() =>
                      void s.copyText(ip(), s.t("topo.nodeBar.copyIpToast", { ip: ip() }))
                    }
                  />
                )}
              </If>
              <Badge
                label={
                  s.config().controlMode === "headscale" && s.config().controlUrl.trim()
                    ? `${s.t("topo.nodeBar.controlHeadscale")} · ${s.config().controlUrl.trim()}`
                    : s.t("topo.nodeBar.controlTailscale")
                }
                tone="neutral"
              />
            </View>

            <ActionButton
              testID="topo-open-settings-btn"
              label={s.t("action.openSettings")}
              icon="settings"
              variant="ghost"
              size="sm"
              onPress={() => s.activeTab.set("settings")}
            />
          </View>

          {/* Paired Computer Selector Strip */}
          <View class="gap-2 border-t border-border pt-2.5">
            <View class="flex-row items-center justify-between">
              <View class="flex-row items-center gap-1.5">
                <Icon name="network" size={13} color="muted-foreground" />
                <Text class="text-xs font-medium text-muted-foreground">
                  {s.t("topo.pairStrip.label")}
                </Text>
              </View>
              <Text class="text-[11px] text-muted-foreground">
                {s.t("topo.pairStrip.onlineCount", {
                  online: s.peers().filter((p) => p.online).length,
                  total: s.peers().length,
                })}
              </Text>
            </View>

            <If
              when={s.peers().length > 0}
              else={
                <Text class="text-xs text-muted-foreground">{s.t("topo.pairStrip.empty")}</Text>
              }
            >
              <View class="flex-row flex-wrap gap-2">
                <Each of={s.peers()} key={(p) => p.node_id}>
                  {(peer) => {
                    const isSelected = () => s.selectedPeer() === peer().hostname;
                    const link = () => describeLinkPath(peer().link_path, peer().rtt_ms, s.locale());
                    return (
                      <BaseButton
                        testID={`topo-peer-chip-${peer().hostname}`}
                        selected={isSelected()}
                        onPress={() => void s.selectPeer(peer().hostname)}
                        class="flex-row items-center gap-2 rounded-lg border border-border bg-surface-subtle px-3 py-1.5 hover:bg-secondary selected:border-primary selected:bg-info-surface/60 transition-colors"
                      >
                        <View
                          class={`h-2 w-2 rounded-full ${peer().online ? "bg-success" : "bg-muted-foreground"}`}
                        />
                        <Text
                          class={`text-xs ${isSelected() ? "font-semibold text-foreground" : "font-medium text-muted-foreground"}`}
                        >
                          {peer().hostname}
                        </Text>
                        <If
                          when={peer().online}
                          else={<Badge label={s.t("topo.pairStrip.offlineTag")} tone="neutral" />}
                        >
                          <Badge label={link().label} tone={link().tone} />
                        </If>
                      </BaseButton>
                    );
                  }}
                </Each>
              </View>
            </If>
          </View>
        </View>

        {/* Main 3-Column Visual Dual-Host Architecture Diagram */}
        <View class="flex-row items-stretch gap-3">
          {/* LEFT BOX — Host A (This Computer) */}
          <View
            ref={(el) => (leftColumnRef = el)}
            testID="topo-left-computer"
            class={`flex-1 rounded-2xl border bg-card p-4 gap-4 transition-colors ${
              hoverTarget() === "left"
                ? "border-2 border-primary bg-info-surface/25"
                : isDraggingLeft()
                  ? "border-primary/50"
                  : "border-border"
            }`}
          >
            {/* Left Computer Header */}
            <View class="flex-row items-center justify-between gap-2 border-b border-border pb-3">
              <View class="flex-1 flex-row items-center gap-2.5">
                <View class="h-9 w-9 items-center justify-center rounded-xl bg-info-surface">
                  <Icon name="laptop" size={18} color="info-text" />
                </View>
                <View class="flex-1">
                  <View class="flex-row items-center gap-1.5">
                    <Text role="header" class="text-sm font-semibold text-card-foreground">
                      {s.t("topo.left.title")}
                    </Text>
                    <Badge label={formatOsLabel(platform.os)} tone="neutral" />
                  </View>
                  <Text class="truncate font-mono text-[11px] text-muted-foreground">
                    {selfHostname()}
                    {selfIp() ? ` · ${selfIp()}` : ""}
                  </Text>
                </View>
              </View>
              <ActionButton
                testID="topo-scan-usb-btn"
                label={s.t("action.scanUsb")}
                icon="refresh"
                variant="ghost"
                size="sm"
                busy={s.refreshing()}
                onPress={() => void s.refreshAll(false)}
              />
            </View>

            {/* Zone 1: Local Physical USB Devices (Drag Right -> Share) */}
            <View class="gap-2">
              <View class="gap-0.5">
                <View class="flex-row items-center justify-between">
                  <Text class="text-xs font-semibold text-foreground">
                    {s.t("topo.left.localSection")}
                  </Text>
                  <Badge label={String(s.localDevices().length)} tone="neutral" mono />
                </View>
                <Text class="text-[11px] text-muted-foreground">{s.t("topo.left.localHint")}</Text>
              </View>

              <If
                when={s.localDevices().length > 0}
                else={
                  <View class="items-center gap-1.5 rounded-xl border border-border bg-surface-subtle px-4 py-6">
                    <Icon name="usb" size={20} color="muted-foreground" />
                    <Text class="text-center text-xs font-semibold text-foreground">
                      {s.t("topo.left.emptyLocalTitle")}
                    </Text>
                    <Text class="text-center text-[11px] leading-4 text-muted-foreground">
                      {s.t("topo.left.emptyLocalDesc")}
                    </Text>
                  </View>
                }
              >
                <View class="gap-2">
                  <Each
                    of={s.localDevices()}
                    key={(dev) => `${dev.busid}:${formatSlotId(dev.slot)}`}
                  >
                    {(dev) => {
                      const slotId = () => formatSlotId(dev().slot);
                      const companions = () => formatCompanions(dev().slot);
                      const modeMeta = () => getModeMeta(dev().device.inferred_mode, s.locale());
                      const vidPid = () => formatVidPid(dev().device.vid, dev().device.pid);
                      const devName = () => formatDeviceName(dev().device, s.locale());
                      const sharedSlot = () => sharedSlotForLocal(dev());
                      const isShared = () => dev().shared || Boolean(sharedSlot());
                      const isBeingDragged = () => {
                        const d = drag();
                        return Boolean(
                          d?.active &&
                            d.payload.kind === "share_local" &&
                            d.payload.slotId === slotId(),
                        );
                      };
                      const canSendToPeer = () =>
                        s.nodeState() === "online" && Boolean(selectedPeer()?.online);

                      return (
                        <View
                          testID={`topo-local-card-${slotId()}`}
                          onTouchStart={(e) => {
                            if (!isShared()) {
                              beginDrag(
                                {
                                  kind: "share_local",
                                  slotId: slotId(),
                                  deviceName: devName(),
                                  modeLabel: modeMeta().label,
                                  vidPid: vidPid(),
                                },
                                e,
                              );
                            }
                          }}
                          onTouchMove={updateDrag}
                          onTouchEnd={finishDrag}
                          onTouchCancel={cancelDrag}
                          style={{
                            cursor: isShared() ? "default" : isBeingDragged() ? "grabbing" : "grab",
                          }}
                          class={`rounded-xl border p-3 gap-2 transition-colors ${
                            isBeingDragged()
                              ? "border-primary bg-info-surface/40 opacity-45"
                              : isShared()
                                ? "border-primary/40 bg-info-surface/20"
                                : "border-border bg-surface-subtle hover:border-primary/40"
                          }`}
                        >
                          <View class="flex-row items-start justify-between gap-2">
                            <View class="flex-1 flex-row items-start gap-2">
                              <View class="pt-0.5">
                                <Icon
                                  name={isShared() ? "lock" : "grip-vertical"}
                                  size={15}
                                  color={isShared() ? "info-text" : "muted-foreground"}
                                />
                              </View>
                              <View class="flex-1 gap-1">
                                <View class="flex-row flex-wrap items-center gap-1.5">
                                  <Icon
                                    name={deviceIconFor(dev().device.inferred_mode)}
                                    size={14}
                                    color="foreground"
                                  />
                                  <Text class="text-xs font-semibold text-foreground">
                                    {devName()}
                                  </Text>
                                  <Badge label={modeMeta().label} tone={modeMeta().tone} />
                                </View>
                                <View class="flex-row flex-wrap items-center gap-1.5">
                                  <Badge label={vidPid()} tone="neutral" mono />
                                  <Badge
                                    label={s.t("topo.card.slot", { slot: slotId() })}
                                    tone="info"
                                    mono
                                  />
                                  <If when={companions().length > 0}>
                                    <Badge
                                      label={s.t("topo.card.companion", {
                                        ports: companions().join(", "),
                                      })}
                                      tone="success"
                                      mono
                                    />
                                  </If>
                                </View>
                              </View>
                            </View>

                            <If
                              when={isShared()}
                              else={
                                <ActionButton
                                  testID={`topo-quick-share-${slotId()}`}
                                  label={s.t("topo.card.giveToPeer")}
                                  icon="arrow-right"
                                  variant="primary"
                                  size="sm"
                                  disabled={!canSendToPeer()}
                                  busy={s.busyAction() === `share:${slotId()}`}
                                  onPress={() => void shareToSelectedPeer(slotId())}
                                />
                              }
                            >
                              <Badge label={s.t("topo.card.shared")} tone="info" dot />
                            </If>
                          </View>
                        </View>
                      );
                    }}
                  </Each>
                </View>
              </If>
            </View>

            {/* Zone 2: Drop Zone for Remote Devices Mounted Locally */}
            <View
              testID="topo-left-dropzone"
              class={`gap-2 rounded-xl border p-3 transition-colors ${
                hoverTarget() === "left"
                  ? "border-2 border-primary bg-info-surface/40"
                  : isDraggingLeft()
                    ? "border-primary/60 bg-info-surface/15"
                    : "border-border bg-surface-subtle"
              }`}
            >
              <View class="flex-row items-center justify-between">
                <Text class="text-xs font-semibold text-foreground">
                  {s.t("topo.left.attachedSection")}
                </Text>
                <Badge
                  label={String(attachmentsForLeft().length)}
                  tone={attachmentsForLeft().length > 0 ? "success" : "neutral"}
                  mono
                />
              </View>

              <If when={isDraggingLeft()}>
                <View class="flex-row items-center gap-2 rounded-lg bg-info-surface px-3 py-2">
                  <Icon name="arrow-left" size={14} color="info-text" />
                  <Text class="text-xs font-semibold text-info-text">
                    {s.t("topo.left.dropHint")}
                  </Text>
                </View>
              </If>

              <If
                when={attachmentsForLeft().length > 0}
                else={
                  <If when={!isDraggingLeft()}>
                    <Text class="py-2 text-center text-[11px] leading-4 text-muted-foreground">
                      {s.t("topo.left.dropIdle")}
                    </Text>
                  </If>
                }
              >
                <View class="gap-2">
                  <Each of={attachmentsForLeft()} key={(att) => att.attachment_id}>
                    {(att) => {
                      const st = () => getSlotStateMeta(att().state, s.locale());
                      return (
                        <View
                          testID={`topo-attached-card-${att().attachment_id}`}
                          onTouchStart={(e) =>
                            beginDrag(
                              {
                                kind: "detach_remote",
                                attachmentId: att().attachment_id,
                                peer: att().peer_addr,
                                slotId: att().slot_id,
                                deviceName: att().attachment_id,
                              },
                              e,
                            )
                          }
                          onTouchMove={updateDrag}
                          onTouchEnd={finishDrag}
                          onTouchCancel={cancelDrag}
                          style={{ cursor: "grab" }}
                          class="gap-1.5 rounded-lg border border-success/40 bg-card p-2.5"
                        >
                          <View class="flex-row items-center justify-between gap-2">
                            <View class="flex-1 flex-row items-center gap-1.5">
                              <Icon name="grip-vertical" size={14} color="muted-foreground" />
                              <Text class="font-mono text-xs font-semibold text-foreground">
                                {att().attachment_id}
                              </Text>
                              <Badge label={st().label} tone={st().tone} dot={st().dot} />
                              <If when={att().sticky}>
                                <Badge label={s.t("topo.card.stickyGuard")} tone="info" />
                              </If>
                            </View>
                            <ActionButton
                              testID={`topo-detach-${att().attachment_id}`}
                              label={s.t("topo.card.detach")}
                              icon="unplug"
                              variant="outline"
                              size="sm"
                              busy={s.busyAction() === `detach:${att().attachment_id}`}
                              onPress={() => void s.detachAttachment(att().attachment_id)}
                            />
                          </View>
                          <Text class="font-mono text-[11px] text-muted-foreground">
                            {s.t("topo.card.bridge", {
                              addr: att().local_bridge_addr ?? s.t("remote.bridgePending"),
                            })}
                          </Text>
                          <If when={att().link_warning}>
                            {(warn) => (
                              <View class="flex-row items-start gap-1.5 rounded-md bg-warning-surface px-2 py-1.5">
                                <Icon name="alert-triangle" size={13} color="warning-text" />
                                <Text class="flex-1 text-[11px] leading-4 text-warning-text">
                                  {warn()}
                                </Text>
                              </View>
                            )}
                          </If>
                        </View>
                      );
                    }}
                  </Each>
                </View>
              </If>
            </View>
          </View>

          {/* CENTER COLUMN — Tailscale Encrypted Tunnel */}
          <View
            testID="topo-center-tunnel"
            class="w-[196px] items-center justify-center gap-3 rounded-2xl border border-border bg-surface-subtle px-3 py-4"
          >
            {/* Visual Horizontal Bridge Pipe */}
            <View class="w-full flex-row items-center gap-1">
              <View class={`h-0.5 flex-1 rounded-full ${pipeLineClass()}`} />
              <View
                class={`h-9 w-9 items-center justify-center rounded-full border ${
                  centerPipeTone() === "primary"
                    ? "border-primary bg-info-surface"
                    : centerPipeTone() === "success"
                      ? "border-success bg-success-surface"
                      : centerPipeTone() === "warning"
                        ? "border-warning bg-warning-surface"
                        : "border-border bg-card"
                }`}
              >
                <Icon
                  name={
                    isDraggingRight()
                      ? "arrow-right"
                      : isDraggingLeft()
                        ? "arrow-left"
                        : "arrow-left-right"
                  }
                  size={16}
                  color={
                    centerPipeTone() === "primary"
                      ? "info-text"
                      : centerPipeTone() === "success"
                        ? "success-text"
                        : centerPipeTone() === "warning"
                          ? "warning-text"
                          : "muted-foreground"
                  }
                />
              </View>
              <View class={`h-0.5 flex-1 rounded-full ${pipeLineClass()}`} />
            </View>

            <View class="items-center gap-1">
              <Text class="text-center text-xs font-semibold text-foreground">
                {s.t("topo.center.title")}
              </Text>
              <Text class="text-center text-[10px] text-muted-foreground">
                {s.t("topo.center.wireguard")}
              </Text>
            </View>

            {/* Live Tunnel Status Pill */}
            <If
              when={s.nodeState() === "online" && Boolean(selectedPeer())}
              else={
                <Badge
                  label={
                    s.nodeState() === "online"
                      ? s.t("topo.center.waitingPeer")
                      : s.t("topo.center.offline")
                  }
                  tone="neutral"
                />
              }
            >
              <If when={selectedLink()}>
                {(link) => <Badge label={link().label} tone={link().tone} dot />}
              </If>
            </If>

            {/* Drag guidance prompt while dragging */}
            <If when={isDraggingRight() && canDropShareRight()}>
              <Badge
                label={s.t("topo.center.dragReadyRight", {
                  peer: selectedPeer()?.hostname ?? "",
                })}
                tone="info"
              />
            </If>
            <If when={isDraggingLeft()}>
              <Badge label={s.t("topo.center.dragReadyLeft")} tone="info" />
            </If>

            {/* Compact DERP warning inside tunnel */}
            <If when={selectedLink()?.kind === "derp"}>
              <View class="w-full gap-1 rounded-lg border border-warning/40 bg-warning-surface p-2">
                <View class="flex-row items-center gap-1">
                  <Icon name="alert-triangle" size={12} color="warning-text" />
                  <Text class="text-[11px] font-semibold text-warning-text">
                    {s.t("topo.center.derpBadge")}
                  </Text>
                </View>
                <Text class="text-[10px] leading-4 text-warning-text">
                  {s.t("topo.center.derpWarn")}
                </Text>
              </View>
            </If>

            {/* Active Routed Device Pills Flowing Across Tunnel */}
            <View class="w-full gap-1.5 border-t border-border pt-2.5">
              <Text class="text-center text-[10px] font-semibold uppercase tracking-wider text-muted-foreground">
                {s.t("topo.center.activeFlows")}
              </Text>
              <If
                when={s.sharedSlots().length > 0 || s.attachments().length > 0}
                else={
                  <Text class="text-center text-[10px] leading-4 text-muted-foreground">
                    {s.t("topo.center.noFlows")}
                  </Text>
                }
              >
                <View class="gap-1">
                  <Each of={s.sharedSlots()} key={(slot) => `flow-out-${slot.slot_id}`}>
                    {(slot) => (
                      <View class="flex-row items-center justify-between gap-1 rounded-md border border-info/30 bg-info-surface/60 px-2 py-1">
                        <Text class="truncate font-mono text-[10px] font-semibold text-info-text">
                          {slot().slot_id}
                        </Text>
                        <Icon name="arrow-right" size={11} color="info-text" />
                      </View>
                    )}
                  </Each>
                  <Each of={s.attachments()} key={(att) => `flow-in-${att.attachment_id}`}>
                    {(att) => (
                      <View class="flex-row items-center justify-between gap-1 rounded-md border border-success/30 bg-success-surface/60 px-2 py-1">
                        <Icon name="arrow-left" size={11} color="success-text" />
                        <Text class="truncate font-mono text-[10px] font-semibold text-success-text">
                          {att().slot_id}
                        </Text>
                      </View>
                    )}
                  </Each>
                </View>
              </If>
            </View>
          </View>

          {/* RIGHT BOX — Peer B (Paired Remote Computer) */}
          <View
            ref={(el) => (rightColumnRef = el)}
            testID="topo-right-computer"
            class={`flex-1 rounded-2xl border bg-card p-4 gap-4 transition-colors ${
              hoverTarget() === "right" && canDropShareRight()
                ? "border-2 border-primary bg-info-surface/25"
                : isDraggingRight() && canDropShareRight()
                  ? "border-primary/50"
                  : "border-border"
            }`}
          >
            <If
              when={selectedPeer()}
              else={
                <View class="flex-1 items-center justify-center gap-3 py-12">
                  <View class="h-12 w-12 items-center justify-center rounded-2xl bg-secondary">
                    <Icon name="server" size={24} color="muted-foreground" />
                  </View>
                  <View class="max-w-[280px] items-center gap-1">
                    <Text class="text-center text-sm font-semibold text-foreground">
                      {s.t("topo.right.noPeerTitle")}
                    </Text>
                    <Text class="text-center text-xs leading-5 text-muted-foreground">
                      {s.t("topo.right.noPeerDesc")}
                    </Text>
                  </View>
                  <If when={s.nodeState() === "offline"}>
                    <ActionButton
                      testID="topo-empty-start-btn"
                      label={s.t("action.startNode")}
                      icon="play"
                      variant="primary"
                      size="sm"
                      onPress={() => void s.startNode()}
                    />
                  </If>
                </View>
              }
            >
              {(peer) => (
                <View class="flex-1 gap-4">
                  {/* Right Computer Header */}
                  <View class="flex-row items-center justify-between gap-2 border-b border-border pb-3">
                    <View class="flex-1 flex-row items-center gap-2.5">
                      <View class="h-9 w-9 items-center justify-center rounded-xl bg-secondary">
                        <Icon
                          name="server"
                          size={18}
                          color={peer().online ? "success-text" : "muted-foreground"}
                        />
                      </View>
                      <View class="flex-1">
                        <View class="flex-row items-center gap-1.5">
                          <View
                            class={`h-2 w-2 rounded-full ${peer().online ? "bg-success" : "bg-muted-foreground"}`}
                          />
                          <Text role="header" class="truncate text-sm font-semibold text-card-foreground">
                            {peer().hostname}
                          </Text>
                        </View>
                        <Text class="truncate font-mono text-[11px] text-muted-foreground">
                          {peer().tailnet_ips?.[0] ?? s.t("remote.noIp")}
                          {selectedLink()?.detail ? ` · ${selectedLink()!.detail}` : ""}
                        </Text>
                      </View>
                    </View>
                    <ActionButton
                      label={s.t("action.refresh")}
                      icon="refresh"
                      variant="ghost"
                      size="sm"
                      busy={s.remoteLoading()}
                      onPress={() => void s.selectPeer(peer().hostname)}
                    />
                  </View>

                  {/* Zone 1: Drop Zone for Local Devices Shared to Peer B */}
                  <View
                    testID="topo-right-dropzone"
                    class={`gap-2 rounded-xl border p-3 transition-colors ${
                      hoverTarget() === "right" && canDropShareRight()
                        ? "border-2 border-primary bg-info-surface/40"
                        : isDraggingRight() && canDropShareRight()
                          ? "border-primary/60 bg-info-surface/15"
                          : "border-border bg-surface-subtle"
                    }`}
                  >
                    <View class="flex-row items-center justify-between">
                      <Text class="text-xs font-semibold text-foreground">
                        {s.t("topo.right.sharedToPeerSection")}
                      </Text>
                      <Badge
                        label={String(sharedSlotsForSelectedPeer().length)}
                        tone={sharedSlotsForSelectedPeer().length > 0 ? "info" : "neutral"}
                        mono
                      />
                    </View>

                    <If when={isDraggingRight() && canDropShareRight()}>
                      <View class="flex-row items-center gap-2 rounded-lg bg-info-surface px-3 py-2">
                        <Icon name="arrow-right" size={14} color="info-text" />
                        <Text class="text-xs font-semibold text-info-text">
                          {s.t("topo.right.dropHint", { peer: peer().hostname })}
                        </Text>
                      </View>
                    </If>

                    <If
                      when={sharedSlotsForSelectedPeer().length > 0}
                      else={
                        <If when={!(isDraggingRight() && canDropShareRight())}>
                          <Text class="py-2 text-center text-[11px] leading-4 text-muted-foreground">
                            {s.t("topo.right.dropIdle", { peer: peer().hostname })}
                          </Text>
                        </If>
                      }
                    >
                      <View class="gap-2">
                        <Each of={sharedSlotsForSelectedPeer()} key={(slot) => slot.slot_id}>
                          {(slot) => {
                            const st = () => getSlotStateMeta(slot().state, s.locale());
                            const devName = () =>
                              slot().current_device
                                ? formatDeviceName(slot().current_device!, s.locale())
                                : slot().slot_id;
                            return (
                              <View
                                testID={`topo-shared-card-${slot().slot_id}`}
                                onTouchStart={(e) =>
                                  beginDrag(
                                    {
                                      kind: "unshare_local",
                                      slotId: slot().slot_id,
                                      deviceName: devName(),
                                    },
                                    e,
                                  )
                                }
                                onTouchMove={updateDrag}
                                onTouchEnd={finishDrag}
                                onTouchCancel={cancelDrag}
                                style={{ cursor: "grab" }}
                                class="gap-1.5 rounded-lg border border-primary/35 bg-card p-2.5"
                              >
                                <View class="flex-row items-center justify-between gap-2">
                                  <View class="flex-1 flex-row items-center gap-1.5">
                                    <Icon name="grip-vertical" size={14} color="muted-foreground" />
                                    <Text class="truncate text-xs font-semibold text-foreground">
                                      {devName()}
                                    </Text>
                                    <Badge label={slot().slot_id} tone="info" mono />
                                    <Badge label={st().label} tone={st().tone} dot={st().dot} />
                                  </View>
                                  <ActionButton
                                    testID={`topo-unshare-${slot().slot_id}`}
                                    label={s.t("topo.card.unshare")}
                                    icon="unplug"
                                    variant="outline"
                                    size="sm"
                                    busy={s.busyAction() === `unshare:${slot().slot_id}`}
                                    onPress={() => void s.unshareSlot(slot().slot_id)}
                                  />
                                </View>
                                <If when={slot().active_lease_holder}>
                                  {(holder) => (
                                    <Text class="text-[11px] text-success-text">
                                      {s.t("topo.card.leasedBy", { holder: holder() })}
                                    </Text>
                                  )}
                                </If>
                              </View>
                            );
                          }}
                        </Each>
                      </View>
                    </If>
                  </View>

                  {/* Zone 2: Peer's Shared USB Devices (Drag Left -> Attach Locally) */}
                  <View class="gap-2">
                    <View class="gap-0.5">
                      <View class="flex-row items-center justify-between">
                        <Text class="text-xs font-semibold text-foreground">
                          {s.t("topo.right.remoteSlotsSection")}
                        </Text>
                        <Badge label={String(s.remoteSlots().length)} tone="neutral" mono />
                      </View>
                      <Text class="text-[11px] text-muted-foreground">
                        {s.t("topo.right.remoteHint")}
                      </Text>
                    </View>

                    <If when={s.remoteError()}>
                      {(err) => (
                        <Banner
                          tone="danger"
                          title={s.t("remote.queryErrorTitle", { peer: peer().hostname })}
                          message={err()}
                        />
                      )}
                    </If>

                    <If
                      when={s.remoteSlots().length > 0}
                      else={
                        <View class="items-center gap-1 rounded-xl border border-border bg-surface-subtle px-4 py-5">
                          <Icon name="usb" size={18} color="muted-foreground" />
                          <Text class="text-center text-xs text-muted-foreground">
                            {s.remoteLoading()
                              ? s.t("topo.right.remoteLoading", { peer: peer().hostname })
                              : !peer().online
                                ? s.t("topo.right.remoteOffline", { peer: peer().hostname })
                                : s.t("topo.right.remoteEmpty", { peer: peer().hostname })}
                          </Text>
                        </View>
                      }
                    >
                      <View class="gap-2">
                        <Each of={s.remoteSlots()} key={(slot) => slot.slot_id}>
                          {(slot) => {
                            const att = () => attachmentForRemoteSlot(peer().hostname, slot().slot_id);
                            const isAttachedHere = () => Boolean(att());
                            const modeMeta = () =>
                              slot().current_device
                                ? getModeMeta(slot().current_device!.inferred_mode, s.locale())
                                : null;
                            const shareDesc = () => describeShareMode(slot().share_mode, s.locale());
                            const devName = () =>
                              slot().current_device
                                ? formatDeviceName(slot().current_device!, s.locale())
                                : s.t("topo.card.slot", { slot: slot().slot_id });
                            const vidPid = () =>
                              slot().current_device
                                ? formatVidPid(
                                    slot().current_device!.vid,
                                    slot().current_device!.pid,
                                  )
                                : slot().slot_id;
                            const isBeingDragged = () => {
                              const d = drag();
                              return Boolean(
                                d?.active &&
                                  d.payload.kind === "attach_remote" &&
                                  d.payload.peer === peer().hostname &&
                                  d.payload.slotId === slot().slot_id,
                              );
                            };

                            return (
                              <View
                                testID={`topo-remote-card-${slot().slot_id}`}
                                onTouchStart={(e) => {
                                  if (!isAttachedHere() && peer().online) {
                                    beginDrag(
                                      {
                                        kind: "attach_remote",
                                        peer: peer().hostname,
                                        slotId: slot().slot_id,
                                        deviceName: devName(),
                                        modeLabel: modeMeta()?.label ?? "USB",
                                        vidPid: vidPid(),
                                      },
                                      e,
                                    );
                                  }
                                }}
                                onTouchMove={updateDrag}
                                onTouchEnd={finishDrag}
                                onTouchCancel={cancelDrag}
                                style={{
                                  cursor:
                                    isAttachedHere() || !peer().online
                                      ? "default"
                                      : isBeingDragged()
                                        ? "grabbing"
                                        : "grab",
                                }}
                                class={`rounded-xl border p-3 gap-2 transition-colors ${
                                  isBeingDragged()
                                    ? "border-primary bg-info-surface/40 opacity-45"
                                    : isAttachedHere()
                                      ? "border-success/45 bg-success-surface/20"
                                      : "border-border bg-surface-subtle hover:border-primary/40"
                                }`}
                              >
                                <View class="flex-row items-start justify-between gap-2">
                                  <View class="flex-1 flex-row items-start gap-2">
                                    <View class="pt-0.5">
                                      <Icon
                                        name={isAttachedHere() ? "link" : "grip-vertical"}
                                        size={15}
                                        color={isAttachedHere() ? "success-text" : "muted-foreground"}
                                      />
                                    </View>
                                    <View class="flex-1 gap-1">
                                      <View class="flex-row flex-wrap items-center gap-1.5">
                                        <Text class="text-xs font-semibold text-foreground">
                                          {devName()}
                                        </Text>
                                        <If when={modeMeta()}>
                                          {(m) => <Badge label={m().label} tone={m().tone} />}
                                        </If>
                                      </View>
                                      <View class="flex-row flex-wrap items-center gap-1.5">
                                        <Badge
                                          label={s.t("topo.card.slot", { slot: slot().slot_id })}
                                          tone="info"
                                          mono
                                        />
                                        <If when={slot().current_device}>
                                          <Badge label={vidPid()} tone="neutral" mono />
                                        </If>
                                        <If when={shareDesc().companions.length > 0}>
                                          <Badge
                                            label={s.t("topo.card.companion", {
                                              ports: shareDesc().companions.join(", "),
                                            })}
                                            tone="success"
                                            mono
                                          />
                                        </If>
                                      </View>
                                    </View>
                                  </View>

                                  <If
                                    when={isAttachedHere()}
                                    else={
                                      <ActionButton
                                        testID={`topo-quick-attach-${slot().slot_id}`}
                                        label={s.t("topo.card.attachToLocal")}
                                        icon="arrow-left"
                                        variant="primary"
                                        size="sm"
                                        disabled={!peer().online}
                                        busy={
                                          s.busyAction() ===
                                          `attach:${peer().hostname}/${slot().slot_id}`
                                        }
                                        onPress={() =>
                                          void s.attachRemoteSlot({
                                            peer: peer().hostname,
                                            slotId: slot().slot_id,
                                            sticky: true,
                                          })
                                        }
                                      />
                                    }
                                  >
                                    <Badge label={s.t("topo.card.attached")} tone="success" dot />
                                  </If>
                                </View>
                              </View>
                            );
                          }}
                        </Each>
                      </View>
                    </If>
                  </View>
                </View>
              )}
            </If>
          </View>
        </View>

        {/* Compact Live Daemon Log */}
        <If when={s.logs().length > 0}>
          <Card
            title={s.t("topo.logs.title")}
            subtitle={s.t("topo.logs.sub")}
            right={
              <ActionButton
                label={s.t("action.clear")}
                variant="ghost"
                size="sm"
                onPress={() => s.clearLogs()}
              />
            }
          >
            <View class="gap-1 rounded-lg border border-border bg-surface-subtle p-3">
              <Each of={s.logs().slice(-8)} key={(entry) => entry.id}>
                {(entry) => (
                  <View class="flex-row items-start gap-2">
                    <Text class="font-mono text-[11px] text-muted-foreground">{entry().time}</Text>
                    <Text
                      class={`flex-1 font-mono text-[11px] ${
                        entry().stream === "stderr"
                          ? "text-danger-text"
                          : entry().stream === "ui"
                            ? "text-info-text"
                            : "text-foreground"
                      }`}
                    >
                      {entry().text}
                    </Text>
                  </View>
                )}
              </Each>
            </View>
          </Card>
        </If>
      </Scroll>

      {/* Floating Drag Ghost Preview */}
      <If when={drag()?.active ? drag() : null}>
        {(activeDrag) => (
          <View
            testID="topo-drag-ghost"
            class="fixed pointer-events-none rounded-xl border-2 border-primary bg-card px-3.5 py-2.5 shadow-xl"
            style={{
              left: Math.max(12, activeDrag().x - 115),
              top: Math.max(12, activeDrag().y - 28),
              width: 240,
            }}
          >
            <View class="flex-row items-center gap-2">
              <Icon name="usb" size={14} color="primary" />
              <Text class="flex-1 truncate text-xs font-semibold text-card-foreground">
                {activeDrag().payload.deviceName}
              </Text>
            </View>
            <Text class="pt-0.5 text-[11px] font-medium text-primary">{ghostActionText()}</Text>
          </View>
        )}
      </If>
    </View>
  );
}
