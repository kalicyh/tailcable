import { Scroll, signal, Text, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import {
  describeLinkPath,
  describeShareMode,
  formatDeviceName,
  formatVidPid,
  getModeMeta,
  getSlotStateMeta,
} from "../lib/format";
import type { AppStore } from "../lib/store";
import type { LocalAttachmentInfo, MeshPeer, SharedSlotInfo } from "../lib/types";
import { Badge } from "../ui/Badge";
import { Banner } from "../ui/Banner";
import { ActionButton } from "../ui/Button";
import { Card } from "../ui/Card";
import { EmptyState } from "../ui/EmptyState";
import { Icon } from "../ui/Icon";
import { SwitchControl } from "../ui/SwitchControl";

function PeerListItem(props: {
  peer: MeshPeer;
  selected: boolean;
  attachedCount: number;
  onSelect: () => void;
}) {
  const link = () => describeLinkPath(props.peer.link_path, props.peer.rtt_ms);
  const ip = () => props.peer.tailnet_ips?.[0] ?? "No IP";

  return (
    <BaseButton
      testID={`peer-item-${props.peer.hostname}`}
      selected={props.selected}
      onPress={props.onSelect}
      class="rounded-xl border border-border bg-card p-3 gap-2 hover:bg-secondary/60 selected:border-primary selected:bg-info-surface/40 transition-colors"
    >
      <View class="flex-row items-center justify-between gap-2">
        <View class="flex-1 flex-row items-center gap-2">
          <View
            class={`h-2 w-2 rounded-full ${props.peer.online ? "bg-success" : "bg-muted-foreground"}`}
          />
          <Text class="truncate text-sm font-semibold text-card-foreground">
            {props.peer.hostname}
          </Text>
        </View>
        <If when={props.attachedCount > 0}>
          <Badge label={`${props.attachedCount} attached`} tone="success" />
        </If>
      </View>

      <Text class="truncate font-mono text-[11px] text-muted-foreground">{ip()}</Text>

      <View class="flex-row flex-wrap items-center gap-1.5">
        <If
          when={props.peer.online}
          else={<Badge label="Offline" tone="neutral" />}
        >
          <Badge label={link().label} tone={link().tone} dot />
        </If>
        <If when={(props.peer.tags?.length ?? 0) > 0}>
          <Badge label={props.peer.tags![0]} tone="neutral" mono />
        </If>
      </View>
    </BaseButton>
  );
}

export function RemoteUsbView(props: { store: AppStore }) {
  const s = props.store;
  const stickyAutoReattach = signal(true);

  const selectedPeer = () => s.selectedPeerObj();
  const selectedLink = () => {
    const p = selectedPeer();
    return p ? describeLinkPath(p.link_path, p.rtt_ms) : null;
  };

  const attachmentForSlot = (peerHost: string, slotId: string): LocalAttachmentInfo | null => {
    const targetId = `${peerHost}/${slotId}`;
    return (
      s
        .attachments()
        .find((a) => a.attachment_id === targetId || (a.peer_addr === peerHost && a.slot_id === slotId)) ??
      null
    );
  };

  const countAttachmentsForPeer = (hostname: string) =>
    s.attachments().filter((a) => a.peer_addr === hostname).length;

  return (
    <View class="flex-1 flex-row">
      {/* Left Pane: Tailnet Peers */}
      <View class="w-[292px] border-r border-border bg-surface-subtle">
        <View class="flex-row items-center justify-between border-b border-border px-4 py-3">
          <View>
            <Text role="header" class="text-xs font-semibold uppercase tracking-wider text-foreground">
              Tailnet Peers
            </Text>
            <Text class="text-[11px] text-muted-foreground">
              {s.peers().filter((p) => p.online).length} online · {s.peers().length} total
            </Text>
          </View>
          <ActionButton
            label="Refresh"
            icon="refresh"
            variant="ghost"
            size="sm"
            onPress={() => void s.refreshAll(false)}
          />
        </View>

        <Scroll class="flex-1" contentClass="p-3 gap-2">
          <If
            when={s.peers().length > 0}
            else={
              <View class="items-center gap-2 rounded-xl border border-border bg-card p-5">
                <Icon name="globe" size={20} color="muted-foreground" />
                <Text class="text-center text-xs font-semibold text-foreground">
                  {s.nodeState() === "online" ? "No Peers Found Yet" : "Node Offline"}
                </Text>
                <Text class="text-center text-[11px] leading-4 text-muted-foreground">
                  {s.nodeState() === "online"
                    ? "Bring another TailCable host online on the same Tailnet or Headscale server."
                    : "Start your TailCable node or toggle Demo Preview to browse remote machines."}
                </Text>
                <If when={!s.demoMode() && s.nodeState() !== "online"}>
                  <View class="pt-1">
                    <ActionButton
                      label="Start Node"
                      icon="play"
                      variant="primary"
                      size="sm"
                      onPress={() => void s.startNode()}
                    />
                  </View>
                </If>
              </View>
            }
          >
            <Each of={s.peers()} key={(p) => p.node_id}>
              {(peer) => (
                <PeerListItem
                  peer={peer()}
                  selected={s.selectedPeer() === peer().hostname}
                  attachedCount={countAttachmentsForPeer(peer().hostname)}
                  onSelect={() => void s.selectPeer(peer().hostname)}
                />
              )}
            </Each>
          </If>
        </Scroll>
      </View>

      {/* Right Pane: Selected Peer Shared Slots & Active Sticky Attachments */}
      <Scroll class="flex-1" contentClass="p-6 gap-4">
        {/* Sticky Re-enumeration & Active Attachments Strip */}
        <If when={s.attachments().length > 0}>
          <Card
            title="Active Sticky Attachments (Client B)"
            subtitle="Live virtual USB bridges running on this machine"
          >
            <View class="gap-2.5">
              <Each of={s.attachments()} key={(att) => att.attachment_id}>
                {(att) => {
                  const stateMeta = () => getSlotStateMeta(att().state);
                  return (
                    <View
                      testID={`active-attachment-${att().attachment_id}`}
                      class="gap-2 rounded-xl border border-border bg-surface-subtle p-3"
                    >
                      <View class="flex-row items-center justify-between gap-3">
                        <View class="flex-1 gap-1">
                          <View class="flex-row flex-wrap items-center gap-2">
                            <Icon name="link" size={14} color="success" />
                            <Text class="font-mono text-sm font-semibold text-foreground">
                              {att().attachment_id}
                            </Text>
                            <Badge
                              label={stateMeta().label}
                              tone={stateMeta().tone}
                              dot={stateMeta().dot}
                            />
                            <If when={att().sticky}>
                              <Badge label="Auto-Reattach" tone="info" />
                            </If>
                          </View>
                          <Text class="font-mono text-[11px] text-muted-foreground">
                            Bridge {att().local_bridge_addr ?? "pending"} · Lease {att().lease_id}
                          </Text>
                        </View>
                        <ActionButton
                          testID={`detach-active-${att().attachment_id}`}
                          label="Detach"
                          icon="unplug"
                          variant="outline"
                          size="sm"
                          busy={s.busyAction() === `detach:${att().attachment_id}`}
                          onPress={() => void s.detachAttachment(att().attachment_id)}
                        />
                      </View>
                      <If when={att().link_warning}>
                        {(warn) => (
                          <View class="flex-row items-start gap-2 rounded-lg bg-warning-surface px-3 py-2">
                            <View class="pt-0.5">
                              <Icon name="alert-triangle" size={14} color="warning-text" />
                            </View>
                            <Text class="flex-1 text-xs leading-4 text-warning-text">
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
          </Card>
        </If>

        {/* Selected Peer Header + Pre-Flash DERP Warning */}
        <If
          when={selectedPeer()}
          else={
            <EmptyState
              icon="server"
              title="Select a Tailnet Peer"
              description="Choose an online TailCable machine on the left to inspect its shared USB slots, link RTT, and attach devices with sticky auto-reattach."
              actions={
                <If when={!s.demoMode()}>
                  <ActionButton
                    label="Try Demo Preview"
                    icon="zap"
                    variant="outline"
                    size="sm"
                    onPress={() => s.setDemoMode(true)}
                  />
                </If>
              }
            />
          }
        >
          {(peer) => (
            <View class="gap-4">
              {/* Peer Detail Header Card */}
              <View class="flex-row items-center justify-between gap-4 rounded-xl border border-border bg-card p-4">
                <View class="flex-1 gap-1">
                  <View class="flex-row flex-wrap items-center gap-2">
                    <Text role="header" class="text-base font-semibold text-card-foreground">
                      {peer().hostname}
                    </Text>
                    <If when={selectedLink()}>
                      {(link) => (
                        <Badge label={link().label} tone={link().tone} dot />
                      )}
                    </If>
                  </View>
                  <Text class="font-mono text-xs text-muted-foreground">
                    {peer().tailnet_ips.join(", ")}
                    {peer().dns_name ? ` · ${peer().dns_name}` : ""}
                    {selectedLink()?.detail ? ` · ${selectedLink()!.detail}` : ""}
                  </Text>
                </View>

                <View class="flex-row items-center gap-3">
                  <ActionButton
                    label="Reload Slots"
                    icon="refresh"
                    variant="outline"
                    size="sm"
                    busy={s.remoteLoading()}
                    onPress={() => void s.selectPeer(peer().hostname)}
                  />
                </View>
              </View>

              {/* Prominent Amber Pre-Flash DERP Relay Warning Banner */}
              <If when={selectedLink()?.kind === "derp"}>
                <Banner
                  testID="derp-preflash-warning"
                  tone="warning"
                  title="Pre-Flash Warning: Relayed via DERP (Not Direct P2P)"
                  message={`Traffic to ${peer().hostname} is relayed through DERP region '${selectedLink()?.region ?? "unknown"}'${
                    typeof peer().rtt_ms === "number" ? ` (~${Math.round(peer().rtt_ms!)} ms RTT)` : ""
                  }. High-throughput Fastboot, EDL 9008, and DFU flashing can stall or time out on relayed links. Prefer a Direct P2P UDP path before flashing partitions.`}
                />
              </If>

              {/* Sticky Auto-Reattach Setting Bar */}
              <View class="rounded-xl border border-border bg-card px-4 py-3">
                <SwitchControl
                  testID="sticky-attach-switch"
                  label="Sticky Auto-Reattach (自动重挂)"
                  description="Keep exclusive slot lease alive and automatically re-attach across ADB -> Fastboot -> EDL -> OS re-enumeration"
                  checked={stickyAutoReattach()}
                  onChange={(on) => stickyAutoReattach.set(on)}
                />
              </View>

              {/* Remote fetch error */}
              <If when={s.remoteError()}>
                {(err) => (
                  <Banner
                    tone="danger"
                    title={`Could not query shared slots on ${peer().hostname}`}
                    message={err()}
                  />
                )}
              </If>

              {/* Shared Slots List */}
              <If
                when={s.remoteSlots().length > 0}
                else={
                  <EmptyState
                    icon="usb"
                    title={
                      s.remoteLoading()
                        ? `Querying ${peer().hostname}...`
                        : `No Shared USB Slots on ${peer().hostname}`
                    }
                    description={
                      peer().online
                        ? `Run \`tailcable share --port <slot>\` or click Share Port on ${peer().hostname} to export a physical USB slot.`
                        : `${peer().hostname} is currently offline.`
                    }
                  />
                }
              >
                <View class="gap-3">
                  <Each of={s.remoteSlots()} key={(slot) => slot.slot_id}>
                    {(slot) => {
                      const att = () => attachmentForSlot(peer().hostname, slot().slot_id);
                      const isAttachedHere = () => Boolean(att());
                      const stateMeta = () =>
                        getSlotStateMeta(att()?.state ?? slot().state);
                      const modeMeta = () =>
                        slot().current_device
                          ? getModeMeta(slot().current_device!.inferred_mode)
                          : null;
                      const shareDesc = () => describeShareMode(slot().share_mode);
                      const attachKey = () => `${peer().hostname}/${slot().slot_id}`;

                      return (
                        <View
                          testID={`remote-slot-${slot().slot_id}`}
                          class={`rounded-xl border bg-card p-4 gap-3 transition-colors ${
                            isAttachedHere() ? "border-success/50" : "border-border"
                          }`}
                        >
                          <View class="flex-row items-start justify-between gap-4">
                            <View class="flex-1 gap-1.5">
                              <View class="flex-row flex-wrap items-center gap-2">
                                <Text class="text-sm font-semibold text-card-foreground">
                                  {slot().current_device
                                    ? formatDeviceName(slot().current_device!)
                                    : `Shared Slot ${slot().slot_id}`}
                                </Text>
                                <If when={modeMeta()}>
                                  {(m) => <Badge label={m().label} tone={m().tone} />}
                                </If>
                                <Badge
                                  label={stateMeta().label}
                                  tone={stateMeta().tone}
                                  dot={stateMeta().dot}
                                />
                              </View>

                              <View class="flex-row flex-wrap items-center gap-2">
                                <Badge label={`Slot ${slot().slot_id}`} tone="info" mono />
                                <Badge label={shareDesc().badge} tone="neutral" />
                                <If when={shareDesc().companions.length > 0}>
                                  <Badge
                                    label={`Companion ${shareDesc().companions.join(", ")}`}
                                    tone="success"
                                    mono
                                  />
                                </If>
                                <If when={slot().current_device}>
                                  {(dev) => (
                                    <Badge
                                      label={`VID:PID ${formatVidPid(dev().vid, dev().pid)}`}
                                      tone="neutral"
                                      mono
                                    />
                                  )}
                                </If>
                                <If when={slot().active_lease_holder}>
                                  {(holder) => (
                                    <Text class="text-xs text-muted-foreground">
                                      Lease: {holder()}
                                    </Text>
                                  )}
                                </If>
                              </View>
                            </View>

                            <View class="flex-row items-center gap-2">
                              <If
                                when={isAttachedHere()}
                                else={
                                  <ActionButton
                                    testID={`attach-btn-${slot().slot_id}`}
                                    label={
                                      stickyAutoReattach()
                                        ? "Attach (自动重挂)"
                                        : "Attach"
                                    }
                                    icon="link"
                                    variant={
                                      selectedLink()?.kind === "derp" ? "secondary" : "primary"
                                    }
                                    size="sm"
                                    disabled={!peer().online}
                                    busy={s.busyAction() === `attach:${attachKey()}`}
                                    onPress={() =>
                                      void s.attachRemoteSlot({
                                        peer: peer().hostname,
                                        slotId: slot().slot_id,
                                        sticky: stickyAutoReattach(),
                                      })
                                    }
                                  />
                                }
                              >
                                <ActionButton
                                  testID={`detach-btn-${slot().slot_id}`}
                                  label="Detach"
                                  icon="unplug"
                                  variant="outline"
                                  size="sm"
                                  busy={s.busyAction() === `detach:${att()!.attachment_id}`}
                                  onPress={() => void s.detachAttachment(att()!.attachment_id)}
                                />
                              </If>
                            </View>
                          </View>

                          {/* Live Re-enumeration Status Bar when attached */}
                          <If when={att()}>
                            {(a) => (
                              <View class="flex-row items-center justify-between rounded-lg border border-border bg-surface-subtle px-3 py-2">
                                <Text class="font-mono text-[11px] text-muted-foreground">
                                  Local USB/IP Bridge: {a().local_bridge_addr ?? "allocating..."} ·
                                  BusID: {a().busid ?? "waiting"}
                                </Text>
                                <Text class="text-xs font-medium text-foreground">
                                  {a().state === "reenumerating"
                                    ? "Holding lease across USB mode switch..."
                                    : a().sticky
                                      ? "Sticky lease armed"
                                      : "Single session"}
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
          )}
        </If>
      </Scroll>
    </View>
  );
}
